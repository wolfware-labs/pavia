import { decodedBudget, decodedFloor } from "./budget.js";
import { compareBytes } from "./bytes.js";
import { grantedCaps, grantsOnlyRequested, serverFrameAllowed } from "./caps.js";
import { checkLimit, PEER_HEADER_SIZE } from "./cbor.js";
import type { Codec } from "./data.js";
import { CloseCode, closeCodeFromWire, EncodeError, ProtocolError } from "./errors.js";
import { Fifo } from "./fifo.js";
import {
  type Auth,
  type Call,
  type ClientInfo,
  type Close,
  type Datagram,
  decodeFrame,
  type Frame,
  type Hello,
  type LaneOpen,
  type Limits,
  MAX_WINDOW,
  toRawFrame,
  type Welcome,
} from "./frames.js";
import { cutUtf8, utf8Length } from "./utf8.js";
import { MAX_VARINT, varintLength } from "./varint.js";
import {
  checkStreamId,
  CONTROL_STREAM,
  DEFAULT_MAX_FRAME,
  decodeMessage,
  encodeMessages,
  MAX_FRAME_FLOOR,
  type RawFrame,
  refuseLargeFrame,
} from "./wire.js";

export { DEFAULT_MAX_FRAME };

/** The `window` the server assumes when HELLO sets none (spec 16). */
export const DEFAULT_WINDOW = 262_144;

/** HELLO `limits.max_calls` when the options set none: server calls this client runs at once (spec 6.5, 16). */
export const DEFAULT_MAX_CALLS = 100n;

/** How long the transport and HELLO may take to reach WELCOME, REJECT or CLOSE, in ms (spec 7.1, 16). */
export const DEFAULT_HANDSHAKE_TIMEOUT = 10_000;

/** The `client` map sent in HELLO when the options set none. */
export const CLIENT_INFO: ClientInfo = { name: "pavia-ts", version: "0.0.0" };

/** What the session offers in HELLO and how it bounds what it receives. */
export interface SessionOptions {
  /** Codecs in preference order (HELLO key 16). Default `["cbor"]`. */
  readonly codecs?: readonly Codec[] | undefined;
  /** Capabilities requested (key 18). */
  readonly caps?: readonly string[] | undefined;
  /**
   * Limits on frames sent to this client (key 21). `max_frame` also bounds what this side reads,
   * default {@link DEFAULT_MAX_FRAME}; `max_frame` and `window` may not be below 64 KiB (spec 4.1).
   * Each call stream toward this client gets `max(window, max_frame - 1)` bytes of ITEM data
   * before a CREDIT, `window` default {@link DEFAULT_WINDOW} (spec 6.4).
   */
  readonly limits?: Limits | undefined;
  /**
   * How many bytes a data section the client receives may decode to, as {@link DataLimits.maxDecoded}
   * counts them (spec 12.3, 14): a RESULT, an ERROR detail, an ITEM, and the arguments of a server
   * CALL or a NOTIFY. One past it is undecodable, answered as any undecodable data is. A local
   * setting: no HELLO field carries it. Default 8 × `limits.maxFrame`, 8 MiB at the default, and
   * it follows a raised `max_frame`; a value set may not be below `maxFrame - 1 + 32`, so that one
   * text string a frame can carry always decodes (spec 16).
   */
  readonly maxDecoded?: number | undefined;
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

/**
 * The kind of stream a received frame arrived on: stream 0, a call or a lane the client opened, or a
 * call or a lane the server opened, its opening frame included (spec 6.1, 9.2). No frame is handed
 * on as `client_lane`: the server sends nothing on a lane the client opened (spec 9.2).
 */
export type StreamKind = "control" | "client_call" | "client_lane" | "server_call" | "server_lane";

/** What the driver must do, in the order {@link ClientSession.pollOutput} returns it. */
export type SessionOutput =
  | {
      readonly kind: "transmit";
      readonly data: Uint8Array;
      /** The client stream `data` opens, which took its ID as this output was handed out. */
      readonly opens?: StreamHandle | undefined;
      /** The stream whose ITEM `data` carries, so a producer waiting on that ITEM knows it left. */
      readonly carries?: number | undefined;
    }
  | { readonly kind: "close_transport"; readonly code: number; readonly reason: string }
  | { readonly kind: "established"; readonly welcome: Welcome }
  | { readonly kind: "contract_mismatch"; readonly local: Uint8Array; readonly remote: Uint8Array }
  | { readonly kind: "frame"; readonly stream: number; readonly frame: Frame; readonly on: StreamKind }
  | { readonly kind: "ended"; readonly ending: Ending };

/**
 * A client stream {@link ClientSession.open} started. It takes its ID when its opening frame leaves
 * {@link ClientSession.pollOutput}; until then, and for good when {@link ClientSession.withdraw} took
 * that frame back or the session ended first, `id` is `undefined` and nothing was sent on it.
 */
export interface StreamHandle {
  /** The stream ID, even, from 2 (spec 6.1), once the opening frame has left. */
  readonly id: number | undefined;
}

type Transmit = Extract<SessionOutput, { kind: "transmit" }>;

/** A frame {@link ClientSession.send} queued on a client stream whose opening frame has not left. */
interface Held {
  /** The frame. */
  readonly raw: RawFrame;
  /** Its type, which gives its class of spec 6.6. */
  readonly type: Frame["type"];
}

/** A client stream's opening frame queued, with the frames held on it; withdrawn; or left, with its ID. */
type Phase =
  | { readonly kind: "queued"; readonly held: Held[] }
  | { readonly kind: "withdrawn" }
  | { readonly kind: "opened"; readonly id: number };

/** The {@link StreamHandle} of a client stream, with the session that opened it. */
class OwnStream implements StreamHandle {
  phase: Phase = { kind: "queued", held: [] };

  constructor(
    readonly session: ClientSession,
    readonly sends: Sends,
    readonly call: Halves | undefined,
  ) {}

  get id(): number | undefined {
    return this.phase.kind === "opened" ? this.phase.id : undefined;
  }
}

/** The side of a call: the one that sent CALL, or the one that runs the method. */
type Role = "caller" | "callee";

/**
 * The state of a call stream, as pavia-proto's `CallState` keeps it: the client's role in it, the
 * request half open, ended or cancelled, and whether the response half is open (spec 6.3, 8.5).
 * `receiveWindow` is the ITEM data the server may still send toward the client before a CREDIT,
 * on a call where ITEMs come to the client, and `undefined` on any other (spec 6.4);
 * `sendWindow` is the ITEM data the client may still send, on a call where the client sends ITEMs,
 * and `undefined` on any other.
 */
interface Halves {
  readonly shape: bigint;
  readonly local: Role;
  request: "open" | "ended" | "cancelled";
  response: boolean;
  receiveWindow: number | undefined;
  sendWindow: number | undefined;
}

/**
 * What pavia-proto's `CallState::on_frame` does with a frame of type `type` from `sender`:
 * `complete` for any frame once the call is complete; `ignored` for a second CANCEL, and, once the
 * client cancelled as the caller, for the callee's CREDIT and for any callee frame that is not its
 * shape's terminal frame, and for the callee's ITEM in its shape once the request half was cancelled
 * whichever side the client is; `refused` for ITEM or END on a request half no longer open, and for a
 * response frame after the response half closed or outside the shape; `accepted` otherwise, closing
 * what it closes. ERROR always ends the response half, RESULT only where it is a single value
 * (shapes other than 1 and 3) and END only where it streams; RESULT or ERROR also ends an open
 * request half (spec 6.3, 8.4, 8.5). The frame's type has already passed the stream table.
 */
function onFrame(call: Halves, type: Frame["type"], sender: Role): Step {
  if (complete(call)) return "complete";
  const cancelledAsCaller = call.local === "caller" && call.request === "cancelled";
  if (type === "CREDIT") return sender === "callee" && cancelledAsCaller ? "ignored" : "accepted";
  if (type === "CANCEL") {
    if (call.request === "cancelled") return "ignored";
    call.request = "cancelled";
    return "accepted";
  }
  if (sender === "caller") {
    if (call.request !== "open") return "refused";
    if (type === "END") call.request = "ended";
    return "accepted";
  }
  const streaming = streams(call.shape, "response");
  const terminal = type === "ERROR" || (type === "END" ? streaming : type === "RESULT" && !streaming);
  if (cancelledAsCaller && !terminal) return "ignored";
  if (!call.response || !(type === "ITEM" ? streaming : terminal)) return "refused";
  if (!terminal && call.request === "cancelled") return "ignored";
  if (terminal) {
    call.response = false;
    if (type !== "END" && call.request === "open") call.request = "ended";
  }
  return "accepted";
}

/**
 * What the session does with a frame of type `type` the client sends on `call`, by {@link onFrame}:
 * a CANCEL on a call already complete is ignored, as pavia-proto's `cancel` sends nothing then, and
 * so is a CREDIT, since the terminal frame that completed the call may share a message with the
 * ITEM the CREDIT grants back and reach the session before the reader takes that ITEM; any other
 * frame on it is refused. CREDIT also needs ITEMs coming back.
 */
function sentOn(call: Halves, type: Frame["type"]): "accepted" | "ignored" | "refused" {
  if (type === "CREDIT" && !creditInShape(call.shape, call.local)) return "refused";
  const step = onFrame(call, type, call.local);
  if (step === "complete") return type === "CANCEL" || type === "CREDIT" ? "ignored" : "refused";
  return step;
}

/**
 * Whether the client still sends ITEMs on `call`: it has a send window, and its half is open, as
 * pavia-proto's `CallState::items_from` has it: the request half as the caller, the response half as
 * the callee unless the request half was cancelled (spec 6.3, 6.4).
 */
function sendsItems(call: Halves): call is Halves & { sendWindow: number } {
  if (call.sendWindow === undefined) return false;
  return call.local === "caller" ? call.request === "open" : call.response && call.request !== "cancelled";
}

/**
 * Takes an ITEM's `bytes` of data off `call`'s send window, or throws `no_credit` when they are
 * more than what is left, leaving the window as it was (spec 6.4).
 */
function spend(call: Halves, bytes: number): void {
  if (call.sendWindow === undefined) return;
  if (bytes > call.sendWindow) {
    const reason = `the ITEM's ${bytes} bytes are above the ${call.sendWindow} the call may send (spec 6.4)`;
    throw new EncodeError("no_credit", reason);
  }
  call.sendWindow -= bytes;
}

/**
 * Adds the `credit` of a CREDIT from the server to `call`'s send window, or returns false when that
 * would raise it above {@link MAX_WINDOW}, which closes the session with PROTOCOL_ERROR. A call on
 * which the client sends no more ITEMs ignores the CREDIT, whatever its size (spec 6.4).
 */
function credited(call: Halves, credit: bigint): boolean {
  if (!sendsItems(call)) return true;
  const window = BigInt(call.sendWindow) + credit;
  if (window > MAX_WINDOW) return false;
  call.sendWindow = Number(window);
  return true;
}

/**
 * Takes an ITEM's `bytes` of data off `call`'s receive window, or returns false when they are more
 * than what is left, which closes the session with PROTOCOL_ERROR (spec 6.4).
 */
function received(call: Halves, bytes: number): boolean {
  if (call.receiveWindow === undefined) return true;
  if (bytes > call.receiveWindow) return false;
  call.receiveWindow -= bytes;
  return true;
}

/**
 * Adds the `credit` a CREDIT the client sends grants back to `call`'s receive window, or throws
 * `invalid_value` when that would raise it above {@link MAX_WINDOW}, which the server closes for
 * (spec 6.4). ITEMs still in flight keep the server's window below this count, so the check may
 * refuse a CREDIT the server would take, never the reverse.
 */
function granted(call: Halves, credit: bigint): void {
  if (call.receiveWindow === undefined) return;
  const window = BigInt(call.receiveWindow) + credit;
  if (window > MAX_WINDOW) {
    throw new EncodeError("invalid_value", "the CREDIT raises the stream's window past 2^31 - 1 (spec 6.4)");
  }
  call.receiveWindow = Number(window);
}

/** What {@link onFrame} makes of a frame on a call. */
type Step = "accepted" | "ignored" | "refused" | "complete";

/** Whether both halves of `call` are closed (spec 6.3). */
function complete(call: Halves): boolean {
  return !call.response && call.request !== "open";
}

/**
 * A frame queued to send in a class below the first: on a stream known by its number, or the
 * opening frame of a client stream, which takes its ID when it leaves.
 */
type Queued =
  | {
      readonly raw: RawFrame;
      readonly stream: number;
      readonly type: Frame["type"];
      readonly lagging?: Lagging;
    }
  | { readonly raw: RawFrame; readonly opens: OwnStream };

/**
 * The order-bound frames of one stream waiting in the class queues: ITEM, END and a callee's RESULT or
 * ERROR leave in the order they were queued, whatever class their type has (spec 8.9). `priority` is
 * the lowest class any of them waits in, where the next one joins; `count` how many wait; `dropped`
 * says they are not to leave, as a CANCEL the client sent or the callee's answer to its call ended
 * the stream's request half. Each queued frame keeps the record it joined, and a drop takes the
 * record off the stream, so a frame queued after it starts a record of its own and leaves.
 */
interface Lagging {
  priority: QueuedPriority;
  count: number;
  dropped: boolean;
}

/** Whether a frame of type `type` on `stream` leaves in the order it was queued (spec 8.9). */
function orderedOn(stream: number, type: Frame["type"]): boolean {
  return stream !== CONTROL_STREAM && (type === "ITEM" || type === "END" || type === "RESULT" || type === "ERROR");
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
 * The queued classes spec 4.3 says are always written: {@link ClientSession.pollOutput} still
 * returns them under `backpressure`.
 */
const ALWAYS_WRITTEN_PRIORITIES: readonly QueuedPriority[] = [2];

/** The queued classes `backpressure` holds back. */
const BULK_PRIORITIES: readonly QueuedPriority[] = [3, 4, 5];

/** What {@link ClientSession.pollOutput} is asked for. */
export interface PollOptions {
  /**
   * Return only what spec 4.3 says is always written: the first and second classes, and the outputs
   * that are no frame to send, received frames included. The third to fifth classes stay queued, in
   * their order; {@link ClientSession.queuedBulk} says whether any wait. A driver asks for this
   * while the transport's own buffer is full.
   */
  readonly backpressure?: boolean | undefined;
}

/** The priority class of a frame of type `type` (spec 6.6). */
function priorityOf(type: "CALL" | "LANE_OPEN"): QueuedPriority;
function priorityOf(type: Frame["type"]): Priority;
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
      readonly peerStartingCredit: number;
      pingAt: number;
      idleAt: number;
    }
  | { readonly kind: "ended" };

/** Where a frame travels, with the end that sends it where spec 5.6 tells the ends apart. */
type Origin =
  | { readonly stream: "control"; readonly from: "client" | "server" }
  | { readonly stream: "call"; readonly from: "caller" | "callee" }
  | { readonly stream: "lane"; readonly from: "opener" | "peer" };

const CLIENT_ON_CONTROL: Origin = { stream: "control", from: "client" };
const SERVER_ON_CONTROL: Origin = { stream: "control", from: "server" };
const CALLER: Origin = { stream: "call", from: "caller" };
const CALLEE: Origin = { stream: "call", from: "callee" };
const LANE_OPENER: Origin = { stream: "lane", from: "opener" };
const LANE_PEER: Origin = { stream: "lane", from: "peer" };

/**
 * Whether the Stream and Direction columns of spec 5.6 let a frame of type `type` travel from
 * `origin`, with the WebSocket rows for CREDIT and DATAGRAM. A lane carries its opener's frames
 * only, and its peer sends nothing on it (spec 9.2). An extension frame, which the table leaves
 * out, goes anywhere its sender may send. Whether it may travel now, such as ITEM after END, is the call's
 * question; capabilities and the handshake are the session's.
 */
function allowed(type: Frame["type"], origin: Origin): boolean {
  switch (type) {
    case "HELLO":
    case "AUTH_REFRESH":
    case "SUBSCRIBE":
    case "UNSUBSCRIBE":
      return origin.stream === "control" && origin.from === "client";
    case "WELCOME":
    case "REJECT":
    case "GOAWAY":
    case "AUTH_RESULT":
    case "AUTH_EXPIRING":
    case "REQUEST_ERROR":
    case "SUBSCRIBED":
    case "UNSUBSCRIBED":
    case "PUBLICATION":
    case "PRESENCE":
      return origin.stream === "control" && origin.from === "server";
    case "PING":
    case "PONG":
    case "CLOSE":
    case "ACK":
    case "DATAGRAM":
    case "DGRAM_BIND":
      return origin.stream === "control";
    case "CALL":
    case "ITEM":
    case "END":
    case "CREDIT":
      return origin.stream === "call";
    case "RESULT":
    case "ERROR":
      return origin.stream === "call" && origin.from === "callee";
    case "CANCEL":
      return origin.stream === "call" && origin.from === "caller";
    case "NOTIFY":
      return origin.stream === "control" || origin.stream === "lane" && origin.from === "opener";
    case "LANE_OPEN":
      return origin.stream === "lane";
    case "EXTENSION":
      return origin.stream !== "lane" || origin.from === "opener";
  }
}

/**
 * The state of a call of `shape` in which the client is `local`, as its CALL opens it: a request half
 * only for shapes 2 and 3 (spec 6.3), `receiveCredit` bytes of receive window where ITEMs come to the
 * client (the response half as the caller, the request half as the callee) and `sendCredit` bytes of
 * send window where the client sends them (the other half; spec 6.4).
 */
function opened(shape: bigint, local: Role, receiveCredit: number, sendCredit: number): Halves {
  const request = streams(shape, "request") ? "open" : "ended";
  const toClient = streams(shape, local === "caller" ? "response" : "request");
  const fromClient = streams(shape, local === "caller" ? "request" : "response");
  return {
    shape,
    local,
    request,
    response: true,
    receiveWindow: toClient ? receiveCredit : undefined,
    sendWindow: fromClient ? sendCredit : undefined,
  };
}

/** Whether `half` of a call of `shape` carries ITEMs: the request half in shapes 2 and 3, the response in 1 and 3. */
function streams(shape: bigint, half: "request" | "response"): boolean {
  return shape === 3n || shape === (half === "request" ? 2n : 1n);
}

/**
 * Whether `type` is HELLO, CLOSE, PING or PONG, which run the session itself: on any stream but 0
 * they are a PROTOCOL_ERROR before the capability and stream ID checks, even on a stream no longer
 * open, as pavia-proto refuses them (`FrameTypeNotAllowed`, spec 5.6, 6.2, 7.4, 7.7).
 */
function runsTheSession(type: Frame["type"]): boolean {
  return type === "HELLO" || type === "CLOSE" || type === "PING" || type === "PONG";
}

/** Whether `frame` opens a call or lane stream, so that only {@link ClientSession.open} sends it (spec 6.1). */
function isOpening(frame: Frame): frame is Call | LaneOpen {
  return frame.type === "CALL" || frame.type === "LANE_OPEN";
}

/** Where the server sends from on each kind of stream: the callee on a client call, the peer on a client lane. */
const FROM_SERVER: Readonly<Record<StreamKind, Origin>> = {
  control: SERVER_ON_CONTROL,
  client_call: CALLEE,
  client_lane: LANE_PEER,
  server_call: CALLER,
  server_lane: LANE_OPENER,
};

/**
 * Whether the server may send `frame` on an open stream of kind `kind`: what spec 5.6 lets it send
 * there, except an opening frame, which only a new stream takes (spec 6.1, 9.2).
 */
function receivable(frame: Frame, kind: StreamKind): boolean {
  return !isOpening(frame) && allowed(frame.type, FROM_SERVER[kind]);
}

/** Whether the client sends a frame of a type on one stream through {@link ClientSession.send}. */
type Sends = (type: Frame["type"]) => boolean;

/**
 * Frame types only a session method sends, so {@link ClientSession.send} refuses them: HELLO, which
 * the handshake sends (spec 6.2, 7.1); PONG, the answer to a PING from the receive path (spec 7.4);
 * CLOSE, which {@link ClientSession.close} sends as it ends the session (spec 7.7); and CALL and
 * LANE_OPEN, which open their stream through {@link ClientSession.open} (spec 6.1, 9.2).
 */
const SESSION_ONLY: ReadonlySet<Frame["type"]> = new Set<Frame["type"]>([
  "HELLO",
  "PONG",
  "CLOSE",
  "CALL",
  "LANE_OPEN",
]);

/** Whether {@link ClientSession.send} takes a frame of type `type` from the client at `origin`. */
function sendable(type: Frame["type"], origin: Origin): boolean {
  return !SESSION_ONLY.has(type) && allowed(type, origin);
}

/**
 * Whether the client, as `from`, may send CREDIT on a call of `shape`: only where ITEMs come back to
 * it (spec 6.4). pavia-proto's `CallState` takes CREDIT in any shape; the client sends none that
 * grants nothing.
 */
function creditInShape(shape: bigint, from: Role): boolean {
  return streams(shape, from === "caller" ? "response" : "request");
}

const ON_CONTROL: Sends = (type) => sendable(type, CLIENT_ON_CONTROL);
const ON_LANE: Sends = (type) => sendable(type, LANE_OPENER);
const ON_SERVER_LANE: Sends = (type) => sendable(type, LANE_PEER);

/** The highest lane number (spec 9.2). */
const MAX_LANE = 16n;

/**
 * Throws `invalid_value` for a datagram `field` (its key or seq) above 2^62 - 1: a WebTransport
 * datagram carries both as varints (spec 5.1, 11.3), and both bindings take the same datagrams
 * (spec 11.4), though the WebSocket header could carry more.
 */
function refuseWideVarint(value: bigint, field: "key" | "seq"): void {
  if (value > MAX_VARINT) {
    throw new EncodeError("invalid_value", `datagram ${field} ${value} is above 2^62 - 1 (spec 5.1, 11.3)`);
  }
}

/** The most datagram keys a sender binds in a session, a fixed protocol value (spec 11.2, 16). */
const MAX_DGRAM_KEYS = 256;

/**
 * Whether a sender may open lane `lane`: from 1 to 16 and in none of `held`, the lanes that sender
 * already holds. Lanes count per direction, so each side's lanes are checked apart (spec 9.2).
 */
function laneFree(lane: bigint, ...held: Iterable<bigint>[]): boolean {
  if (lane < 1n || lane > MAX_LANE) return false;
  for (const lanes of held) for (const open of lanes) if (open === lane) return false;
  return true;
}

const AS_CALLER: Sends = (type) => sendable(type, CALLER);
const AS_CALLEE: Sends = (type) => sendable(type, CALLEE);

const VERSION = 1n;

/** A session ID as spec 7.2 writes it: URL-safe text of 1 to 64 characters. */
const SESSION_ID = /^[A-Za-z0-9_-]{1,64}$/;
/** The longest WELCOME `user` spec 7.2 and 13.3 allow, in UTF-8 bytes. */
const MAX_USER_ID_BYTES = 255;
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
 *                            a user ID outside 7.2's byte bounds,
 *                            or `resume` granted without
 *                            `token` and `resume_window`
 *  handshaking               any frame but WELCOME,      ▶ CLOSE PROTOCOL_ERROR
 *                            REJECT or CLOSE on stream 0
 *  established               PING                        ▶ PONG with the same bytes
 *  established               hb with nothing sent        ▶ PING
 *  established               idle with nothing received  ▶ CLOSE IDLE_TIMEOUT
 *  established               ITEM past its stream's      ▶ CLOSE PROTOCOL_ERROR
 *                            receive window
 *  established               CREDIT raising a stream's   ▶ CLOSE PROTOCOL_ERROR
 *                            send window past 2^31 - 1
 *  any                       text message, bad WsFrame   ▶ CLOSE with the error's code
 *  any                       CLOSE received              ▶ ended, closed by the peer
 * ```
 *
 * Before WELCOME, frames sent stay under the 64 KiB `max_frame` floor every server honors; after
 * it, under the server's `max_frame`, read as at most 2^53 - 1 (spec 4.1). Every received message
 * is read with this side's `max_frame`. Each received frame is checked against one table of what
 * the server may send on each {@link StreamKind}: a frame the table refuses there, one that needs a
 * capability WELCOME did not grant, one on a stream above the highest its initiator opened, an
 * opening frame on a stream already open, and a server LANE_OPEN for a lane outside 1 to 16 or one
 * already open close with PROTOCOL_ERROR (spec 5.6, 6.1, 7.10, 9.2). The rest go out as `frame`
 * outputs with their stream kind, for the call layer to check further. Extension frames (0x80 and up) are ignored:
 * this runtime understands none of them (spec 5.6). Every ending yields one `ended` output, last,
 * and drops the frames {@link send} and {@link open} queued that have not left yet. A local close
 * also drops the outputs of the received message not yet polled, as pavia-proto's `close` keeps
 * only the urgent ones, so a fatal frame drops the earlier frames of its message unhandled; every ending
 * but a local close (REJECT, the server's CLOSE, a lost transport) also drops the PING and PONG
 * still queued, since nothing is sent after it (spec 4.1). A client stream starts with {@link open},
 * which returns its {@link StreamHandle}; it takes its ID when its opening frame leaves (spec 6.1).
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
  private readonly outputs = new Fifo<SessionOutput>();
  /** The order-bound frames waiting on each stream; a record goes when its last frame leaves or is dropped. */
  private readonly lagging = new Map<number, Lagging>();
  private now: number;
  private lastOpened = 0;
  /**
   * How many client streams have their opening frame queued, neither left nor withdrawn. Read only
   * while established: an ending drops those frames, and nothing opens after it.
   */
  private waiting = 0;
  /** The highest server stream ID opened so far, or 0 before the first (spec 6.1). */
  private lastServerOpened = 0;
  /**
   * The lane of each stream the server opened with LANE_OPEN, on which the client sends nothing. At
   * most {@link MAX_LANE} entries: a lane outside 1 to 16 or one already open closes with
   * PROTOCOL_ERROR, and a lane stays open as long as the transport, so no entry is dropped (spec 9.2).
   */
  private readonly serverLanes = new Map<number, bigint>();
  /**
   * The call streams open now, client and server, with their open halves: each opens with its
   * CALL, whose shape says whether a request half follows, and stays open until the frames sent
   * and received on it complete it (spec 6.1, 6.3).
   */
  private readonly calls = new Map<number, Halves>();
  /**
   * The lane of each client stream opened with LANE_OPEN, on which the server sends nothing. With
   * {@link queuedLanes}, at most {@link MAX_LANE} entries: lanes count per direction, and
   * {@link open} refuses a lane outside 1 to 16 or one the client holds (spec 9.2).
   */
  private readonly clientLanes = new Map<number, bigint>();
  /** The lane of each LANE_OPEN {@link open} queued that has not left and was not withdrawn. */
  private readonly queuedLanes = new Map<OwnStream, bigint>();
  /**
   * The datagram keys the client bound with DGRAM_BIND, from the moment {@link send} queued it: keys
   * are never rebound in a session, nothing unbinds them, and at most {@link MAX_DGRAM_KEYS} are
   * bound. The client's keys are its own sending key space, apart from the server's (spec 11.2).
   */
  private readonly boundKeys = new Set<bigint>();
  private readonly hello: Hello;
  private readonly helloFrame: RawFrame;
  private readonly maxFrame: number;
  /**
   * The receive window each call stream where ITEMs come to the client starts with: the larger of
   * the client's `window` and its `max_frame` less one, so the largest ITEM that fits a frame fits
   * the starting credit too (spec 6.4, draft 0.14).
   */
  readonly startingCredit: number;

  /**
   * Starts a session at `now`, before its transport is open; the handshake deadline runs from here.
   *
   * @throws {@link EncodeError} when the options make a HELLO no server accepts: `limits_below_floor`
   * for `max_frame` or `window` below 64 KiB, `invalid_field` for a fingerprint that is not 32 bytes,
   * `frame_too_large` for a HELLO whose header is above 16 KiB (a long `auth` token). HELLO has no
   * data section, so such a HELLO also stays under the 64 KiB a server reads before WELCOME.
   * `limits_below_floor` also for a `maxDecoded` below what one text string of `max_frame` less one
   * byte costs.
   * @throws RangeError when `handshakeTimeout` is not a positive finite number of milliseconds, or
   * `maxDecoded` is not a non-negative integer.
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
    this.startingCredit = Math.max(safeNumber(options.limits?.window ?? BigInt(DEFAULT_WINDOW)), this.maxFrame - 1);
    this.maxDecoded = decodedLimit(options.maxDecoded, this.maxFrame);
    this.state = { kind: "connecting", deadline: now + handshakeTimeout };
  }

  /** What a data section the session receives may decode to, in bytes (spec 12.3). */
  readonly maxDecoded: number;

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
   * {@link send} and {@link open} queued, class by class (CANCEL, RESULT and ERROR; then NOTIFY,
   * LANE_OPEN and the other control and lane frames; then CALL and ITEM; spec 6.6), in order within
   * a class, but for the opening frames {@link withdraw} took back; then the frames received and the
   * other outputs, `ended` last. Each is a queue of its own, so an urgent output never moves the ones
   * already waiting. A frame sent while the driver hands on a received frame leaves before the next
   * received frame is handed on. An opening frame takes its stream's ID as it is handed out, the
   * next even one, so IDs on the wire increase whatever the class mix (spec 6.1), and its output
   * names the stream in `opens`; the frames held on that stream then join their classes, behind it.
   * Within a stream, ITEM, END and a callee's RESULT or ERROR leave in the order they were queued:
   * one queued while others of its stream wait joins their class, though its own is higher (spec 8.9).
   * CREDIT and CANCEL keep their class and may pass them. A CANCEL the client sends, and the callee's
   * RESULT or ERROR that ends a call the client made, drop the stream's ITEM and END still waiting.
   * The fourth class is one queue: ITEMs of different streams leave in the order they were queued,
   * which is a round robin across streams while each holds one ITEM (spec 6.6), as the connection
   * keeps it. A caller that queues several ITEMs on one stream before the others gets them out first,
   * in order.
   */
  pollOutput(options: PollOptions = {}): SessionOutput | undefined {
    const urgent = this.urgent.shift();
    if (urgent !== undefined) return urgent;
    for (const priority of options.backpressure ? ALWAYS_WRITTEN_PRIORITIES : QUEUED_PRIORITIES) {
      const transmits = this.transmits[priority];
      for (let queued = transmits.shift(); queued !== undefined; queued = transmits.shift()) {
        if (!("opens" in queued)) {
          const { stream, type, raw } = queued;
          if (!this.leaves(stream, queued.lagging)) continue;
          const transmit = this.encoded(stream, raw);
          return type === "ITEM" ? { ...transmit, carries: stream } : transmit;
        }
        const opens = queued.opens;
        if (opens.phase.kind !== "queued") continue;
        return { ...this.encoded(this.openStream(opens, opens.phase.held), queued.raw), opens };
      }
    }
    return this.outputs.shift();
  }

  /**
   * Whether frames of the third to fifth classes wait to be sent, which `pollOutput({ backpressure: true })`
   * leaves queued. A frame that will never leave, as an ITEM a CANCEL dropped or an opening frame
   * {@link withdraw} took back, does not count.
   */
  get queuedBulk(): boolean {
    return BULK_PRIORITIES.some((priority) => this.transmits[priority].some((queued) => this.live(queued)));
  }

  /** Whether `queued` will leave {@link pollOutput}, and not be skipped. */
  private live(queued: Queued): boolean {
    if ("opens" in queued) return queued.opens.phase.kind === "queued";
    return queued.lagging?.dropped !== true;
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
   * opening frame leaves {@link pollOutput}, so one {@link withdraw} took back never opens and takes
   * no ID (spec 6.1).
   */
  get lastStream(): number {
    return this.lastOpened;
  }

  /**
   * How many call streams are open now, client and server: a client call counts once its CALL has
   * left {@link pollOutput}, a server call from its CALL's arrival, and each stops counting when
   * the frames sent and received on it complete it (spec 6.1, 6.3). An ended session keeps the
   * count it ended with.
   */
  get openCalls(): number {
    return this.calls.size;
  }

  /**
   * Starts a client stream with `frame`, CALL or LANE_OPEN (spec 6.1), at `now`, and returns its
   * handle. The frame waits in its class of spec 6.6 like any other, and the stream takes the next
   * even ID, from 2, never reused on this transport, only when the frame leaves {@link pollOutput}.
   * The session holds `frame.data` until the frame leaves or is dropped: do not change it before.
   *
   * @throws {@link EncodeError} as {@link send} does, `invalid_value` for a frame other than CALL or
   * LANE_OPEN and for a LANE_OPEN of a lane outside 1 to 16 or one the client holds, its LANE_OPEN
   * queued or left and not withdrawn (spec 9.2), and `stream_id_out_of_range` once the streams
   * already queued would leave this one no even ID up to 2^53 - 1.
   */
  open(frame: Frame, now: number): StreamHandle {
    const raw = this.checked(frame, now);
    if (!isOpening(frame)) {
      throw new EncodeError("invalid_value", `${frame.type} does not open a stream`);
    }
    if (frame.type === "LANE_OPEN" && !laneFree(frame.lane, this.clientLanes.values(), this.queuedLanes.values())) {
      throw new EncodeError("invalid_value", `lane ${frame.lane} is outside 1 to 16 or already open (spec 9.2)`);
    }
    if (!idSpaceLeft(this.lastOpened, this.waiting)) {
      throw new EncodeError("stream_id_out_of_range", "client stream IDs are used up");
    }
    const stream =
      frame.type === "CALL"
        ? new OwnStream(this, AS_CALLER, opened(frame.shape, "caller", this.startingCredit, this.peerCredit()))
        : new OwnStream(this, ON_LANE, undefined);
    if (frame.type === "LANE_OPEN") this.queuedLanes.set(stream, frame.lane);
    this.waiting++;
    this.transmits[priorityOf(frame.type)].push({ raw, opens: stream });
    this.delayPing();
    return stream;
  }

  /**
   * Queues `frame` at `now`, once the session is established, on `stream`: a client stream's handle
   * from {@link open}, or 0 for the control stream, or an odd server stream. A frame on a client
   * stream whose opening frame has not left is held until it leaves, then queued in its own class,
   * or dropped with it. The session holds `frame.data` until the frame leaves {@link pollOutput} or
   * is dropped: do not change it before.
   *
   * @throws {@link EncodeError} for a frame with no valid encoding, `frame_too_large` for one above
   * the server's `max_frame` or a header above 16 KiB (spec 5.2, 5.4.1), `stream_id_out_of_range`
   * for a number that is not a non-negative safe integer, `no_credit` for an ITEM whose data is
   * above what is left of the call's send window, nothing queued and the window unchanged, checked
   * after `frame_too_large` (spec 6.4), and `invalid_value` when the session is
   * not established, for an even number other than 0, since a client stream is sent on through its
   * handle, for a handle this session did not hand out or whose opening frame {@link withdraw}
   * took back (spec 6.1), and for a frame the client does not send on that stream. Anywhere: HELLO,
   * which the handshake sends (spec 6.2), PONG, which the session sends as a PING arrives (spec 7.4),
   * CLOSE, which {@link close} sends (spec 7.7), and CALL and LANE_OPEN, which {@link open} sends
   * (spec 6.1); then a server-to-client type, a stream frame on 0 or a stream-0 frame elsewhere,
   * CANCEL on a server stream, RESULT or ERROR on its own, ITEM, END, CREDIT or RESULT where the
   * call's shape takes none, either way, a CREDIT raising its stream's window above
   * {@link MAX_WINDOW}, anything but NOTIFY on its lane, anything on a lane the server opened, and
   * anything on a server stream that is no open call or lane (spec 5.6, 6.1, 6.3, 6.4, 8.4, 9.2); a
   * DGRAM_BIND for a key the client already bound, or past its 256th key (spec 11.2), a DGRAM_BIND
   * or DATAGRAM whose key or seq is above 2^62 - 1, which no WebTransport varint holds (spec 5.1,
   * 11.3), and a DATAGRAM above the server's `max_dgram` as a WebTransport payload (spec 11.4).
   */
  send(stream: number | StreamHandle, frame: Frame, now: number): void {
    const raw = this.checked(frame, now);
    const target = this.streamOf(stream);
    const own = typeof stream === "number" ? undefined : (stream as OwnStream);
    const sends = own === undefined ? this.sendsOn(stream as number) : own.sends;
    if (!sends(frame.type)) {
      throw new EncodeError("invalid_value", `the client does not send ${frame.type} on this stream (spec 5.6)`);
    }
    if (frame.type === "DGRAM_BIND") this.bind(frame.key);
    if (frame.type === "DATAGRAM") this.fitDatagram(frame);
    const call = own === undefined ? this.calls.get(stream as number) : own.call;
    if (call !== undefined && frame.type !== "EXTENSION") {
      const step = sentOn(call, frame.type);
      if (step === "refused") {
        throw new EncodeError("invalid_value", `the call takes no ${frame.type} from the client now (spec 6.3)`);
      }
      if (step === "ignored") return;
      if (frame.type === "CREDIT") granted(call, frame.credit);
      if (frame.type === "ITEM") spend(call, raw.data.length);
      if (complete(call) && typeof target === "number") this.calls.delete(target);
    }
    if (typeof target === "number") this.enqueue(target, raw, frame.type);
    else target.push({ raw, type: frame.type });
    this.delayPing();
  }

  /**
   * Records datagram key `key` as bound, or throws `invalid_value` for a key above 2^62 - 1, which
   * no datagram can carry and which uses up no binding, for a key already bound, and for one past
   * {@link MAX_DGRAM_KEYS}, which the server would close the session for (spec 11.2, 11.3).
   */
  private bind(key: bigint): void {
    refuseWideVarint(key, "key");
    if (this.boundKeys.has(key)) {
      throw new EncodeError("invalid_value", `datagram key ${key} is already bound (spec 11.2)`);
    }
    if (this.boundKeys.size >= MAX_DGRAM_KEYS) {
      throw new EncodeError("invalid_value", `the client has bound ${MAX_DGRAM_KEYS} datagram keys (spec 11.2)`);
    }
    this.boundKeys.add(key);
  }

  /**
   * Throws `invalid_value` for a DATAGRAM above the server's WELCOME `limits.max_dgram`, which the
   * server closes the session for. The limit counts the size the datagram would have as a
   * WebTransport payload: the type byte, the key and seq varints and the data (spec 11.3, 11.4).
   */
  private fitDatagram(frame: Datagram): void {
    if (this.state.kind !== "established") return;
    refuseWideVarint(frame.key, "key");
    refuseWideVarint(frame.seq, "seq");
    const size = 1 + varintLength(frame.key) + varintLength(frame.seq) + frame.data.length;
    const limit = this.state.welcome.limits.maxDgram;
    if (BigInt(size) > limit) {
      const reason = `a ${size}-byte datagram is above the server's max_dgram ${limit} (spec 11.4)`;
      throw new EncodeError("invalid_value", reason);
    }
  }

  /**
   * Takes back the opening frame of `stream` before it leaves, so the stream never opens and takes no
   * ID: the frames {@link send} held on it are dropped with it, and {@link send} refuses it from then
   * on (spec 6.1). Returns whether it took the frame back: true while the frame is queued, false once
   * it has left or was taken back, once the session has ended, which dropped it, and for a handle this
   * session did not hand out.
   */
  withdraw(stream: StreamHandle): boolean {
    if (this.state.kind !== "established" || !this.owns(stream) || stream.phase.kind !== "queued") return false;
    stream.phase = { kind: "withdrawn" };
    this.queuedLanes.delete(stream);
    this.waiting--;
    return true;
  }

  /**
   * Forgets the server call on `stream` as this client's callee, as if it were complete: the frames
   * the server sends on it later find a closed stream and are ignored (spec 6.1). For a call whose
   * deadline passed after the client's END, which leaves nothing to send on it (spec 6.3, 8.6), so
   * the calls the server holds open stay within HELLO `max_calls`. Frames already queued still leave.
   * An even `stream`, one of the client's own calls, is left as it is, and a session that is not
   * established forgets nothing, so an ended one keeps the {@link openCalls} it ended with.
   */
  forget(stream: number): void {
    if (this.state.kind !== "established") return;
    if (stream % 2 === 1) this.calls.delete(stream);
  }

  /**
   * Marks the ITEM and END frames {@link send} queued on the server call `stream` and the driver has
   * not taken as not to leave, as the client's own CANCEL does on a call it made, so a locally made
   * ERROR sent next leaves in the second class alone, also under backpressure (spec 4.3). Frames
   * sent on `stream` afterwards leave as usual.
   */
  discard(stream: number): void {
    this.drop(stream);
  }

  /**
   * The bytes of ITEM data the client may still send on `stream` before the server's next CREDIT
   * (spec 6.4): a client stream's handle, also while its CALL is queued, or the number of an open
   * server call. Returns nothing where the client sends no ITEMs: a call of a shape with none in
   * that direction, or one whose sending half ended, a withdrawn handle, another session's handle,
   * any other number, and a session not established or ended. A server CREDIT on the call is handed
   * on as a `frame` output, which says that this window may have grown.
   */
  sendWindow(stream: number | StreamHandle): number | undefined {
    if (this.state.kind !== "established") return undefined;
    let call: Halves | undefined;
    if (typeof stream === "number") {
      call = stream % 2 === 1 ? this.calls.get(stream) : undefined;
    } else if (this.owns(stream) && stream.phase.kind !== "withdrawn") {
      call = stream.call;
    }
    return call !== undefined && sendsItems(call) ? call.sendWindow : undefined;
  }

  /**
   * Ends the session at `now` with CLOSE `code` and `msg` (spec 7.7), then closes the transport
   * with `4000 + code`. `msg` is cut to the 123 bytes a WebSocket close frame holds, in the CLOSE
   * frame as well, and left out when it has no UTF-8 form. CLOSE goes ahead of every frame still
   * queued to send, behind only a PING or PONG already queued, all three of the first priority class
   * (spec 6.6). The frames still queued are dropped, with the frames received in the same message
   * that the driver has not handed on yet; a client stream whose opening frame is dropped keeps no
   * ID. A `code` that is not a {@link CloseCode} is sent as INTERNAL.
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
    if (stream !== CONTROL_STREAM && runsTheSession(frame.type)) return this.close(CloseCode.PROTOCOL_ERROR);
    if (!serverFrameAllowed(state.granted, frame)) return this.close(CloseCode.PROTOCOL_ERROR);
    const on = this.arrivedOn(stream, frame);
    if (on === undefined) return this.close(CloseCode.PROTOCOL_ERROR);
    if (on === "closed") return;
    if (on !== "control") {
      this.outputs.push({ kind: "frame", stream, frame, on });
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
        this.outputs.push({ kind: "frame", stream, frame, on });
    }
  }

  /**
   * The kind of stream `frame` arrived on, once the receive table admits it there (spec 5.6, 6.1,
   * 9.2), or nothing when the server may not send it there. A non-opening frame on a call stream no
   * longer open is `closed`, to be ignored whatever its type (spec 6.1); the callee's RESULT or
   * ERROR ends a client call.
   */
  private arrivedOn(stream: number, frame: Frame): StreamKind | "closed" | undefined {
    const kind = this.kindOf(stream);
    if (kind === "new") return this.serverOpened(stream, frame);
    if (kind === "closed") return isOpening(frame) ? undefined : "closed";
    if (kind === undefined || !receivable(frame, kind)) return undefined;
    const call = this.calls.get(stream);
    if (call === undefined) return kind;
    switch (onFrame(call, frame.type, call.local === "caller" ? "callee" : "caller")) {
      case "refused":
        return undefined;
      case "accepted":
        if (frame.type === "ITEM" && !received(call, frame.data.length)) return undefined;
        if (frame.type === "CREDIT" && !credited(call, frame.credit)) return undefined;
        if (call.local === "caller" && (frame.type === "RESULT" || frame.type === "ERROR")) this.drop(stream);
        if (complete(call)) this.calls.delete(stream);
        return kind;
      default:
        return "closed";
    }
  }

  /**
   * The kind of stream `stream` is as a frame arrives: `new` for an odd ID above every one the
   * server opened, nothing for an even ID above every one the client opened, and `closed` for a
   * call stream at or below its initiator's highest ID that is not open (spec 6.1).
   */
  private kindOf(stream: number): StreamKind | "new" | "closed" | undefined {
    if (stream === CONTROL_STREAM) return "control";
    const own = stream % 2 === 0;
    if (stream > (own ? this.lastOpened : this.lastServerOpened)) return own ? undefined : "new";
    if ((own ? this.clientLanes : this.serverLanes).has(stream)) return own ? "client_lane" : "server_lane";
    if (!this.calls.has(stream)) return "closed";
    return own ? "client_call" : "server_call";
  }

  /**
   * Records the server stream `stream` that `frame` opens, and returns its kind; or returns nothing
   * for a frame that opens no stream, or a LANE_OPEN whose lane is outside 1 to 16 or already open
   * (spec 6.1, 9.2).
   */
  private serverOpened(stream: number, frame: Frame): StreamKind | undefined {
    if (frame.type === "CALL") {
      this.lastServerOpened = stream;
      this.calls.set(stream, opened(frame.shape, "callee", this.startingCredit, this.peerCredit()));
      return "server_call";
    }
    if (frame.type !== "LANE_OPEN" || !laneFree(frame.lane, this.serverLanes.values())) return undefined;
    this.lastServerOpened = stream;
    this.serverLanes.set(stream, frame.lane);
    return "server_lane";
  }

  /** The send window a call opened now starts with: the server's starting credit, once established. */
  private peerCredit(): number {
    return this.state.kind === "established" ? this.state.peerStartingCredit : 0;
  }

  private welcomed(welcome: Welcome): void {
    if (!answers(this.hello, welcome)) return this.close(CloseCode.PROTOCOL_ERROR);
    const hb = safeNumber(welcome.hb);
    const idle = safeNumber(welcome.idle);
    const peerMaxFrame = safeNumber(welcome.limits.maxFrame);
    this.state = {
      kind: "established",
      welcome,
      granted: grantedCaps(welcome.caps),
      hb,
      idle,
      peerMaxFrame,
      peerStartingCredit: Math.max(safeNumber(welcome.limits.window), peerMaxFrame - 1),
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

  /**
   * `frame` as raw bytes, once the session is established and the frame fits what the server reads,
   * at `now`.
   *
   * @throws {@link EncodeError} as {@link send} does for the frame.
   */
  private checked(frame: Frame, now: number): RawFrame {
    if (this.state.kind !== "established") throw new EncodeError("invalid_value", "the session is not established");
    const raw = toRawFrame(frame);
    refuseLargeHeader(raw);
    refuseLargeFrame(raw, this.state.peerMaxFrame);
    this.now = now;
    return raw;
  }

  /**
   * Where a frame {@link send} queues on `stream` goes: a stream number, or the frames held on a
   * client stream whose opening frame has not left.
   *
   * @throws {@link EncodeError} as {@link send} does for `stream`.
   */
  private streamOf(stream: number | StreamHandle): number | Held[] {
    if (typeof stream === "number") {
      checkStreamId(stream);
      if (stream % 2 === 0 && stream !== CONTROL_STREAM) {
        throw new EncodeError("invalid_value", `client stream ${stream} is sent on through its handle`);
      }
      return stream;
    }
    if (!this.owns(stream)) throw new EncodeError("invalid_value", "the stream is not one this session opened");
    switch (stream.phase.kind) {
      case "queued":
        return stream.phase.held;
      case "opened":
        return stream.phase.id;
      case "withdrawn":
        throw new EncodeError("invalid_value", "the stream was withdrawn before it opened");
    }
  }

  /**
   * What the client sends on stream 0 or server stream `stream` by the stream table: on an open
   * server call, the callee's frames, which {@link sentOn} then checks against the call; on a server
   * lane nothing, as a lane's peer (spec 9.2); and nothing on a server stream that is no open call
   * or lane, finished, skipped or not opened yet, which the server would ignore (spec 6.1).
   */
  private sendsOn(stream: number): Sends {
    if (stream === CONTROL_STREAM) return ON_CONTROL;
    return this.calls.has(stream) ? AS_CALLEE : ON_SERVER_LANE;
  }

  /** Whether `stream` is a handle {@link open} of this session returned. */
  private owns(stream: StreamHandle): stream is OwnStream {
    return stream instanceof OwnStream && stream.session === this;
  }

  /**
   * Opens `stream` as its opening frame leaves: takes the next even ID and queues `held`, the frames
   * sent on it meanwhile, each in its class, on that ID. Returns the ID.
   */
  private openStream(stream: OwnStream, held: readonly Held[]): number {
    const id = this.lastOpened + 2;
    this.lastOpened = id;
    this.waiting--;
    stream.phase = { kind: "opened", id };
    const lane = this.queuedLanes.get(stream);
    if (lane !== undefined) {
      this.queuedLanes.delete(stream);
      this.clientLanes.set(id, lane);
    } else if (stream.call !== undefined) this.calls.set(id, stream.call);
    for (const { raw, type } of held) this.enqueue(id, raw, type);
    return id;
  }

  /** Queues a frame this session makes itself (HELLO, PING, PONG, CLOSE) on `stream`. */
  private transmit(stream: number, frame: Frame, raw: RawFrame = toRawFrame(frame)): void {
    this.enqueue(stream, raw, frame.type);
    this.delayPing();
  }

  /**
   * Queues `raw`, a frame of type `type`, on `stream` in its class: encoded at once in the first, raw
   * in the others. An order-bound frame of a call stream joins the class the stream's waiting ones
   * are in, if that is a lower one, so it never leaves before them; a CANCEL drops the stream's
   * waiting ones, which it would otherwise pass (spec 6.6, 8.9).
   */
  private enqueue(stream: number, raw: RawFrame, type: Frame["type"]): void {
    const priority = priorityOf(type);
    if (priority === 1) return this.urgent.push(this.encoded(stream, raw));
    if (type === "CANCEL") this.drop(stream);
    if (!orderedOn(stream, type)) return this.transmits[priority].push({ raw, stream, type });
    const lagging = this.joined(stream, priority);
    this.transmits[lagging.priority].push({ raw, stream, type, lagging });
  }

  /**
   * The record of the order-bound frames waiting on `stream` that a frame queued now joins, whose
   * `priority` is its class.
   */
  private joined(stream: number, natural: QueuedPriority): Lagging {
    const waiting = this.lagging.get(stream);
    if (waiting === undefined) {
      const created: Lagging = { priority: natural, count: 1, dropped: false };
      this.lagging.set(stream, created);
      return created;
    }
    waiting.count++;
    waiting.priority = Math.max(waiting.priority, natural) as QueuedPriority;
    return waiting;
  }

  /** Marks the order-bound frames waiting on `stream` as not to leave, and takes their record off the stream. */
  private drop(stream: number): void {
    const waiting = this.lagging.get(stream);
    if (waiting === undefined) return;
    waiting.dropped = true;
    this.lagging.delete(stream);
  }

  /** Takes one frame of `stream` off the waiting count of its record `waiting`, and says whether it may leave. */
  private leaves(stream: number, waiting: Lagging | undefined): boolean {
    if (waiting === undefined) return true;
    if (--waiting.count === 0 && this.lagging.get(stream) === waiting) this.lagging.delete(stream);
    return !waiting.dropped;
  }

  /** Moves the next PING to `hb` from now, since a frame was just queued (spec 7.5). */
  private delayPing(): void {
    if (this.state.kind === "established") this.state.pingAt = this.now + this.state.hb;
  }

  /** `raw` on `stream` as the one WebSocket message it leaves in, under the peer's `max_frame`. */
  private encoded(stream: number, raw: RawFrame): Transmit {
    const peerMaxFrame = this.state.kind === "established" ? this.state.peerMaxFrame : MAX_FRAME_FLOOR;
    return { kind: "transmit", data: encodeMessages([{ stream, frame: raw }], peerMaxFrame)[0] as Uint8Array };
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
   * `close` when given, closes the transport unless it is lost, and queues the `ended` output. A
   * client stream whose opening frame was dropped keeps no ID.
   */
  private end(ending: Ending, close?: Close): void {
    for (const priority of QUEUED_PRIORITIES) this.transmits[priority].clear();
    this.lagging.clear();
    if (ending.kind === "closed" && ending.by === "local") this.outputs.clear();
    else this.urgent.retain((output) => output.kind !== "transmit");
    if (close !== undefined) this.transmit(CONTROL_STREAM, close);
    if (ending.kind !== "transport_lost") this.closeTransport(ending.code, ending.msg);
    this.state = { kind: "ended" };
    this.outputs.push({ kind: "ended", ending });
  }
}

/**
 * Whether `welcome` is a WELCOME this client can use for `hello`: our version, a codec and only
 * capabilities HELLO offered (spec 7.2, 7.10), `limits.window` present (spec 4.3), a session ID
 * in spec 7.2's form, a `user`, when present, of 1 to 255 UTF-8 bytes (spec 7.2, 13.3), nonzero
 * `hb` and `idle`, and `token` and `resume_window` when `resume` is granted (spec 7.8).
 */
function answers(hello: Hello, welcome: Welcome): welcome is Welcome & { limits: { window: bigint } } {
  const resumeFields = welcome.token !== undefined && welcome.resumeWindow !== undefined;
  return (
    welcome.version === VERSION &&
    hello.codecs.includes(welcome.codec) &&
    grantsOnlyRequested(hello.caps, welcome.caps) &&
    welcome.limits.window !== undefined &&
    SESSION_ID.test(welcome.session) &&
    (welcome.user === undefined || (welcome.user !== "" && utf8Length(welcome.user) <= MAX_USER_ID_BYTES)) &&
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
 * The decoded-size limit of a session whose `max_frame` is `maxFrame`: `set`, or 8 × `maxFrame`
 * when it is unset.
 *
 * @throws {@link EncodeError} `limits_below_floor` for a `set` below {@link decodedFloor}.
 * @throws RangeError when `set` is not a non-negative integer.
 */
function decodedLimit(set: number | undefined, maxFrame: number): number {
  if (set === undefined) return decodedBudget(maxFrame);
  checkLimit("maxDecoded", set);
  const floor = decodedFloor(maxFrame);
  if (set < floor) {
    const why = `maxDecoded ${set} is below ${floor}, one text string of max_frame - 1 bytes`;
    throw new EncodeError("limits_below_floor", why);
  }
  return set;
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

/**
 * Whether one more client stream can be opened while `waiting` are queued and the highest opened is
 * `lastOpened`: each takes the next even ID as it leaves, and the last of them must be at most
 * 2^53 - 1 (spec 6.1).
 */
export function idSpaceLeft(lastOpened: number, waiting: number): boolean {
  return lastOpened + 2 * (waiting + 1) <= Number.MAX_SAFE_INTEGER;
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
