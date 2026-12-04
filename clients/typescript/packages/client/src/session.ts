import { compareBytes } from "./bytes.js";
import { grantedCaps, grantsOnlyRequested, serverFrameAllowed } from "./caps.js";
import { PEER_HEADER_SIZE } from "./cbor.js";
import type { Codec } from "./data.js";
import { CloseCode, closeCodeFromWire, EncodeError, ProtocolError } from "./errors.js";
import { Fifo } from "./fifo.js";
import {
  type Auth,
  type ClientInfo,
  type Close,
  decodeFrame,
  type Frame,
  type Hello,
  type Limits,
  toRawFrame,
  type Welcome,
} from "./frames.js";
import { cutUtf8 } from "./utf8.js";
import {
  CONTROL_STREAM,
  decodeMessage,
  encodeMessages,
  MAX_FRAME_FLOOR,
  type RawFrame,
  refuseLargeFrame,
} from "./wire.js";

/** The `max_frame` this runtime accepts when the options set none (spec 16). */
export const DEFAULT_MAX_FRAME = 1_048_576;

/** HELLO `limits.max_calls` when the options set none: server calls this client runs at once (spec 6.5, 16). */
export const DEFAULT_MAX_CALLS = 100n;

/** How long the transport and HELLO may take to reach WELCOME or REJECT, in ms (spec 7.1, 16). */
export const DEFAULT_HANDSHAKE_TIMEOUT = 10_000;

/** The `client` map sent in HELLO when the options set none. */
export const CLIENT_INFO: ClientInfo = { name: "pavia-ts", version: "0.1.0-alpha.0" };

/** What the session offers in HELLO and how it bounds what it receives. */
export interface SessionOptions {
  /** Codecs in preference order (HELLO key 16). Default `["cbor"]`. */
  readonly codecs?: readonly Codec[] | undefined;
  /** Capabilities requested (key 18). */
  readonly caps?: readonly string[] | undefined;
  /**
   * Limits on frames sent to this client (key 21). `max_frame` also bounds what this side reads,
   * default {@link DEFAULT_MAX_FRAME}; `max_frame` and `window` may not be below 64 KiB (spec 4.1).
   */
  readonly limits?: Limits | undefined;
  /** The fingerprint of the manifest the client was generated from (key 24, spec 12.5). */
  readonly contract?: Uint8Array | undefined;
  /** Credentials (key 33). */
  readonly auth?: Auth | undefined;
  /** The client library (key 34). Default {@link CLIENT_INFO}. */
  readonly client?: ClientInfo | undefined;
  /** Milliseconds from the start of the session to WELCOME. Default {@link DEFAULT_HANDSHAKE_TIMEOUT}. */
  readonly handshakeTimeout?: number | undefined;
}

/** Something that happened to the transport, at a time the driver passes with it. */
export type SessionInput =
  | { readonly kind: "open" }
  | { readonly kind: "message"; readonly data: Uint8Array | ArrayBuffer | string }
  | { readonly kind: "transport_closed"; readonly code?: number | undefined }
  | { readonly kind: "timeout" };

/** How a session ended. */
export type Ending =
  | {
      readonly kind: "closed";
      readonly code: CloseCode;
      readonly msg?: string | undefined;
      readonly by: "local" | "peer";
    }
  | {
      readonly kind: "rejected";
      readonly code: CloseCode;
      readonly msg: string;
      readonly retry?: bigint | undefined;
    }
  | { readonly kind: "transport_lost"; readonly code?: number | undefined };

/** What the driver must do, in the order {@link ClientSession.pollOutput} returns it. */
export type SessionOutput =
  | { readonly kind: "transmit"; readonly data: Uint8Array }
  | { readonly kind: "close_transport"; readonly code: number; readonly reason: string }
  | { readonly kind: "established"; readonly welcome: Welcome }
  | { readonly kind: "contract_mismatch"; readonly local: Uint8Array; readonly remote: Uint8Array }
  | { readonly kind: "frame"; readonly stream: number; readonly frame: Frame }
  | {
      readonly kind: "ended";
      readonly ending: Ending;
      /**
       * The client streams whose opening frame (CALL or LANE_OPEN) was still queued when the session
       * ended, whatever ended it, and was dropped before it left, in order; absent when none was.
       * Nothing was sent on them.
       */
      readonly unsent?: readonly number[] | undefined;
    };

type Transmit = Extract<SessionOutput, { kind: "transmit" }>;

/** The opening frame of a client stream, from when it is queued until it leaves or is withdrawn. */
interface Opening {
  withdrawn: boolean;
}

/**
 * A frame queued to send, with the stream it opens when {@link ClientSession.open} queued it, or the
 * opening frame it waits behind when {@link ClientSession.send} queued it before that frame left.
 */
interface Queued {
  readonly raw: RawFrame;
  readonly stream: number;
  readonly opens: number | undefined;
  readonly behind: Opening | undefined;
}

/**
 * A priority class of spec 6.6, highest first: (1) PING, PONG, CLOSE; (2) CANCEL, CREDIT, RESULT,
 * ERROR, END, ACK; (3) the other control and lane frames; (4) CALL and ITEM; (5) emulated datagrams.
 */
type Priority = 1 | 2 | 3 | 4 | 5;

/** The classes below the first, each a queue of its own, in the order they are polled. */
type QueuedPriority = Exclude<Priority, 1>;
const QUEUED_PRIORITIES: readonly QueuedPriority[] = [2, 3, 4, 5];

/**
 * The class every opening frame waits in, CALL's, with every frame sent on a stream whose opening
 * frame has not left: client streams then open in ID order, and nothing leaves on a stream above
 * the highest opened (spec 6.1).
 */
const OPENING_PRIORITY: QueuedPriority = 4;

/** The priority class of a frame of type `type` (spec 6.6). */
function priorityOf(type: Frame["type"]): Priority {
  switch (type) {
    case "PING":
    case "PONG":
    case "CLOSE":
      return 1;
    case "CANCEL":
    case "CREDIT":
    case "RESULT":
    case "ERROR":
    case "END":
    case "ACK":
      return 2;
    case "HELLO":
    case "WELCOME":
    case "REJECT":
    case "GOAWAY":
    case "AUTH_REFRESH":
    case "AUTH_RESULT":
    case "AUTH_EXPIRING":
    case "REQUEST_ERROR":
    case "NOTIFY":
    case "LANE_OPEN":
    case "SUBSCRIBE":
    case "SUBSCRIBED":
    case "UNSUBSCRIBE":
    case "UNSUBSCRIBED":
    case "PUBLICATION":
    case "PRESENCE":
    case "DGRAM_BIND":
    case "EXTENSION":
      return 3;
    case "CALL":
    case "ITEM":
      return 4;
    case "DATAGRAM":
      return 5;
  }
}

type State =
  | { readonly kind: "connecting"; readonly deadline: number }
  | { readonly kind: "handshaking"; readonly deadline: number }
  | {
      readonly kind: "established";
      readonly welcome: Welcome;
      readonly granted: ReadonlySet<string>;
      readonly hb: number;
      readonly idle: number;
      readonly peerMaxFrame: number;
      pingAt: number;
      idleAt: number;
    }
  | { readonly kind: "ended" };

/** Frame types that travel on stream 0 only (spec 5.6). */
const CONTROL_ONLY: ReadonlySet<Frame["type"]> = new Set<Frame["type"]>([
  "HELLO",
  "WELCOME",
  "REJECT",
  "PING",
  "PONG",
  "GOAWAY",
  "CLOSE",
  "AUTH_REFRESH",
  "AUTH_RESULT",
  "ACK",
  "AUTH_EXPIRING",
  "REQUEST_ERROR",
  "SUBSCRIBE",
  "SUBSCRIBED",
  "UNSUBSCRIBE",
  "UNSUBSCRIBED",
  "PUBLICATION",
  "PRESENCE",
  "DATAGRAM",
  "DGRAM_BIND",
]);

/** Frame types a client never receives on stream 0: client-to-server ones and stream frames. */
const NOT_ON_CONTROL: ReadonlySet<Frame["type"]> = new Set<Frame["type"]>([
  "HELLO",
  "AUTH_REFRESH",
  "SUBSCRIBE",
  "UNSUBSCRIBE",
  "CALL",
  "ITEM",
  "END",
  "RESULT",
  "ERROR",
  "CANCEL",
  "CREDIT",
  "LANE_OPEN",
]);

const VERSION = 1n;

/** A session ID as spec 7.2 writes it: URL-safe text of 1 to 64 characters. */
const SESSION_ID = /^[A-Za-z0-9_-]{1,64}$/;
const WEBSOCKET_CLOSE_BASE = 4000;
const CLOSE_REASON_BYTES = 123;

/**
 * The client side of one session (spec 7) without I/O, after the driver loop of the C0.7 design
 * record: the driver feeds {@link SessionInput}s with {@link handleInput}, drains
 * {@link pollOutput} until it returns `undefined`, and arms one timer for {@link pollTimeout}.
 * Time is an argument, in milliseconds on any monotonic clock.
 *
 * ```text
 *  connecting ──open: HELLO──▶ handshaking ──WELCOME──▶ established
 *
 *  connecting, handshaking   deadline                    ▶ HANDSHAKE_TIMEOUT
 *  connecting                a message before open       ▶ PROTOCOL_ERROR, no HELLO sent
 *  handshaking               REJECT                      ▶ ended, rejected
 *  handshaking               WELCOME with another        ▶ CLOSE PROTOCOL_ERROR
 *                            version, an unoffered codec
 *                            or an unrequested capability,
 *                            or without `limits.window`,
 *                            a session ID outside 7.2's form,
 *                            or `resume` granted without
 *                            `token` and `resume_window`
 *  handshaking               any frame but WELCOME,      ▶ CLOSE PROTOCOL_ERROR
 *                            REJECT or CLOSE on stream 0
 *  established               PING                        ▶ PONG with the same bytes
 *  established               hb with nothing sent        ▶ PING
 *  established               idle with nothing received  ▶ CLOSE IDLE_TIMEOUT
 *  any                       text message, bad WsFrame   ▶ CLOSE with the error's code
 *  any                       CLOSE received              ▶ ended, closed by the peer
 * ```
 *
 * Before WELCOME, frames sent stay under the 64 KiB `max_frame` floor every server honors; after
 * it, under the server's `max_frame`, read as at most 2^53 - 1 (spec 4.1). Every received message
 * is read with this side's `max_frame`. A frame on the wrong kind of stream or in the wrong
 * direction, or one that needs a capability WELCOME did not grant, closes with PROTOCOL_ERROR
 * (spec 5.6, 7.10), and so does one on a client stream above the highest opened when it arrives
 * (spec 6.1); frames on call and lane streams go to the call layer as `frame` outputs, which
 * checks them further. Extension frames (0x80 and up) are ignored:
 * this runtime understands none of them (spec 5.6). Every ending yields one `ended` output, last,
 * and drops the frames {@link send} and {@link open} queued that have not left yet; every ending
 * but a local close (REJECT, the server's CLOSE, a lost transport) also drops the PING and PONG
 * still queued, since nothing is sent after it (spec 4.1).
 */
export class ClientSession {
  private state: State;
  private readonly urgent = new Fifo<SessionOutput>();
  private readonly transmits: Readonly<Record<QueuedPriority, Fifo<Queued>>> = {
    2: new Fifo(),
    3: new Fifo(),
    4: new Fifo(),
    5: new Fifo(),
  };
  /** The client streams whose opening frame is queued or the ending dropped, until withdrawn. */
  private readonly unopened = new Map<number, Opening>();
  private readonly outputs = new Fifo<SessionOutput>();
  private now: number;
  private nextStream = 2;
  private lastOpened = 0;
  private readonly hello: Hello;
  private readonly helloFrame: RawFrame;
  private readonly maxFrame: number;

  /**
   * Starts a session at `now`, before its transport is open; the handshake deadline runs from here.
   *
   * @throws {@link EncodeError} when the options make a HELLO no server accepts: `limits_below_floor`
   * for `max_frame` or `window` below 64 KiB, `invalid_field` for a fingerprint that is not 32 bytes,
   * `frame_too_large` for a HELLO whose header is above 16 KiB (a long `auth` token). HELLO has no
   * data section, so such a HELLO also stays under the 64 KiB a server reads before WELCOME.
   * @throws RangeError when `handshakeTimeout` is not a positive finite number of milliseconds.
   */
  constructor(options: SessionOptions, now: number) {
    const handshakeTimeout = options.handshakeTimeout ?? DEFAULT_HANDSHAKE_TIMEOUT;
    if (!Number.isFinite(handshakeTimeout) || handshakeTimeout <= 0) {
      throw new RangeError(`handshakeTimeout ${handshakeTimeout} is not a positive number of milliseconds`);
    }
    this.now = now;
    this.hello = helloOf(options);
    this.helloFrame = toRawFrame(this.hello);
    refuseLargeHeader(this.helloFrame);
    this.maxFrame = safeNumber(options.limits?.maxFrame ?? BigInt(DEFAULT_MAX_FRAME));
    this.state = { kind: "connecting", deadline: now + handshakeTimeout };
  }

  /** The WELCOME, once the session is established. */
  get welcome(): Welcome | undefined {
    return this.state.kind === "established" ? this.state.welcome : undefined;
  }

  /** Whether the session has ended; it then ignores every input. */
  get ended(): boolean {
    return this.state.kind === "ended";
  }

  /** When the driver must feed a `timeout` input, or `undefined` when no timer runs. */
  pollTimeout(): number | undefined {
    switch (this.state.kind) {
      case "connecting":
      case "handshaking":
        return this.state.deadline;
      case "established":
        return Math.min(this.state.pingAt, this.state.idleAt);
      case "ended":
        return undefined;
    }
  }

  /**
   * The next output, or `undefined` when there is nothing to do until the next input. The frames
   * of the first priority class of spec 6.6 (PING, PONG, CLOSE) come first, with the
   * `contract_mismatch` and `established` outputs of WELCOME, in order; then the frames
   * {@link send} and {@link open} queued, class by class (CANCEL, RESULT and ERROR; then NOTIFY and
   * the other control and lane frames; then CALL; spec 6.6), in order within a class, but for the
   * opening frames {@link withdraw} took back and the frames waiting behind them; then the frames
   * received and the other outputs, `ended` last. Each is a queue of its own, so an urgent output
   * never moves the ones already waiting. A frame sent while the driver hands on a received frame
   * leaves before the next received frame is handed on. Every opening frame, and every frame sent
   * on a stream whose opening frame has not left, waits in CALL's class, so streams open in ID
   * order and nothing leaves on a stream above the highest opened (spec 6.1).
   */
  pollOutput(): SessionOutput | undefined {
    const urgent = this.urgent.shift();
    if (urgent !== undefined) return urgent;
    for (const priority of QUEUED_PRIORITIES) {
      const transmits = this.transmits[priority];
      for (let queued = transmits.shift(); queued !== undefined; queued = transmits.shift()) {
        if (queued.behind?.withdrawn === true) continue;
        if (queued.opens === undefined) return this.encoded(queued.stream, queued.raw);
        if (!this.unopened.delete(queued.opens)) continue;
        this.lastOpened = queued.opens;
        return this.encoded(queued.stream, queued.raw);
      }
    }
    return this.outputs.shift();
  }

  /** Applies one input that arrived at `now`. Drain {@link pollOutput} afterwards. */
  handleInput(input: SessionInput, now: number): void {
    if (this.state.kind === "ended") return;
    this.now = now;
    const state = this.state;
    const pastHandshake = (state.kind === "connecting" || state.kind === "handshaking") && now >= state.deadline;
    if (input.kind === "transport_closed") return this.transportClosed(input.code);
    if (pastHandshake) return this.close(CloseCode.HANDSHAKE_TIMEOUT);
    switch (input.kind) {
      case "open":
        if (state.kind !== "connecting") return;
        this.state = { kind: "handshaking", deadline: state.deadline };
        return this.transmit(CONTROL_STREAM, this.hello, this.helloFrame);
      case "message":
        if (state.kind === "connecting") return this.close(CloseCode.PROTOCOL_ERROR);
        this.receive(input.data);
        return this.sendDuePing();
      case "timeout":
        if (state.kind === "established" && now >= state.idleAt) return this.close(CloseCode.IDLE_TIMEOUT);
        return this.sendDuePing();
    }
  }

  /**
   * The highest client stream ID opened so far, or 0 before the first: a stream opens when its
   * opening frame leaves {@link pollOutput}, so one {@link withdraw} took back never opens (spec 6.1).
   */
  get lastStream(): number {
    return this.lastOpened;
  }

  /**
   * Opens the next client stream with `frame` (CALL or LANE_OPEN) at `now` and returns its ID:
   * even, from 2, never reused on this transport (spec 6.1). The ID is taken only once the frame
   * is queued, so a frame {@link send} refuses leaves it to the next one. The session holds
   * `frame.data` until the frame leaves {@link pollOutput} or is dropped: do not change it before.
   *
   * @throws {@link EncodeError} as {@link send} does, and `stream_id_out_of_range` once the IDs pass
   * 2^53 - 1.
   */
  open(frame: Frame, now: number): number {
    const stream = this.nextStream;
    if (!Number.isSafeInteger(stream)) throw new EncodeError("stream_id_out_of_range", "client stream IDs are used up");
    this.queue(stream, frame, now, stream);
    this.nextStream += 2;
    return stream;
  }

  /**
   * Queues `frame` on `stream` at `now`, once the session is established. The session holds
   * `frame.data` until the frame leaves {@link pollOutput} or is dropped: do not change it before.
   *
   * @throws {@link EncodeError} for a frame with no valid encoding, `frame_too_large` for one above
   * the server's `max_frame` or a header above 16 KiB (spec 5.2, 5.4.1), `stream_id_out_of_range`
   * for a `stream` that is not a non-negative safe integer, and `invalid_value` when
   * the session is not established or `stream` is one whose opening frame {@link withdraw} took back
   * while no later stream has opened. Once one has, the server ignores a frame on `stream` as on
   * any closed stream (spec 6.1), and it is sent.
   */
  send(stream: number, frame: Frame, now: number): void {
    if (this.withdrawnAbove(stream)) {
      throw new EncodeError("invalid_value", `stream ${stream} was withdrawn`);
    }
    this.queue(stream, frame, now, undefined);
  }

  /**
   * Takes back the opening frame of client stream `stream` before it leaves, so the stream never
   * opens: the frames {@link send} queued on it behind that frame are dropped with it, and
   * {@link send} refuses it until a later stream opens, after which the server ignores a frame on
   * it as on any closed stream; its ID stays used (spec 6.1). Returns whether it took the frame
   * back: true while the frame is queued and after the session ended and dropped it, false once it
   * has left or was taken back already.
   */
  withdraw(stream: number): boolean {
    const opening = this.unopened.get(stream);
    if (opening === undefined) return false;
    this.unopened.delete(stream);
    opening.withdrawn = true;
    return true;
  }

  /**
   * Ends the session at `now` with CLOSE `code` and `msg` (spec 7.7), then closes the transport
   * with `4000 + code`. `msg` is cut to the 123 bytes a WebSocket close frame holds, in the CLOSE
   * frame as well, and left out when it has no UTF-8 form. CLOSE goes ahead of every frame still
   * queued to send, behind only a PING or PONG already queued, all three of the first priority class
   * (spec 6.6). The frames still queued are dropped, with the frames received in the same message
   * that the driver has not handed on yet; the `ended` output names in `unsent` each stream whose
   * opening frame was dropped, lowest first. A `code` that is not a {@link CloseCode} is sent as INTERNAL.
   */
  close(code: CloseCode = CloseCode.NORMAL, msg?: string, now: number = this.now): void {
    if (this.state.kind === "ended") return;
    const known = closeCodeFromWire(code);
    this.now = now;
    const reason = msg === undefined ? undefined : closeReason(msg);
    const frame: Close | undefined =
      this.state.kind === "connecting"
        ? undefined
        : { type: "CLOSE", code: BigInt(known), ...(reason ? { msg: reason } : {}) };
    this.end({ kind: "closed", code: known, msg: reason || undefined, by: "local" }, frame);
  }

  private receive(data: Uint8Array | ArrayBuffer | string): void {
    if (this.state.kind === "established") this.state.idleAt = this.now + this.state.idle;
    let frames;
    try {
      frames = decodeMessage(data, this.maxFrame);
    } catch (error) {
      return this.fail(error);
    }
    for (const { stream, frame: raw } of frames) {
      if (this.state.kind === "ended") return;
      let frame: Frame;
      try {
        frame = decodeFrame(raw);
      } catch (error) {
        return this.fail(error);
      }
      this.handle(stream, frame);
    }
  }

  private handle(stream: number, frame: Frame): void {
    const state = this.state;
    if (state.kind === "handshaking") {
      if (stream !== CONTROL_STREAM) return this.close(CloseCode.PROTOCOL_ERROR);
      switch (frame.type) {
        case "WELCOME":
          return this.welcomed(frame);
        case "REJECT": {
          const code = closeCodeFromWire(frame.code);
          return this.end({ kind: "rejected", code, msg: frame.msg, retry: frame.retry });
        }
        case "CLOSE":
          return this.peerClosed(frame);
        default:
          return this.close(CloseCode.PROTOCOL_ERROR);
      }
    }
    if (state.kind !== "established") return;
    if (frame.type === "EXTENSION") return;
    const onControl = stream === CONTROL_STREAM;
    if (onControl ? NOT_ON_CONTROL.has(frame.type) : CONTROL_ONLY.has(frame.type)) {
      return this.close(CloseCode.PROTOCOL_ERROR);
    }
    if (!serverFrameAllowed(state.granted, frame)) return this.close(CloseCode.PROTOCOL_ERROR);
    if (!onControl) {
      if (stream % 2 === 0 && stream > this.lastOpened) return this.close(CloseCode.PROTOCOL_ERROR);
      this.outputs.push({ kind: "frame", stream, frame });
      return;
    }
    switch (frame.type) {
      case "PING":
        return this.transmit(CONTROL_STREAM, { type: "PONG", data: frame.data });
      case "PONG":
        return;
      case "CLOSE":
        return this.peerClosed(frame);
      case "WELCOME":
      case "REJECT":
        return this.close(CloseCode.PROTOCOL_ERROR);
      default:
        this.outputs.push({ kind: "frame", stream, frame });
    }
  }

  private welcomed(welcome: Welcome): void {
    if (!answers(this.hello, welcome)) return this.close(CloseCode.PROTOCOL_ERROR);
    const hb = safeNumber(welcome.hb);
    const idle = safeNumber(welcome.idle);
    this.state = {
      kind: "established",
      welcome,
      granted: grantedCaps(welcome.caps),
      hb,
      idle,
      peerMaxFrame: safeNumber(welcome.limits.maxFrame),
      pingAt: this.now + hb,
      idleAt: this.now + idle,
    };
    const local = this.hello.contract;
    const remote = welcome.contract;
    if (local !== undefined && remote !== undefined && compareBytes(local, remote) !== 0) {
      this.urgent.push({ kind: "contract_mismatch", local, remote });
    }
    this.urgent.push({ kind: "established", welcome });
  }

  private peerClosed(close: Close): void {
    this.end({ kind: "closed", code: closeCodeFromWire(close.code), msg: close.msg, by: "peer" });
  }

  private transportClosed(wireCode: number | undefined): void {
    this.end({ kind: "transport_lost", code: wireCode });
  }

  private fail(error: unknown): void {
    if (!(error instanceof ProtocolError)) throw error;
    const outcome = error.outcome;
    this.close(outcome.action === "close" ? outcome.code : CloseCode.PROTOCOL_ERROR);
  }

  private sendDuePing(): void {
    if (this.state.kind === "established" && this.now >= this.state.pingAt) {
      this.transmit(CONTROL_STREAM, { type: "PING", data: new Uint8Array(0) });
    }
  }

  private queue(stream: number, frame: Frame, now: number, opens: number | undefined): void {
    if (this.state.kind !== "established") throw new EncodeError("invalid_value", "the session is not established");
    if (!Number.isSafeInteger(stream) || stream < 0) {
      throw new EncodeError("stream_id_out_of_range", `stream ID ${stream} is not a non-negative safe integer`);
    }
    const raw = toRawFrame(frame);
    refuseLargeHeader(raw);
    refuseLargeFrame(raw, this.state.peerMaxFrame);
    this.now = now;
    this.transmit(stream, frame, raw, opens);
  }

  private transmit(stream: number, frame: Frame, raw: RawFrame = toRawFrame(frame), opens?: number): void {
    const behind = opens === undefined ? this.unopened.get(stream) : undefined;
    const priority = opens !== undefined || behind !== undefined ? OPENING_PRIORITY : priorityOf(frame.type);
    if (opens !== undefined) this.unopened.set(opens, { withdrawn: false });
    if (priority === 1) this.urgent.push(this.encoded(stream, raw));
    else this.transmits[priority].push({ raw, stream, opens, behind });
    if (this.state.kind === "established") this.state.pingAt = this.now + this.state.hb;
  }

  /** `raw` on `stream` as the one WebSocket message it leaves in, under the peer's `max_frame`. */
  private encoded(stream: number, raw: RawFrame): Transmit {
    const peerMaxFrame = this.state.kind === "established" ? this.state.peerMaxFrame : MAX_FRAME_FLOOR;
    return { kind: "transmit", data: encodeMessages([{ stream, frame: raw }], peerMaxFrame)[0] as Uint8Array };
  }

  /**
   * Whether `stream` is a client stream whose opening frame {@link withdraw} took back while no later
   * stream has opened: {@link open} queued every ID below `nextStream`, one above `lastOpened` has not
   * left, and one no longer in `unopened` was taken back.
   */
  private withdrawnAbove(stream: number): boolean {
    return stream % 2 === 0 && stream > this.lastOpened && stream < this.nextStream && !this.unopened.has(stream);
  }

  private closeTransport(code: CloseCode, msg: string | undefined): void {
    this.outputs.push({ kind: "close_transport", code: WEBSOCKET_CLOSE_BASE + code, reason: closeReason(msg ?? "") });
  }

  /**
   * Ends the session with `ending`, the one way every ending goes: drops the frames still queued to
   * send in every class below the first. A local close also drops the frames received that the
   * driver has not handed on and keeps the PING and PONG already queued, ahead of `close`; every
   * other ending drops those PING and PONG instead, since nothing is sent after the server's CLOSE
   * or REJECT or on a lost transport (spec 4.1), and keeps the outputs of WELCOME. Then it queues
   * `close` when given, closes the transport unless it is lost, and queues the `ended` output,
   * naming in `unsent` each stream whose opening frame was dropped, lowest first.
   */
  private end(ending: Ending, close?: Close): void {
    const unsent: number[] = [];
    for (const priority of QUEUED_PRIORITIES) {
      const transmits = this.transmits[priority];
      for (let queued = transmits.shift(); queued !== undefined; queued = transmits.shift()) {
        if (queued.opens !== undefined && this.unopened.has(queued.opens)) unsent.push(queued.opens);
      }
    }
    if (ending.kind === "closed" && ending.by === "local") this.outputs.clear();
    else this.urgent.retain((output) => output.kind !== "transmit");
    if (close !== undefined) this.transmit(CONTROL_STREAM, close);
    if (ending.kind !== "transport_lost") this.closeTransport(ending.code, ending.msg);
    this.state = { kind: "ended" };
    this.outputs.push({ kind: "ended", ending, ...(unsent.length === 0 ? {} : { unsent }) });
  }
}

/**
 * Whether `welcome` is a WELCOME this client can use for `hello`: our version, a codec and only
 * capabilities HELLO offered (spec 7.2, 7.10), `limits.window` present (spec 4.3), a session ID
 * in spec 7.2's form, nonzero `hb` and `idle`, and `token` and `resume_window` when `resume` is
 * granted (spec 7.8).
 */
function answers(hello: Hello, welcome: Welcome): boolean {
  const resumeFields = welcome.token !== undefined && welcome.resumeWindow !== undefined;
  return (
    welcome.version === VERSION &&
    hello.codecs.includes(welcome.codec) &&
    grantsOnlyRequested(hello.caps, welcome.caps) &&
    welcome.limits.window !== undefined &&
    SESSION_ID.test(welcome.session) &&
    welcome.hb !== 0n &&
    welcome.idle !== 0n &&
    (resumeFields || !welcome.caps.includes("resume"))
  );
}

/**
 * The HELLO of `options`, copied, so that what WELCOME is checked against is what was sent even if
 * the caller changes its arrays or bytes after the session starts.
 */
function helloOf(options: SessionOptions): Hello {
  return {
    type: "HELLO",
    versions: [VERSION],
    codecs: [...(options.codecs ?? ["cbor"])],
    ...(options.caps === undefined ? {} : { caps: [...options.caps] }),
    ...(options.limits === undefined ? {} : { limits: { ...options.limits } }),
    ...(options.contract === undefined ? {} : { contract: options.contract.slice() }),
    ...(options.auth === undefined ? {} : { auth: { ...options.auth } }),
    client: { ...(options.client ?? CLIENT_INFO) },
  };
}

/**
 * Refuses a frame whose header is above the 16 KiB every receiver reads (spec 5.4.1).
 *
 * @throws {@link EncodeError} `frame_too_large`.
 */
function refuseLargeHeader(raw: RawFrame): void {
  if (raw.header.length > PEER_HEADER_SIZE) {
    throw new EncodeError("frame_too_large", `header of ${raw.header.length} bytes is above 16 KiB`);
  }
}

/** `value` as a number, clamped to 2^53 - 1: a bound that large is never the one that decides. */
function safeNumber(value: bigint): number {
  return value > BigInt(Number.MAX_SAFE_INTEGER) ? Number.MAX_SAFE_INTEGER : Number(value);
}

/**
 * `msg` cut to the 123 bytes a WebSocket close frame holds, on a UTF-8 character boundary
 * (spec 7.7). A message with a lone surrogate, which has no UTF-8 form, gives no reason.
 */
export function closeReason(msg: string): string {
  return cutUtf8(msg, CLOSE_REASON_BYTES) ?? "";
}
