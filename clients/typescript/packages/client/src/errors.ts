import type { Codec } from "./data.js";
import type { Meta } from "./frames.js";

/** Session close codes (spec 15.1). On WebSocket the close frame carries `4000 + code`. */
export const CloseCode = {
  NORMAL: 0,
  PROTOCOL_ERROR: 1,
  UNSUPPORTED_VERSION: 2,
  UNAUTHENTICATED: 3,
  FORBIDDEN: 4,
  IDLE_TIMEOUT: 5,
  SLOW_CONSUMER: 6,
  GOING_AWAY: 7,
  INTERNAL: 8,
  FRAME_TOO_LARGE: 9,
  LIMIT_EXCEEDED: 10,
  RESUME_FAILED: 11,
  HANDSHAKE_TIMEOUT: 12,
  CONTRACT_MISMATCH: 13,
} as const;

/** One of the {@link CloseCode} values. */
export type CloseCode = (typeof CloseCode)[keyof typeof CloseCode];

const CLOSE_CODES: ReadonlySet<number> = new Set(Object.values(CloseCode));

/**
 * Maps a received close code to a known one. A code this runtime does not know becomes
 * `INTERNAL`, so codes added by later drafts do not break it (spec 15).
 */
export function closeCodeFromWire(value: bigint | number): CloseCode {
  const n = typeof value === "bigint" ? (value <= 0xffffn ? Number(value) : -1) : value;
  return CLOSE_CODES.has(n) ? (n as CloseCode) : CloseCode.INTERNAL;
}

/** Call status codes (spec 15.2), as gRPC numbers them. ERROR never carries `OK`. */
export const StatusCode = {
  OK: 0,
  CANCELLED: 1,
  UNKNOWN: 2,
  INVALID_ARGUMENT: 3,
  DEADLINE_EXCEEDED: 4,
  NOT_FOUND: 5,
  ALREADY_EXISTS: 6,
  PERMISSION_DENIED: 7,
  RESOURCE_EXHAUSTED: 8,
  FAILED_PRECONDITION: 9,
  ABORTED: 10,
  OUT_OF_RANGE: 11,
  UNIMPLEMENTED: 12,
  INTERNAL: 13,
  UNAVAILABLE: 14,
  DATA_LOSS: 15,
  UNAUTHENTICATED: 16,
} as const;

/** One of the {@link StatusCode} values. */
export type StatusCode = (typeof StatusCode)[keyof typeof StatusCode];

const STATUS_CODES: ReadonlySet<number> = new Set(Object.values(StatusCode));

/** Whether `code` is a {@link StatusCode} an ERROR may carry: one this runtime knows, other than `OK` (spec 15). */
export function isErrorCode(code: number): code is StatusCode {
  return code !== StatusCode.OK && STATUS_CODES.has(code);
}

/**
 * Maps the code of a received ERROR to a known one. A code this runtime does not know, and `OK`,
 * which ERROR never carries, become `UNKNOWN` (spec 15).
 */
export function statusCodeFromWire(value: bigint): StatusCode {
  const n = value <= 0xffffn ? Number(value) : -1;
  return isErrorCode(n) ? n : StatusCode.UNKNOWN;
}

/** What a {@link StatusError} carries besides its code and message. */
export interface StatusErrorFields {
  /** The typed error detail, decoded against the method's error type. */
  readonly detail?: unknown;
  /** Whether the handler provably never ran (spec 8.4), so the call may be retried. */
  readonly nx?: boolean | undefined;
  /** The ERROR's metadata (spec 8.7). */
  readonly meta?: Meta | undefined;
  /** The local failure behind an error this runtime made, such as a {@link DataError}. */
  readonly cause?: unknown;
}

/**
 * A call that failed: an ERROR from the callee, or an error this runtime made for a call that
 * could not go out or could not complete (spec 8.4, 8.10). `nx` is true only when the handler
 * provably never ran.
 */
export class StatusError extends Error {
  override readonly name: string = "StatusError";

  /** The typed error detail, when the ERROR carried one. */
  readonly detail: unknown;

  /** Whether the handler provably never ran. */
  readonly nx: boolean;

  /** The ERROR's metadata, when it carried any. */
  readonly meta: Meta | undefined;

  constructor(
    readonly code: StatusCode,
    message: string,
    fields: StatusErrorFields = {},
  ) {
    super(message, fields.cause === undefined ? undefined : { cause: fields.cause });
    this.detail = fields.detail;
    this.nx = fields.nx ?? false;
    this.meta = fields.meta;
  }
}

/**
 * Why a header section was refused (spec 5.4.1). The names match the `error` field of the header
 * vectors; `key_not_unsigned` is a frame header with a key other than an unsigned integer. The
 * data-section reader reports the same reasons, and `over_budget` besides, which no header gives.
 */
export type HeaderErrorReason =
  | "not_a_map"
  | "trailing_bytes"
  | "malformed"
  | "indefinite_length"
  | "tag"
  | "duplicate_key"
  | "too_deep"
  | "too_large"
  | "key_not_unsigned"
  | "over_budget";

/** What is wrong with a header field of a typed frame. */
export type FieldProblem = "missing" | "wrong_type" | "unexpected" | "out_of_range";

/** A header field that is missing or invalid. */
export interface FieldError {
  /** The frame type byte. */
  readonly frameType: number;
  /** The header key; for a bad entry inside a nested map, the key of that map. */
  readonly key: number;
  /** What is wrong. */
  readonly problem: FieldProblem;
  /** The frame's `rid`, when it decoded, so a control request can be answered (spec 7.9). */
  readonly rid: bigint | undefined;
}

/**
 * The kinds of {@link ProtocolError} the wire layer raises.
 *
 * - `frame_too_large`: a frame Length above `max_frame` (FRAME_TOO_LARGE).
 * - `malformed_message`: an empty WebSocket message.
 * - `text_message`: a text WebSocket message (spec 4.3).
 * - `message_too_large`: a WebSocket message above `2 x max_frame` (spec 4.3).
 * - `leftover_bytes`: bytes after the last complete WsFrame of a message (spec 5.4).
 * - `stream_id_too_large`: a stream ID above 2^53 - 1, which this runtime cannot hold exactly.
 * - `stream_ended_mid_frame`: a stream that ends (FIN) inside a frame (spec 5.3).
 * - `malformed_header`: a header section that breaks spec 5.4.1; `reason` says which rule.
 * - `heartbeat_too_large`: a PING or PONG data section over 8 bytes (spec 7.4).
 * - `unexpected_data_section`: a data section on a frame type without one.
 * - `frame_type_not_allowed`: an unknown must-understand frame type (spec 5.6).
 * - `invalid_header_field`: a missing or ill-typed field; `field` says which.
 * - `invalid_control_request_field`: the same in a control request with a `rid`, answered with
 *   REQUEST_ERROR instead of closing the session (spec 7.9).
 */
export type ProtocolErrorKind =
  | "frame_too_large"
  | "malformed_message"
  | "text_message"
  | "message_too_large"
  | "leftover_bytes"
  | "stream_id_too_large"
  | "stream_ended_mid_frame"
  | "malformed_header"
  | "heartbeat_too_large"
  | "unexpected_data_section"
  | "frame_type_not_allowed"
  | "invalid_header_field"
  | "invalid_control_request_field";

/**
 * What the session does about a {@link ProtocolError}: close with `code`, or answer the control
 * request `rid` with REQUEST_ERROR INVALID_ARGUMENT, the status for a bad field (spec 15.2).
 */
export type Outcome =
  | { readonly action: "close"; readonly code: CloseCode }
  | { readonly action: "request_error"; readonly rid: bigint; readonly status: typeof StatusCode.INVALID_ARGUMENT };

/**
 * Bytes received from the peer that break the protocol. {@link ProtocolError.outcome} says how the
 * session reacts: close with a code from spec 15.1, or answer a control request with REQUEST_ERROR.
 */
export class ProtocolError extends Error {
  override readonly name = "ProtocolError";

  /** The header rule that failed, for `malformed_header`. */
  readonly reason: HeaderErrorReason | undefined;

  /** The bad field, for `invalid_header_field` and `invalid_control_request_field`. */
  readonly field: FieldError | undefined;

  constructor(
    readonly kind: ProtocolErrorKind,
    detail: { reason?: HeaderErrorReason; field?: FieldError } = {},
  ) {
    super(detail.reason ? `${kind}: ${detail.reason}` : detail.field ? `${kind}: ${describe(detail.field)}` : kind);
    this.reason = detail.reason;
    this.field = detail.field;
  }

  /**
   * A field error, classified as a control request error when the frame is a control request
   * (spec 7.9) and its `rid` decoded.
   */
  static field(field: FieldError, controlRequest: boolean): ProtocolError {
    const control = controlRequest && field.rid !== undefined;
    return new ProtocolError(control ? "invalid_control_request_field" : "invalid_header_field", { field });
  }

  /** The reaction spec 15.1 and 7.9 prescribe. */
  get outcome(): Outcome {
    if (this.kind === "frame_too_large") return { action: "close", code: CloseCode.FRAME_TOO_LARGE };
    if (this.kind === "invalid_control_request_field" && this.field?.rid !== undefined) {
      return { action: "request_error", rid: this.field.rid, status: StatusCode.INVALID_ARGUMENT };
    }
    return { action: "close", code: CloseCode.PROTOCOL_ERROR };
  }
}

function describe(field: FieldError): string {
  return `${field.problem} field ${field.key} in frame type 0x${field.frameType.toString(16).padStart(2, "0")}`;
}

/**
 * The kinds of {@link EncodeError}.
 *
 * - `out_of_range`: a varint value above 2^62 - 1, or not a non-negative integer; a raw frame's
 *   type or flags outside 0 to 255; a CBOR simple value outside 0 to 255 or argument outside 0 to
 *   2^64 - 1; in a data value, an integer outside its type, an `f32` with no exact
 *   single-precision form, or a timestamp outside 0000-01-01 to 9999-12-31 (spec 12.3).
 * - `payload_too_large`: a frame payload no Length varint holds.
 * - `frame_too_large`: a frame above the peer's `max_frame`, or a message above `2 x max_frame`.
 * - `stream_id_out_of_range`: a stream ID that is not a non-negative safe integer.
 * - `not_an_extension_type`: an extension frame with a type byte below `0x80`.
 * - `limits_below_floor`: HELLO or WELCOME `limits` with `max_frame` or `window` below 64 KiB, or a
 *   `maxDecoded` below one text string of `max_frame` less one byte (spec 12.3).
 * - `limits_above_max`: HELLO or WELCOME `limits` with `window` above 2^31 - 1 or `max_frame`
 *   above 2^31 (spec 6.4).
 * - `invalid_field`: a typed field value the decoder would refuse, such as a metadata name
 *   outside `[a-z0-9-]`, a heartbeat over 8 bytes, a fingerprint that is not 32 bytes or a CREDIT
 *   increment of 0.
 * - `duplicate_key`: two keys of one map with the same encoding, in a header or a `cbor` data
 *   value.
 * - `reserved_simple_value`: a CBOR simple value from 20 to 31. 20 to 23 are the encodings of
 *   false, true, null and undefined, and 24 to 31 are reserved (RFC 8949 §3.3).
 * - `lone_surrogate`: text holding a lone UTF-16 surrogate, which has no UTF-8 form.
 * - `tag_in_header`: a CBOR tag in a header, where spec 5.4.1 allows none.
 * - `invalid_value`: a data value of the wrong JavaScript type for its contract type, such as a
 *   `number` for an `i64` or an uppercase `uuid`.
 * - `missing_field`: a struct value without a field that is not `optional`.
 * - `unknown_variant`: an enum value whose `kind` the type does not declare, the open-enum
 *   catch-all among them, since it is decode-only.
 * - `unknown_type`: a `ref` to a name the types table does not hold, or to an alias that loops
 *   back to itself without reaching a type.
 * - `not_json`: a value `json` cannot hold: NaN, an infinity, or an `any` item that is a byte
 *   string, a tag, `undefined`, a simple value, or a map with a key that is not text or appears twice.
 * - `too_deep`: a data value nested deeper than the receiver's depth limit.
 * - `no_credit`: an ITEM whose data is above what is left of its call's send window (spec 6.4).
 */
export type EncodeErrorKind =
  | "out_of_range"
  | "payload_too_large"
  | "frame_too_large"
  | "stream_id_out_of_range"
  | "not_an_extension_type"
  | "limits_below_floor"
  | "limits_above_max"
  | "invalid_field"
  | "duplicate_key"
  | "reserved_simple_value"
  | "lone_surrogate"
  | "tag_in_header"
  | "invalid_value"
  | "missing_field"
  | "unknown_variant"
  | "unknown_type"
  | "not_json"
  | "too_deep"
  | "no_credit";

/**
 * A value this side was asked to send that has no valid encoding, or a frame the session does not
 * send now: its state, the stream's rules or the call's credit forbid it. Nothing is sent. For a data
 * value, `path` says where in it the problem is: `$` for the value itself, `$.sentAt`, `$[2]`,
 * `$["key"]`, with each struct field by the name the value uses for it.
 */
export class EncodeError extends Error {
  override readonly name = "EncodeError";

  constructor(
    readonly kind: EncodeErrorKind,
    message: string = kind,
    readonly path?: string,
  ) {
    super(path === undefined ? message : `${message} at ${path}`);
  }
}

/**
 * Why a data section was refused (spec 12.3).
 *
 * - `malformed`: bytes that are not one complete CBOR item or JSON text, with the CBOR rule that
 *   failed, such as `trailing_bytes`, as `detail`.
 * - `too_deep`: arrays and maps nested deeper than the depth limit.
 * - `over_budget`: a value that would decode to more than the decoded-size limit, found as it is
 *   read (spec 12.3): see {@link DataLimits.maxDecoded}.
 * - `duplicate_key`: a map or object with a key twice, at any depth, `any` values included.
 * - `undeclared_tag`: a CBOR tag where the type declares none, or another tag than the one a
 *   `timestamp` or `uuid` declares (spec 12.3).
 * - `wrong_type`: an item of another kind than the type takes, such as a float for a `u8`.
 * - `out_of_range`: an integer outside its type, a finite float that rounds to infinity in
 *   single precision for an `f32`, a number past the doubles, or a timestamp outside what
 *   RFC 3339 writes.
 * - `not_canonical`: text in a form `json` does not write: a 64-bit integer with a sign or
 *   leading zeros, padded base64url, a timestamp without milliseconds or not in UTC, an uppercase
 *   uuid.
 * - `missing_field`: a struct without a field that is not `optional`.
 * - `unknown_variant`: a variant a closed enum does not declare, a unit variant with a value or a
 *   data variant without one.
 * - `length`: a tuple with another number of items, or a uuid that is not 16 bytes.
 * - `unknown_type`: a `ref` to a name the types table does not hold, or to an alias that loops
 *   back to itself without reaching a type.
 */
export type DataErrorReason =
  | "malformed"
  | "too_deep"
  | "over_budget"
  | "duplicate_key"
  | "undeclared_tag"
  | "wrong_type"
  | "out_of_range"
  | "not_canonical"
  | "missing_field"
  | "unknown_variant"
  | "length"
  | "unknown_type";

/**
 * A data section that does not decode as its contract type (spec 12.3). For a call it is answered
 * with INVALID_ARGUMENT; the session goes on. `path` says where: `$`, `$.sent_at`, `$[2]`, with
 * each struct field by its name on the wire.
 */
export class DataError extends Error {
  override readonly name = "DataError";

  constructor(
    readonly codec: Codec,
    readonly reason: DataErrorReason,
    readonly detail?: string,
    readonly path: string = "$",
  ) {
    super(`${reason}${detail === undefined ? "" : `: ${detail}`} at ${path}`);
  }
}

/**
 * The {@link StatusError}s this runtime built: for an outgoing call or notification (a received
 * ERROR, a refusal before sending, a cancel, a passed deadline, an ended session, an answer that
 * does not decode), or a refusal of a value a producer yields. A WeakSet, not a field, so an
 * application cannot mark or unmark an error by hand.
 */
const RUNTIME_FAILURES = new WeakSet<StatusError>();

/**
 * Whether `error` is a {@link StatusError} this runtime built, not one the application made: a
 * server-call handler that lets it through answers INTERNAL.
 */
export function isRuntimeFailure(error: unknown): boolean {
  return error instanceof StatusError && RUNTIME_FAILURES.has(error);
}

/** Marks `error` as built by this runtime, and returns it. */
export function runtimeFailure(error: StatusError): StatusError {
  RUNTIME_FAILURES.add(error);
  return error;
}
