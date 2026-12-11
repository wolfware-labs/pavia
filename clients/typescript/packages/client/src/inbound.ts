import { type Delivery, deadlineAt, earliestDeadline, UNARY } from "./calls.js";
import { type Codec, type DataLimits, decodeData, encodeData, isUnit } from "./data.js";
import {
  DataError,
  EncodeError,
  isErrorCode,
  isRuntimeFailure,
  runtimeFailure,
  StatusCode,
  StatusError,
} from "./errors.js";
import type { Call, CallError, Frame, Limits, Meta, Notify } from "./frames.js";
import { Fifo } from "./fifo.js";
import { type ClientMethod, findMethod, type Handlers, isMethodPath } from "./handlers.js";
import { Inflow, type InflowHost, iteratorOf, Outflow, type OutflowHost } from "./streams.js";
import { DEFAULT_MAX_CALLS } from "./session.js";
import { cutUtf8, utf8Length } from "./utf8.js";

/** How many notifications may wait for their handler when the options set no bound. */
export const DEFAULT_MAX_PENDING_NOTIFICATIONS = 1000;

/** How many bytes of notifications may wait for their handler by default: 4 MiB. */
export const DEFAULT_MAX_PENDING_NOTIFY_BYTES = 4 * 1024 * 1024;

/**
 * The bytes each waiting notification counts on top of its method name, data and metadata, for
 * what holding it costs besides its bytes, so a burst of tiny notifications is bounded too.
 */
export const NOTIFY_ENTRY_BYTES = 256;

/**
 * The bytes each metadata entry of a waiting notification counts on top of its name and value, for
 * what holding the entry costs besides its bytes, so metadata of many empty entries is bounded too.
 */
export const NOTIFY_META_ENTRY_BYTES = 64;

/** The longest ERROR message this client sends, in UTF-8 bytes; longer text is cut. */
const MAX_MESSAGE_BYTES = 1024;

const GENERIC = "internal error";

/** How many unknown method names a connection logs a NOTIFY to; past them it logs one line and stops. */
const MAX_UNKNOWN_LOGGED = 100;

const OUTSIDE_GRAMMAR = "pavia: a NOTIFY to a method name outside the grammar";
const UNKNOWN_CAPPED = `pavia: NOTIFYs to more than ${MAX_UNKNOWN_LOGGED} unknown methods; no more are logged`;

/** How many failures of one client method with one error class a connection logs, for CALL and NOTIFY each. */
const MAX_FAILURES_LOGGED = 5;

/**
 * How many kinds of failure, a method and an error class, a connection logs for CALL and for NOTIFY
 * each; past them one line says so and no more failures of that frame type are logged.
 */
const MAX_FAILURE_KINDS = 100;

/** How the application sets up the client methods it answers (spec 8.8, 9.1). */
export interface ClientMethodOptions {
  /**
   * The client methods to answer. With at least one, HELLO requests `server-calls`, and `streams`
   * when one of them is a streaming handler ({@link Handlers.serverStream}, {@link Handlers.clientStream}
   * or {@link Handlers.bidiStream}).
   */
  readonly handlers?: Handlers | undefined;
  /**
   * Send an unexpected exception's text, cut to 1024 bytes, as the INTERNAL message instead of
   * "internal error" (spec 8.4), the message of a call failure a handler lets through included
   * ({@link CallHandler}). For development only. Default false.
   */
  readonly discloseInternalErrors?: boolean | undefined;
  /**
   * How many notifications may wait behind a handler that has started and not settled. One more
   * closes the session with LIMIT_EXCEEDED. Notifications that arrive while no handler runs, such
   * as a burst in one message, are bounded by `maxPendingNotifyBytes` alone. Default
   * {@link DEFAULT_MAX_PENDING_NOTIFICATIONS}.
   */
  readonly maxPendingNotifications?: number | undefined;
  /**
   * How many bytes of waiting notifications are held, each counted as its method name, its data, its
   * metadata names and values (UTF-8 bytes of text, the length of bytes) and
   * {@link NOTIFY_META_ENTRY_BYTES} per metadata entry, plus {@link NOTIFY_ENTRY_BYTES}; a positive
   * integer. Any bound lets the largest NOTIFY this client reads through: a NOTIFY that arrives
   * while none waits is queued whatever its counted size, and the bound applies from the second
   * waiting one on. One more closes the session with LIMIT_EXCEEDED. Default
   * {@link DEFAULT_MAX_PENDING_NOTIFY_BYTES}.
   */
  readonly maxPendingNotifyBytes?: number | undefined;
}

/** {@link Inbound}'s settings, resolved from the connect options by {@link inboundOptions}. */
export interface InboundOptions {
  readonly methods: ReadonlyMap<string, ClientMethod>;
  /** HELLO `limits.max_calls`: how many server calls may run at once. */
  readonly maxCalls: bigint;
  readonly discloseInternalErrors: boolean;
  readonly maxPendingNotifications: number;
  readonly maxPendingNotifyBytes: number;
}

/**
 * The settings of `options`, with the HELLO `limits` they go with. The registry is copied, so a
 * later registration does not reach the connection.
 *
 * @throws RangeError for a `maxPendingNotifications` or a `maxPendingNotifyBytes` that is not a
 * positive integer.
 */
export function inboundOptions(options: ClientMethodOptions, limits: Limits | undefined): InboundOptions {
  const count = options.maxPendingNotifications ?? DEFAULT_MAX_PENDING_NOTIFICATIONS;
  if (!Number.isSafeInteger(count) || count < 1) {
    throw new RangeError(`maxPendingNotifications ${count} is not a positive integer`);
  }
  const bytes = options.maxPendingNotifyBytes ?? DEFAULT_MAX_PENDING_NOTIFY_BYTES;
  if (!Number.isSafeInteger(bytes) || bytes < 1) {
    throw new RangeError(`maxPendingNotifyBytes ${bytes} is not a positive integer`);
  }
  return {
    methods: options.handlers?.methods() ?? new Map(),
    maxCalls: limits?.maxCalls ?? DEFAULT_MAX_CALLS,
    discloseInternalErrors: options.discloseInternalErrors ?? false,
    maxPendingNotifications: count,
    maxPendingNotifyBytes: bytes,
  };
}

/** What {@link Inbound} needs from the session it runs on. */
export interface InboundHost {
  /** The codec WELCOME chose. */
  readonly codec: Codec;
  /** What the arguments of a server CALL or a NOTIFY may decode to (spec 12.3). */
  readonly dataLimits: DataLimits;
  /** The ITEM data each call stream toward the client starts with before a CREDIT (spec 6.4). */
  readonly startingCredit: number;
  /** Whether the session has ended. */
  readonly ended: boolean;
  /** Sends `frame` on server stream `stream`. */
  send(stream: number, frame: Frame): void;
  /**
   * The bytes of ITEM data the call on server stream `stream` may still send before the caller's
   * next CREDIT, or `undefined` when it sends no more (spec 6.4).
   */
  sendWindow(stream: number): number | undefined;
  /**
   * Drops the ITEM and END of server stream `stream` that wait to leave: the call was stopped, so
   * nothing more goes on it before its ERROR, which must not queue behind them (spec 4.3, 8.5).
   */
  discard(stream: number): void;
  /**
   * Forgets server call `stream` in the session, as complete: a call whose deadline passed after the
   * handler's END, on which nothing more is sent; the server's later frames on it are ignored.
   */
  forget(stream: number): void;
  /**
   * Runs `task` later: never inside the call that hands a frame in, and only once every frame of the
   * message being handed in has been handed in, so grants deferred from one message leave together.
   */
  defer(task: () => void): void;
  /** The monotonic clock, in milliseconds. */
  now(): number;
  /** Logs a failed notification, or a server call answered INTERNAL: method and error class only. */
  warn(message: string): void;
}

/** What a NOTIFY did to the queue: queued, dropped and logged, or one too many. */
export type NotifyDelivery = "handled" | "ignored" | "limit_exceeded";

/**
 * Where a running server call's response stands: `open` until its handler is answered; `responded`
 * once a bidirectional handler's END is queued while the caller's request half is still open;
 * `answered` once an ERROR for an ITEM that did not decode went out before the handler settled.
 * The call stays in the running table, holding its `max_calls` place, in the last two.
 */
type ResponsePhase = "open" | "responded" | "answered";

interface Running {
  readonly method: Exclude<ClientMethod, { kind: "notify" }>;
  readonly controller: AbortController;
  deadlineAt: number | undefined;
  stopped: StatusError | undefined;
  outflow: Outflow | undefined;
  inflow: Inflow | undefined;
  requestEnded: boolean;
  response: ResponsePhase;
  granting: number;
}

/** The CALL `shape` each answering kind of method takes (spec 8.1). */
const SHAPES = { call: UNARY, serverStream: 1n, clientStream: 2n, bidiStream: 3n } as const;

interface Queued {
  readonly method: Extract<ClientMethod, { kind: "notify" }>;
  readonly meta: Meta | undefined;
  readonly data: Uint8Array;
  readonly size: number;
}

/**
 * The notification lane: no handler due, the next one's start deferred, or a handler started and
 * not settled.
 */
type Lane = "idle" | "scheduled" | "running";

type Outcome = { readonly ok: true; readonly value: unknown } | { readonly ok: false; readonly error: unknown };

/**
 * The client as callee (spec 8.8): the server calls on odd streams and the notifications on
 * stream 0, dispatched to the registered {@link Handlers}. {@link Calls} is the other direction.
 *
 * A CALL is checked as spec 8.2 orders it: past HELLO `max_calls`, RESOURCE_EXHAUSTED; no handler,
 * UNIMPLEMENTED; a notification method or a shape other than the registered kind's (unary for a
 * call handler, 1 to 3 for a streaming one), INVALID_ARGUMENT; arguments that do not decode,
 * INVALID_ARGUMENT. After these, a CALL whose `deadline` is 0, which leaves
 * no time on receipt (spec 8.6), is answered DEADLINE_EXCEEDED and its handler never starts. Each
 * of these is sent with `nx`. A CANCEL or the CALL's deadline aborts the handler's signal, and
 * CANCELLED or DEADLINE_EXCEEDED is answered once the handler has settled; until the answer the
 * call holds its `max_calls` slot. A call stopped before its handler started, its deadline passed
 * by then included, is answered at once and its handler never starts. A call answered INTERNAL on
 * the handler's behalf is logged with the method and the error class, never the text, limited as
 * failed notifications are.
 *
 * A streaming call runs as the caller of spec 6.3 and 6.4 does, with the halves swapped. The values
 * a server-stream or bidirectional handler returns are pulled one at a time, each once the ITEM
 * before it has left (see {@link Inbound.left}), and END follows the last. The items of a
 * client-stream or bidirectional call reach the handler as `items`, granted back with CREDIT as
 * the handler takes them. A handler that stops reading them, or a bidirectional one that has
 * sent END, has the rest granted back, queued and arriving later, and still answers. The bytes
 * granted on a call before the host's deferred tasks run, at least every ITEM of one message,
 * leave in one CREDIT; a
 * bidirectional call keeps its `max_calls` place until the caller's END or CANCEL, or until its
 * deadline passes, which covers the whole call (spec 8.6): after the handler's END nothing may be
 * sent (spec 6.3), so the call is forgotten silently and the caller's later frames are ignored. A
 * stopped streaming call has the stream's unsent ITEM and END dropped at once (spec 8.5). Stopped
 * by CANCEL or its deadline, it is answered once its handler has settled, the iterator's
 * `return()` included; stopped by an ITEM that does not decode, it is
 * answered INVALID_ARGUMENT at once, since the caller waits on that answer (spec 8.10), and still
 * keeps its `max_calls` place until the handler settles, when nothing more is sent.
 * Every ERROR message is cut to 1024 UTF-8 bytes, and one with a lone surrogate, which has no
 * UTF-8 form, is sent empty, so text a refusal echoes or a handler throws never costs the code.
 *
 * Notifications on a lane run one at a time in arrival order, the next after the previous
 * handler's promise settled (spec 9.2). On WebSocket stream 0 and every server lane share this one
 * queue: each lane keeps its order, and handlers get no parallelism across lanes, which WebSocket
 * lane streams do not give either (spec 9.2). They wait as raw bytes and decode when their handler
 * starts. The bytes waiting are bounded at all times, except that a notification arriving while
 * none waits is queued whatever its size; the count only while a handler has started and not
 * settled, so a burst a fast handler drains is not refused for its length. Failures are
 * logged with the method and the error class, never the arguments, and nothing is sent (spec 9.1):
 * the first 5 of each method and class, then one line saying no more of them are logged, for at
 * most 100 such pairs; past them one line says so and no more failures are logged.
 * A NOTIFY to a method with no notification handler is logged once per name, with the name only
 * when it is a `service/method` path of names of at most 255 bytes and a fixed text otherwise,
 * for at most 100 names; past them one line says so and no more are logged.
 */
export class Inbound {
  private readonly running = new Map<number, Running>();
  private readonly queue = new Fifo<Queued>();
  private queuedBytes = 0;
  private lane: Lane = "idle";
  private closed = false;
  private readonly unknownLog = new LogLimit((message) => this.log(message), 1, MAX_UNKNOWN_LOGGED, UNKNOWN_CAPPED);
  private readonly callFailures = this.failureLog("CALL");
  private readonly notifyFailures = this.failureLog("NOTIFY");

  constructor(
    private readonly host: InboundHost,
    private readonly options: InboundOptions,
  ) {}

  /** The bytes of the notifications waiting for their handler. */
  get pendingNotifyBytes(): number {
    return this.queuedBytes;
  }

  /** The earliest deadline of a running server call, or `undefined` when none has one. */
  pollTimeout(): number | undefined {
    return earliestDeadline(this.running.values());
  }

  /**
   * Stops, with DEADLINE_EXCEEDED, every server call whose deadline has passed (spec 8.6), and
   * forgets, sending nothing, a bidirectional call whose handler has already sent END.
   */
  expire(now: number): void {
    for (const [stream, call] of this.running) this.expireCall(stream, call, now);
  }

  /**
   * Hands a frame received on server call stream `stream` to its call. The session has already
   * kept spec 6.1's order, so CALL opens a call on a new ID and another frame names a stream the
   * server opened: one that holds no running call any more is ignored. On a running call, CANCEL
   * stops it, or forgets a bidirectional call whose handler has sent END; CREDIT goes to the
   * handler's outgoing items and ITEM and END to its `items`, where the shape has them, and is
   * ignored or breaks the protocol where it has not; any other frame breaks the protocol.
   */
  receive(stream: number, frame: Frame): Delivery {
    if (frame.type === "CALL") {
      this.open(stream, frame);
      return "handled";
    }
    const call = this.running.get(stream);
    if (call === undefined) return "ignored";
    switch (frame.type) {
      case "CANCEL":
        if (call.response === "responded") this.forgetResponded(stream, call, StatusCode.CANCELLED);
        else this.stop(stream, call, StatusCode.CANCELLED, "cancelled");
        return "handled";
      case "CREDIT":
        if (call.outflow === undefined) return "ignored";
        call.outflow.credited();
        return "handled";
      case "ITEM":
        if (call.inflow === undefined) return "protocol_error";
        call.inflow.item(frame.data);
        return "handled";
      case "END":
        if (call.inflow === undefined) return "protocol_error";
        call.requestEnded = true;
        if (call.response === "responded") this.forgetResponded(stream, call);
        else call.inflow.end(frame.meta);
        return "handled";
      default:
        return "protocol_error";
    }
  }

  /** Queues a NOTIFY from the control stream or a server lane for its handler. */
  notify(frame: Notify): NotifyDelivery {
    if (this.closed) return "ignored";
    const method = findMethod(this.options.methods, frame.method);
    if (method?.kind !== "notify") {
      this.logUnknown(frame.method);
      return "ignored";
    }
    const size = NOTIFY_ENTRY_BYTES + frame.method.length + frame.data.length + metaBytes(frame.meta);
    const { maxPendingNotifications, maxPendingNotifyBytes } = this.options;
    const crowded = this.lane === "running" && this.queue.length >= maxPendingNotifications;
    const overBound = this.queue.length > 0 && this.queuedBytes + size > maxPendingNotifyBytes;
    if (crowded || overBound) {
      return "limit_exceeded";
    }
    this.queue.push({ method, meta: ownMeta(frame.meta), data: frame.data.slice(), size });
    this.queuedBytes += size;
    this.pump();
    return "handled";
  }

  /** The ITEM sent last on server stream `stream` has left the session: its handler may be pulled for the next. */
  left(stream: number): void {
    this.running.get(stream)?.outflow?.left();
  }

  /** Aborts every running handler and drops the waiting notifications: the session ended. */
  end(): void {
    this.closed = true;
    const ended = new StatusError(StatusCode.UNAVAILABLE, "the session ended");
    for (const call of this.running.values()) {
      call.controller.abort(ended);
      call.inflow?.fail(ended);
      void call.outflow?.stop();
    }
    this.running.clear();
    this.queue.clear();
    this.queuedBytes = 0;
  }

  private open(stream: number, frame: Call): void {
    const { methods, maxCalls } = this.options;
    if (BigInt(this.running.size) >= maxCalls) {
      const running = `${this.running.size} server calls are running, HELLO max_calls`;
      return this.refuse(stream, StatusCode.RESOURCE_EXHAUSTED, running);
    }
    const method = findMethod(methods, frame.method);
    if (method === undefined) return this.refuse(stream, StatusCode.UNIMPLEMENTED, "no handler for this method");
    if (method.kind === "notify") {
      return this.refuse(stream, StatusCode.INVALID_ARGUMENT, "the method is a notification");
    }
    if (frame.shape !== SHAPES[method.kind]) {
      const shape = method.kind === "call" ? "unary" : `shape ${SHAPES[method.kind]}`;
      return this.refuse(stream, StatusCode.INVALID_ARGUMENT, `the method is ${shape}, not shape ${frame.shape}`);
    }
    const { signature } = method;
    let args: readonly unknown[];
    try {
      args = decodeData(
        { tuple: signature.params },
        signature.types,
        frame.data,
        this.host.codec,
        this.host.dataLimits,
      ) as unknown[];
    } catch (error) {
      if (!(error instanceof DataError)) throw error;
      return this.refuse(stream, StatusCode.INVALID_ARGUMENT, `the arguments do not decode: ${error.message}`);
    }
    if (frame.deadline === 0n) {
      return this.refuse(stream, StatusCode.DEADLINE_EXCEEDED, "the call arrived with no time left");
    }
    const call: Running = {
      method,
      controller: new AbortController(),
      deadlineAt: frame.deadline === undefined ? undefined : deadlineAt(this.host.now(), frame.deadline),
      stopped: undefined,
      outflow: undefined,
      inflow: undefined,
      requestEnded: false,
      response: "open",
      granting: 0,
    };
    if (method.kind === "clientStream" || method.kind === "bidiStream") {
      call.inflow = new Inflow(this.inflowHost(stream, call), method.signature.accepts, method.signature.types);
    }
    this.running.set(stream, call);
    const meta = ownMeta(frame.meta);
    this.host.defer(() => this.start(stream, call, args, meta));
  }

  private start(stream: number, call: Running, args: readonly unknown[], meta: Meta | undefined): void {
    if (this.running.get(stream) !== call) return;
    const now = this.host.now();
    this.expireCall(stream, call, now);
    if (call.stopped !== undefined) return this.answer(stream, call, { ok: true, value: undefined });
    const deadline = call.deadlineAt === undefined ? undefined : call.deadlineAt - now;
    const context = { signal: call.controller.signal, meta, deadline };
    const { method } = call;
    if (method.kind === "call" || method.kind === "clientStream") {
      const { inflow } = call;
      const run = () =>
        method.kind === "call" ? method.run(args, context) : method.run(args, inflow as Inflow, context);
      new Promise((resolve) => resolve(run())).then(
        (value) => this.answer(stream, call, { ok: true, value }),
        (error: unknown) => this.answer(stream, call, { ok: false, error }),
      );
      return;
    }
    if (method.kind === "serverStream") this.startItems(stream, call, method, () => method.run(args, context));
    else this.startItems(stream, call, method, () => method.run(args, call.inflow as Inflow, context));
  }

  private startItems(
    stream: number,
    call: Running,
    method: Extract<ClientMethod, { kind: "serverStream" | "bidiStream" }>,
    run: () => AsyncIterable<unknown> | Iterable<unknown>,
  ): void {
    let iterator: AsyncIterator<unknown> | undefined;
    try {
      iterator = iteratorOf(run());
      if (iterator === undefined) throw new TypeError("the handler did not return an iterable");
    } catch (error) {
      return this.answer(stream, call, { ok: false, error });
    }
    const { yields, types } = method.signature;
    call.outflow = new Outflow(this.outflowHost(stream, call), iterator, yields, types);
    if (call.stopped === undefined) return call.outflow.start();
    void call.outflow.stop().then(() => this.answer(stream, call, { ok: true, value: undefined }));
  }

  private inflowHost(stream: number, call: Running): InflowHost {
    const host = this.host;
    return {
      get codec() {
        return host.codec;
      },
      get dataLimits() {
        return host.dataLimits;
      },
      credit: host.startingCredit,
      drains: true,
      grant: (bytes) => {
        if (this.running.get(stream) !== call || host.ended) return;
        call.granting += bytes;
        if (call.granting === bytes) host.defer(() => this.flushGrant(stream, call));
      },
      undecodable: (cause) => {
        if (call.stopped !== undefined) return call.stopped;
        this.stop(stream, call, StatusCode.INVALID_ARGUMENT, `an ITEM does not decode: ${cause.message}`);
        this.answerNow(stream, call);
        return call.stopped;
      },
      trailers: () => {},
      stop: () => {},
    };
  }

  /**
   * Sends the bytes granted on `call` since its last CREDIT as one CREDIT, from a task of the host's
   * `defer`: every grant made before it runs, the ITEMs of one message at least, leaves together,
   * once per call (spec 6.4). Nothing goes once the call is forgotten or answered: its ERROR has
   * completed the call in the session, which takes no CREDIT on it any more.
   */
  private flushGrant(stream: number, call: Running): void {
    const credit = call.granting;
    call.granting = 0;
    if (this.running.get(stream) !== call || call.response === "answered" || this.host.ended) return;
    this.host.send(stream, { type: "CREDIT", credit: BigInt(credit) });
  }

  private outflowHost(stream: number, call: Running): OutflowHost {
    const host = this.host;
    return {
      get codec() {
        return host.codec;
      },
      item: (data) => host.send(stream, { type: "ITEM", data }),
      end: () => {
        host.send(stream, { type: "END" });
        if (this.running.get(stream) !== call) return;
        if (call.inflow === undefined || call.requestEnded) {
          this.running.delete(stream);
          return void call.inflow?.return();
        }
        call.response = "responded";
        void call.inflow.return();
      },
      sendWindow: () => host.sendWindow(stream),
      defer: (task) => host.defer(task),
      fail: (cause) => this.answer(stream, call, { ok: false, error: cause }),
    };
  }

  private expireCall(stream: number, call: Running, now: number): void {
    if (call.deadlineAt === undefined || now < call.deadlineAt) return;
    if (call.response !== "responded") {
      return this.stop(stream, call, StatusCode.DEADLINE_EXCEEDED, "deadline exceeded");
    }
    this.forgetResponded(stream, call, StatusCode.DEADLINE_EXCEEDED);
  }

  /**
   * Forgets a bidirectional call whose handler has sent END, here and in the session, sending
   * nothing (spec 6.3): the caller's END completes it, while a CANCEL or the deadline, given as
   * `stop`, also aborts the handler's signal with that code.
   */
  private forgetResponded(
    stream: number,
    call: Running,
    stop?: typeof StatusCode.CANCELLED | typeof StatusCode.DEADLINE_EXCEEDED,
  ): void {
    this.running.delete(stream);
    this.host.forget(stream);
    if (stop === undefined) return;
    const message = stop === StatusCode.CANCELLED ? "cancelled" : "deadline exceeded";
    call.controller.abort(runtimeFailure(new StatusError(stop, message)));
  }

  private stop(stream: number, call: Running, code: StatusCode, message: string): void {
    call.deadlineAt = undefined;
    if (call.stopped !== undefined) return;
    call.stopped = runtimeFailure(new StatusError(code, message));
    call.controller.abort(call.stopped);
    call.inflow?.fail(call.stopped);
    if (call.outflow === undefined) return;
    this.host.discard(stream);
    void call.outflow.stop().then(() => this.answer(stream, call, { ok: true, value: undefined }));
  }

  /**
   * Answers a stopped call at once, before its handler settles: an ITEM that does not decode
   * leaves the caller waiting on the answer (spec 8.10). The call keeps its `max_calls` place until
   * the handler settles, and {@link answer} then sends nothing more.
   */
  private answerNow(stream: number, call: Running): void {
    const { stopped } = call;
    if (stopped === undefined || call.response !== "open" || this.running.get(stream) !== call) return;
    call.response = "answered";
    this.transmit(stream, errorFrame(stopped.code, stopped.message), call.method.signature.method);
  }

  private answer(stream: number, call: Running, outcome: Outcome): void {
    if (this.running.get(stream) !== call) return;
    this.running.delete(stream);
    void call.inflow?.return();
    if (call.response === "answered") return;
    const { method } = call.method.signature;
    let frame: Frame;
    try {
      frame = this.answerOf(call, outcome);
    } catch {
      this.logFailure(this.callFailures, `pavia: CALL ${method} failed`, outcome.ok ? undefined : outcome.error);
      frame = errorFrame(StatusCode.INTERNAL, GENERIC);
    }
    this.transmit(stream, frame, method);
  }

  private answerOf(call: Running, outcome: Outcome): Frame {
    if (call.stopped !== undefined) return errorFrame(call.stopped.code, call.stopped.message);
    const { signature } = call.method;
    const { method } = signature;
    if (outcome.ok) {
      if (!("returns" in signature)) return this.internal(method, new TypeError("a stream answers with END"));
      try {
        const value = outcome.value === undefined && isUnit(signature.returns, signature.types) ? null : outcome.value;
        return { type: "RESULT", data: encodeData(signature.returns, signature.types, value, this.host.codec) };
      } catch (error) {
        return this.internal(method, error);
      }
    }
    const { error } = outcome;
    if (!(error instanceof StatusError) || isRuntimeFailure(error)) return this.internal(method, error);
    let data: Uint8Array = new Uint8Array();
    if (error.detail !== undefined) {
      if (signature.error === undefined) return this.internal(method, error);
      try {
        data = encodeData(signature.error, signature.types, error.detail, this.host.codec);
      } catch (failure) {
        return this.internal(method, failure);
      }
    }
    const code = isErrorCode(error.code) ? error.code : StatusCode.INTERNAL;
    return { ...errorFrame(code, error.message), ...(error.meta === undefined ? {} : { meta: error.meta }), data };
  }

  private internal(method: string | undefined, error: unknown): CallError {
    if (method !== undefined) this.logFailure(this.callFailures, `pavia: CALL ${method} failed`, error);
    return errorFrame(StatusCode.INTERNAL, this.options.discloseInternalErrors ? disclosed(error) : GENERIC);
  }

  private refuse(stream: number, code: StatusCode, message: string): void {
    this.transmit(stream, { ...errorFrame(code, message), nx: true });
  }

  private transmit(stream: number, frame: Frame, method?: string): void {
    if (this.host.ended) return;
    try {
      this.host.send(stream, frame);
    } catch (error) {
      const fallback =
        error instanceof EncodeError && error.kind === "frame_too_large"
          ? errorFrame(StatusCode.RESOURCE_EXHAUSTED, "the answer is larger than the server reads")
          : this.internal(method, error);
      this.host.send(stream, fallback);
    }
  }

  private pump(): void {
    if (this.lane !== "idle" || this.queue.length === 0) return;
    this.lane = "scheduled";
    this.host.defer(() => this.runNext());
  }

  private runNext(): void {
    const next = this.queue.shift();
    if (next === undefined) {
      this.lane = "idle";
      return;
    }
    this.queuedBytes -= next.size;
    const { signature, run } = next.method;
    const done = () => {
      this.lane = "idle";
      this.pump();
    };
    const failed = (error: unknown) => {
      this.logFailure(this.notifyFailures, `pavia: NOTIFY ${signature.method} failed`, error);
      done();
    };
    let args: readonly unknown[];
    try {
      args = decodeData(
        { tuple: signature.params },
        signature.types,
        next.data,
        this.host.codec,
        this.host.dataLimits,
      ) as unknown[];
    } catch (error) {
      return failed(error);
    }
    this.lane = "running";
    new Promise((resolve) => resolve(run(args, { meta: next.meta }))).then(done, failed);
  }

  private logUnknown(path: string): void {
    const message = isMethodPath(path) ? `pavia: NOTIFY to unknown method ${JSON.stringify(path)}` : OUTSIDE_GRAMMAR;
    this.unknownLog.write(message);
  }

  private failureLog(type: "CALL" | "NOTIFY"): LogLimit {
    const full = `pavia: ${type} failures of more than ${MAX_FAILURE_KINDS} kinds; no more are logged`;
    return new LogLimit((message) => this.log(message), MAX_FAILURES_LOGGED, MAX_FAILURE_KINDS, full);
  }

  private logFailure(log: LogLimit, prefix: string, error: unknown): void {
    const message = `${prefix}: ${errorClass(error)}`;
    log.write(message, `${message} again; no more of these are logged`);
  }

  private log(message: string): void {
    try {
      this.host.warn(message);
    } catch {
      return;
    }
  }
}

/**
 * A log that writes each message at most `perKind` times, then its closing line if it has one, and
 * remembers at most `maxKinds` messages: a new one past them writes `fullLine` once, and nothing is
 * written after it. So a peer that repeats a frame cannot fill the log.
 */
class LogLimit {
  private readonly counts = new Map<string, number>();
  private full = false;

  constructor(
    private readonly log: (message: string) => void,
    private readonly perKind: number,
    private readonly maxKinds: number,
    private readonly fullLine: string,
  ) {}

  /** Writes `message`, or `closing` in its place the first time the message is past its limit. */
  write(message: string, closing?: string): void {
    if (this.full) return;
    const count = this.counts.get(message) ?? 0;
    if (count === 0 && this.counts.size === this.maxKinds) {
      this.full = true;
      return this.log(this.fullLine);
    }
    if (count > this.perKind) return;
    this.counts.set(message, count + 1);
    if (count < this.perKind) this.log(message);
    else if (closing !== undefined) this.log(closing);
  }
}

function metaBytes(meta: Meta | undefined): number {
  let bytes = 0;
  for (const [name, value] of meta ?? []) {
    const valueBytes = typeof value === "string" ? utf8Length(value) : value.length;
    bytes += NOTIFY_META_ENTRY_BYTES + utf8Length(name) + valueBytes;
  }
  return bytes;
}

function ownMeta(meta: Meta | undefined): Meta | undefined {
  if (meta === undefined) return undefined;
  const own = new Map<string, string | Uint8Array>();
  for (const [name, value] of meta) own.set(name, typeof value === "string" ? value : value.slice());
  return own;
}

function errorFrame(code: StatusCode, msg: string): CallError {
  return { type: "ERROR", code: BigInt(code), msg: cutUtf8(msg, MAX_MESSAGE_BYTES) ?? "", data: new Uint8Array() };
}

function disclosed(error: unknown): string {
  try {
    return error instanceof Error ? error.message : String(error);
  } catch {
    return GENERIC;
  }
}

function errorClass(error: unknown): string {
  try {
    const name: unknown = error instanceof Error ? error.name : undefined;
    return typeof name === "string" ? name : typeof error;
  } catch {
    return typeof error;
  }
}
