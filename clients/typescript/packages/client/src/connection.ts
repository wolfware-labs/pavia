import { toHex } from "./bytes.js";
import {
  type BidiStreamSignature,
  type CallOptions,
  Calls,
  type ClientStreamSignature,
  type CallSignature,
  type Delivery,
  type NotifyOptions,
  type NotifySignature,
  type ServerStreamSignature,
} from "./calls.js";
import { withCapability } from "./caps.js";
import { type Codec, type DataLimits, DEFAULT_DATA_LIMITS } from "./data.js";
import { CloseCode } from "./errors.js";
import { Fifo } from "./fifo.js";
import type { Frame, Notify, Welcome } from "./frames.js";
import { type ClientMethod, isStreamingMethod } from "./handlers.js";
import { type ClientMethodOptions, Inbound, type InboundOptions, inboundOptions } from "./inbound.js";
import { isArrayBuffer } from "./realm.js";
import {
  ClientSession,
  type Ending,
  type SessionInput,
  type SessionOutput,
  type SessionOptions,
  type StreamHandle,
  type StreamKind,
} from "./session.js";

/** The WebSocket subprotocol of this protocol version (spec 4.3). */
export const SUBPROTOCOL = "pavia.1";

/** The longest `setTimeout` delay that does not overflow, in ms. */
const MAX_TIMER_DELAY = 2 ** 31 - 1;

/**
 * The socket's own send buffer at which the driver writes only the frames of the first two priority
 * classes: 1 MiB (spec 4.3, 16).
 */
const SEND_HIGH_WATER = 1_048_576;

/**
 * How long the driver waits before it reads the socket's `bufferedAmount` again while frames are held
 * back, in ms: a WebSocket fires no event when its buffer drains, so the driver asks. 16 ms is one
 * frame of a 60 Hz display.
 */
const BACKPRESSURE_POLL_MS = 16;

/** The part of the WebSocket API the driver uses, as browsers and Node 22 provide it. */
export interface WebSocketLike {
  binaryType: string;
  readonly protocol: string;
  /** The bytes {@link send} queued that the socket has not yet handed to the network. */
  readonly bufferedAmount: number;
  onopen: ((event: unknown) => void) | null;
  onmessage: ((event: { readonly data: unknown }) => void) | null;
  onclose: ((event: { readonly code: number }) => void) | null;
  onerror: ((event: unknown) => void) | null;
  send(data: Uint8Array): void;
  close(code?: number, reason?: string): void;
}

/** A WebSocket constructor, `globalThis.WebSocket` by default. */
export type WebSocketConstructor = new (url: string, protocols: string | string[]) => WebSocketLike;

/**
 * {@link SessionOptions}, the client methods this client answers ({@link ClientMethodOptions}), and
 * what the driver needs besides.
 */
export interface ConnectOptions extends SessionOptions, ClientMethodOptions {
  /** The WebSocket constructor. Default `globalThis.WebSocket`. */
  readonly WebSocket?: WebSocketConstructor | undefined;
  /** A monotonic clock in milliseconds. Default `performance.now`. */
  readonly now?: (() => number) | undefined;
  /**
   * Where the contract mismatch warning, failed notifications and server calls answered INTERNAL
   * are logged. Default `console.warn`.
   */
  readonly warn?: ((message: string) => void) | undefined;
}

/** The fingerprints of a contract mismatch (spec 7.2): this client's and the server's. */
export interface ContractMismatch {
  readonly local: Uint8Array;
  readonly remote: Uint8Array;
}

/** Why {@link connect} failed: the session ended before WELCOME, as `ending` says. */
export class ConnectError extends Error {
  override readonly name = "ConnectError";

  constructor(readonly ending: Ending) {
    super(`session ended before WELCOME: ${describeEnding(ending)}`);
  }
}

/** The capabilities HELLO requests: `caps`, plus `server-calls` with any handler and `streams` with a streaming one. */
function requestedCaps(
  caps: readonly string[] | undefined,
  methods: ReadonlyMap<string, ClientMethod>,
): readonly string[] | undefined {
  if (methods.size === 0) return caps;
  const answering = withCapability(caps, "server-calls");
  const streaming = [...methods.values()].some(isStreamingMethod);
  return streaming ? withCapability(answering, "streams") : answering;
}

/**
 * Opens a session over WebSocket (spec 4.3, 7): requests the `pavia.1` subprotocol, sends HELLO
 * and resolves once WELCOME arrives. It rejects with {@link ConnectError} on REJECT, on CLOSE or a
 * lost transport before WELCOME, and on the handshake timeout.
 *
 * @throws {@link EncodeError} synchronously, before any socket opens, when the options make a HELLO
 * no server accepts, such as `max_frame` below 64 KiB, or `maxDecoded` below what one text string of
 * `max_frame` less one byte costs (`limits_below_floor`).
 * @throws RangeError synchronously, before any socket opens, for notification queue bounds that
 * {@link ClientMethodOptions} does not allow, and for a `maxDecoded` that is not a non-negative
 * integer.
 */
export function connect(url: string | URL, options: ConnectOptions = {}): Promise<Connection> {
  const now = options.now ?? (() => performance.now());
  const inbound = inboundOptions(options, options.limits);
  const caps = requestedCaps(options.caps, inbound.methods);
  const session = new ClientSession({ ...options, caps }, now());
  const WebSocket = options.WebSocket ?? (globalThis as { WebSocket?: WebSocketConstructor }).WebSocket;
  if (WebSocket === undefined) throw new TypeError("no WebSocket implementation; pass options.WebSocket");
  const socket = new WebSocket(String(url), SUBPROTOCOL);
  return new Promise((resolve, reject) => {
    const warn = options.warn ?? ((message) => console.warn(message));
    new Connection(socket, session, now, warn, inbound, resolve, reject);
  });
}

/**
 * An established session over one WebSocket. It dispatches `contractMismatch` (a `CustomEvent`
 * with a {@link ContractMismatch}) once, when WELCOME carries a fingerprint other than the
 * client's, and `close` (a `CustomEvent` with the {@link Ending}) when the session ends. Events
 * from the message that carried WELCOME are held until right after {@link connect} resolves, so
 * listeners added after `await connect()` see them, in order. Frames on client streams go to
 * {@link Connection.call}'s calls, server calls and notifications to the `handlers` of
 * {@link connect}'s options, and the other frames of the control stream are dispatched as `frame`
 * events. A handler starts no earlier than the held events have been dispatched. When more
 * notifications wait than `maxPendingNotifyBytes` allows, or than `maxPendingNotifications`
 * allows behind a handler that has started and not settled, the session closes with
 * LIMIT_EXCEEDED. The session reads a whole message before its frames are handed on, so when a
 * frame of it closes the session, the earlier frames of that message reach no call and no handler,
 * and only CLOSE leaves, as pavia-proto's session `close` keeps only the urgent outputs.
 */
export class Connection extends EventTarget {
  private timer: ReturnType<typeof setTimeout> | undefined;
  private welcomed: Welcome | undefined;
  private mismatch: ContractMismatch | undefined;
  private ending: Ending | undefined;
  private held: Fifo<Event> | undefined;
  private readonly closed: Promise<Ending>;
  private settleClosed: (ending: Ending) => void = () => {};
  private readonly calls: Calls;
  private readonly inbound: Inbound;
  private readonly deferred = new Fifo<() => void>();
  private draining = false;

  /** @internal Built by {@link connect}. */
  constructor(
    private readonly socket: WebSocketLike,
    private readonly session: ClientSession,
    private readonly now: () => number,
    private readonly warn: (message: string) => void,
    inbound: InboundOptions,
    private readonly resolveConnect: (connection: Connection) => void,
    private readonly rejectConnect: (error: ConnectError) => void,
  ) {
    super();
    this.closed = new Promise((resolve) => {
      this.settleClosed = resolve;
    });
    socket.binaryType = "arraybuffer";
    socket.onopen = () => this.opened();
    socket.onmessage = (event) => this.feed({ kind: "message", data: messageData(event.data) });
    socket.onclose = (event) => this.feed({ kind: "transport_closed", code: event.code });
    socket.onerror = () => this.feed({ kind: "transport_closed" });
    const welcome = () => this.welcome;
    const dataLimits: DataLimits = { ...DEFAULT_DATA_LIMITS, maxDecoded: session.maxDecoded };
    this.calls = new Calls({
      get codec() {
        return welcome().codec as Codec;
      },
      dataLimits,
      startingCredit: session.startingCredit,
      get maxCalls() {
        return welcome().limits.maxCalls;
      },
      get ended() {
        return session.ended;
      },
      get sequenced() {
        return welcome().caps.includes("resume");
      },
      get streams() {
        return welcome().caps.includes("streams");
      },
      open: (frame) => this.open(frame),
      send: (stream, frame) => this.send(stream, frame),
      withdraw: (stream) => session.withdraw(stream),
      flush: () => this.drain(),
      now,
      sendWindow: (stream) => session.sendWindow(stream),
      defer: (task) => this.defer(task),
    });
    this.inbound = new Inbound(
      {
        get codec() {
          return welcome().codec as Codec;
        },
        dataLimits,
        startingCredit: session.startingCredit,
        get ended() {
          return session.ended;
        },
        send: (stream, frame) => this.send(stream, frame),
        sendWindow: (stream) => session.sendWindow(stream),
        discard: (stream) => session.discard(stream),
        forget: (stream) => session.forget(stream),
        defer: (task) => this.defer(task),
        now,
        warn,
      },
      inbound,
    );
    this.arm();
  }

  /** The WELCOME the server sent; it stays readable after the session ends. */
  get welcome(): Welcome {
    return this.welcomed as Welcome;
  }

  /** The contract mismatch WELCOME showed, if any. */
  get contractMismatch(): ContractMismatch | undefined {
    return this.mismatch;
  }

  /**
   * How the session ended, once it has. A {@link close} made from a `frame` listener shows here once
   * that listener has returned, just before the `close` event.
   */
  get closedWith(): Ending | undefined {
    return this.ending;
  }

  /**
   * Sends CLOSE with `code` and `msg` and closes the WebSocket with `4000 + code` (spec 7.7). The
   * promise resolves with the session's {@link Ending} once it has ended. CLOSE goes ahead of the
   * frames still queued, which are dropped (spec 6.6): those a `frame` listener sent before it
   * closes, since they leave only once it returns. A CALL dropped this way rejects with `nx`
   * (UNAVAILABLE), and a NOTIFY dropped this way is lost, as a notification may be (spec 9.1).
   */
  close(code: CloseCode = CloseCode.NORMAL, msg?: string): Promise<Ending> {
    this.session.close(code, msg, this.now());
    this.drain();
    return this.closed;
  }

  /**
   * Calls a unary server method (spec 8): sends CALL with the arguments encoded as `signature`
   * says and resolves with the decoded RESULT. It rejects with a {@link StatusError}: the ERROR the
   * server sent; CANCELLED when `options.signal` aborts, DEADLINE_EXCEEDED when `options.deadline`
   * passes, both after sending CANCEL once the CALL has left; INTERNAL for a RESULT or ERROR detail
   * that does not decode; UNAVAILABLE when the session ends first. A call that never left this
   * client rejects with `nx: true`: a signal already aborted, a metadata name outside `[a-z0-9-]`,
   * arguments that do not encode, a session that ended before the call or while it was set up
   * (UNAVAILABLE), WELCOME `max_calls` calls already open
   * (RESOURCE_EXHAUSTED), an abort while the call is set up or from the `frame` listener that made
   * the call (CANCELLED; the CALL is dropped and no CANCEL sent), or a {@link close} from that
   * listener (UNAVAILABLE). What application code throws while the call is set up (a getter of
   * `args` or `options`, or a method of `options.signal`) rejects the call; the CALL is withdrawn
   * unsent, or cancelled when that code already made it leave. Code that already ended the call
   * there (an abort, a closed session) leaves it with that outcome instead.
   */
  call<R = unknown>(signature: CallSignature, args: readonly unknown[], options?: CallOptions): Promise<R> {
    const pending = this.calls.call(signature, args, options);
    this.drain();
    return pending as Promise<R>;
  }

  /**
   * Calls a server-stream method (spec 8.1, shape 1) and returns its items as an async iterable.
   * Nothing is sent until the first `next()`, which sends CALL with the arguments encoded as
   * `signature` says; from then `options.deadline` runs. Each item is decoded as `signature.yields`
   * when the loop takes it, and its data bytes are granted back to the server with CREDIT then, so
   * a slow loop slows the server down (spec 6.4). The iterable is done after END, and rejects the
   * pending or next `next()` with a {@link StatusError}: the ERROR the server sent, after the items
   * before it; CANCELLED or DEADLINE_EXCEEDED on `options.signal` or `options.deadline`, after
   * sending CANCEL; INTERNAL for an ITEM or an ERROR detail that does not decode, sending CANCEL
   * for the ITEM (spec 8.10); UNAVAILABLE when the session ends first; and, with `nx: true`, each
   * refusal {@link call} makes before sending, at the first `next()`, and FAILED_PRECONDITION there
   * when WELCOME did not grant `streams`, so connect with `caps: ["streams"]` to stream
   * (spec 7.10). What application code throws while the first `next()` sets the call up (a getter
   * of `args` or `options`, or a method of `options.signal`) rejects that `next()`; the CALL is
   * withdrawn unsent, or cancelled when that code already made it leave. Code that already ended
   * the call there (an abort, a closed session) leaves it with that outcome instead. Leaving a
   * `for await` loop early (`break`, `return`, a throw in its body), or `return()` or `throw()` on
   * the iterator, sends CANCEL while the call is open. The iterable is single use.
   */
  serverStream<Y = unknown>(
    signature: ServerStreamSignature,
    args: readonly unknown[],
    options?: CallOptions,
  ): AsyncIterable<Y> {
    return this.calls.serverStream(signature, args, options) as AsyncIterable<Y>;
  }

  /**
   * Calls a bidirectional-stream method (spec 8.1, shape 3) and returns the server's items as an async
   * iterable, while each value `items` yields goes out as an ITEM. Nothing is sent until the first
   * `next()`, which sends CALL; from then `options.deadline` runs, and `items` is pulled once the
   * CALL has left, as {@link clientStream} pulls it. The server's items, the iterable's failures and
   * the refusals are those of {@link serverStream}, and the producer's those of {@link clientStream}.
   * The server's END ends the iterable only: the call stays open, and counts toward WELCOME
   * `max_calls`, until `items` is done and its END sent, or until a cancel (which frees the place
   * at once), the deadline, an ERROR or the session's end. A cancel, the deadline, a failure of
   * `items` or the session's end after the server's END still yields the items the server sent,
   * then rejects in place of the END, but only until the iterable has handed out that END. A
   * failure of the request half after that is reported nowhere: the iterable is already done, and
   * `items` sees only its `return()`. Leaving a `for await` loop early sends CANCEL and stops
   * `items`, the server's END already received or not. A request iterable that never ends keeps
   * the call open after the server's END. As for {@link clientStream}, a value of `items` that does
   * not encode is thrown into `items` through its `throw()`, and an iterator with no `throw()`, as
   * an array's, ends the call with that refusal as the cause. The iterable is single use.
   */
  bidiStream<Y = unknown>(
    signature: BidiStreamSignature,
    args: readonly unknown[],
    items: AsyncIterable<unknown> | Iterable<unknown>,
    options?: CallOptions,
  ): AsyncIterable<Y> {
    return this.calls.bidiStream(signature, args, items, options) as AsyncIterable<Y>;
  }

  /**
   * Calls a client-stream method (spec 8.1, shape 2): sends CALL at once, then each value `items`
   * yields as an ITEM encoded as `signature.accepts`, one at a time, and END after the last. The
   * promise resolves with the decoded RESULT, and rejects as {@link call} does; with
   * FAILED_PRECONDITION and `nx: true` when WELCOME did not grant `streams`, so connect with
   * `caps: ["streams"]` (spec 7.10); with INVALID_ARGUMENT and `nx: true` when `items` is neither an
   * async iterable nor an iterable; and with CANCELLED, the producer's error as `cause`, when
   * `items` fails or cannot be sent on. A value that does not encode, or whose ITEM is above the
   * server's `max_frame`, is thrown into `items` through its `throw()`, as a {@link StatusError}
   * with no `nx` (INVALID_ARGUMENT, or RESOURCE_EXHAUSTED): a generator that catches it and yields
   * again goes on. An iterator with no `throw()`, as an array's, ends the call instead with that
   * refusal as the cause. An ITEM past the credit the server granted waits for its CREDIT. A RESULT
   * or an ERROR before END, an abort, the deadline and the session's end stop `items` and call its
   * `return()`, which is not awaited.
   */
  clientStream<R = unknown>(
    signature: ClientStreamSignature,
    args: readonly unknown[],
    items: AsyncIterable<unknown> | Iterable<unknown>,
    options?: CallOptions,
  ): Promise<R> {
    const pending = this.calls.clientStream(signature, args, items, options);
    this.drain();
    return pending as Promise<R>;
  }

  /**
   * Sends a notification to a server method (spec 9.1): NOTIFY with the arguments encoded as
   * `signature` says. Nothing answers it, so it returns nothing. A NOTIFY a `frame` listener sends
   * leaves once the listener returns; a {@link close} before that drops it unsent (spec 9.1, at most
   * once).
   *
   * @throws {@link StatusError} with `nx`, sending nothing: UNAVAILABLE once the session has ended,
   * UNIMPLEMENTED while `resume` is granted, since NOTIFY is sequenced then and this client does not
   * number frames yet, INVALID_ARGUMENT for a metadata name outside `[a-z0-9-]`, arguments of the
   * wrong count or type, or a NOTIFY that does not encode.
   */
  notify(signature: NotifySignature, args: readonly unknown[], options?: NotifyOptions): void {
    this.calls.notify(signature, args, options);
  }

  private open(frame: Frame): StreamHandle {
    return this.session.open(frame, this.now());
  }

  private send(stream: number | StreamHandle, frame: Frame): void {
    this.session.send(stream, frame, this.now());
    this.drain();
  }

  private opened(): void {
    if (this.socket.protocol !== SUBPROTOCOL) {
      this.session.close(CloseCode.PROTOCOL_ERROR, "pavia.1 subprotocol not selected", this.now());
      return this.drain();
    }
    this.feed({ kind: "open" });
  }

  private feed(input: SessionInput): void {
    this.session.handleInput(input, this.now());
    this.drain();
  }

  private drain(): void {
    if (this.draining) return;
    this.draining = true;
    try {
      this.drainOutputs();
    } finally {
      this.draining = false;
    }
    this.arm();
  }

  private drainOutputs(): void {
    for (let output = this.polled(); output !== undefined; output = this.polled()) {
      switch (output.kind) {
        case "transmit":
          if (output.opens !== undefined) this.calls.opened(output.opens);
          this.socket.send(output.data);
          if (output.carries !== undefined) {
            if (output.carries % 2 === 0) this.calls.left(output.carries);
            else this.inbound.left(output.carries);
          }
          break;
        case "close_transport":
          this.socket.close(output.code, output.reason);
          break;
        case "contract_mismatch":
          this.mismatch = { local: output.local, remote: output.remote };
          try {
            this.warn(`pavia: contract mismatch, client ${toHex(output.local)}, server ${toHex(output.remote)}`);
          } catch {
            break;
          }
          break;
        case "established":
          this.welcomed = output.welcome;
          this.held = new Fifo();
          if (this.mismatch !== undefined) {
            this.held.push(new CustomEvent("contractMismatch", { detail: this.mismatch }));
          }
          this.resolveConnect(this);
          setTimeout(() => this.release(), 0);
          break;
        case "frame":
          this.route(output.stream, output.frame, output.on);
          break;
        case "ended":
          this.ending = output.ending;
          this.calls.end();
          this.inbound.end();
          if (this.welcomed === undefined) this.rejectConnect(new ConnectError(output.ending));
          this.settleClosed(output.ending);
          this.emit(new CustomEvent("close", { detail: output.ending }));
          break;
      }
    }
  }

  /**
   * The session's next output. While the socket's buffer is at or above {@link SEND_HIGH_WATER} only
   * the frames spec 4.3 says are always written, and the outputs that are no frame to send, come out;
   * the buffer is read before each output, since every `send` adds to it.
   */
  private polled(): SessionOutput | undefined {
    return this.session.pollOutput({ backpressure: this.socket.bufferedAmount >= SEND_HIGH_WATER });
  }

  /**
   * Hands a frame the session admitted on a stream of kind `on` to its owner. A NOTIFY, on stream 0
   * or a server lane, goes to the one notification queue: on WebSocket stream 0 and every lane share
   * it, so each lane keeps its arrival order but handlers get no parallelism across lanes (spec 9.2).
   * Any other stream-0 frame goes to `frame` events, a call stream's frame to its call, and a server
   * LANE_OPEN, which only opens its lane, nowhere. The server sends nothing on a client lane.
   */
  private route(stream: number, frame: Frame, on: StreamKind): void {
    switch (on) {
      case "control":
        if (frame.type === "NOTIFY") return this.notified(frame);
        return this.emit(new CustomEvent("frame", { detail: { stream, frame } }));
      case "server_lane":
        if (frame.type === "NOTIFY") this.notified(frame);
        return;
      case "client_call":
        return this.delivered(this.calls.receive(stream, frame));
      case "server_call":
        return this.delivered(this.inbound.receive(stream, frame));
      case "client_lane":
        return;
    }
  }

  private notified(frame: Notify): void {
    if (this.inbound.notify(frame) === "limit_exceeded") {
      this.session.close(CloseCode.LIMIT_EXCEEDED, "too many notifications wait for their handlers", this.now());
    }
  }

  private delivered(delivery: Delivery): void {
    if (delivery === "protocol_error") this.session.close(CloseCode.PROTOCOL_ERROR, undefined, this.now());
  }

  private defer(task: () => void): void {
    if (this.held === undefined) queueMicrotask(task);
    else this.deferred.push(task);
  }

  private emit(event: Event): void {
    if (this.held === undefined) this.dispatchEvent(event);
    else this.held.push(event);
  }

  private release(): void {
    const held = this.held ?? new Fifo<Event>();
    const endedBefore = this.ending !== undefined;
    for (let event = held.shift(); event !== undefined; event = held.shift()) {
      if (!endedBefore && this.ending !== undefined && event.type === "frame") continue;
      this.dispatchEvent(event);
    }
    this.held = undefined;
    for (let task = this.deferred.shift(); task !== undefined; task = this.deferred.shift()) task();
  }

  private arm(): void {
    clearTimeout(this.timer);
    const times = [this.session.pollTimeout(), this.calls.pollTimeout(), this.inbound.pollTimeout()];
    if (this.socket.bufferedAmount >= SEND_HIGH_WATER && this.session.queuedBulk) {
      times.push(this.now() + BACKPRESSURE_POLL_MS);
    }
    const due = times.filter((time) => time !== undefined);
    if (due.length === 0) return;
    const at = Math.min(...due);
    const delay = Math.min(MAX_TIMER_DELAY, Math.max(0, at - this.now()));
    this.timer = setTimeout(() => this.tick(), delay);
  }

  private tick(): void {
    this.calls.expire(this.now());
    this.inbound.expire(this.now());
    this.feed({ kind: "timeout" });
  }
}

function messageData(data: unknown): Uint8Array | ArrayBuffer | string {
  if (typeof data === "string" || isArrayBuffer(data) || ArrayBuffer.isView(data)) {
    return ArrayBuffer.isView(data) ? new Uint8Array(data.buffer, data.byteOffset, data.byteLength) : data;
  }
  return "";
}

function describeEnding(ending: Ending): string {
  switch (ending.kind) {
    case "closed":
      return `closed by the ${ending.by === "local" ? "client" : "server"} with code ${ending.code}`;
    case "rejected":
      return `rejected with code ${ending.code}: ${JSON.stringify(ending.msg)}`;
    case "transport_lost":
      return ending.code === undefined ? "the transport was lost" : `the transport closed with code ${ending.code}`;
  }
}
