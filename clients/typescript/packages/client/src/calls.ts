import { type Codec, type DataLimits, decodeData, encodeData } from "./data.js";
import { DataError, EncodeError, StatusCode, StatusError, statusCodeFromWire } from "./errors.js";
import {
  type Call,
  type CallError,
  type CallResult,
  type End,
  type Frame,
  isMetaName,
  type Meta,
  type Notify,
} from "./frames.js";
import { isBytes, isMap } from "./realm.js";
import type { StreamHandle } from "./session.js";
import { Inflow, Outflow, type OutflowHost, iteratorOf } from "./streams.js";
import type { ContractType, Types } from "./types.js";
import { CONTROL_STREAM } from "./wire.js";

/**
 * What the runtime needs to know about a server method to notify it: generated code holds one per
 * notification method. `params` are the parameter types in contract order and `types` the
 * manifest's named types they refer to.
 */
export interface NotifySignature {
  readonly method: string;
  readonly params: readonly ContractType[];
  readonly types: Types;
}

/**
 * What the runtime needs to know about a server method to call it: generated code holds one per
 * method. Beside the parameters, `returns` is the return type and `error` the declared error type,
 * if any.
 */
export interface CallSignature extends NotifySignature {
  readonly returns: ContractType;
  readonly error?: ContractType | undefined;
  /**
   * Whether the method is `idempotent` in the manifest (spec 12.2): a client may retry it after a
   * failure whose outcome is unknown. Nothing reads it yet (the retry policy is #83); a call is sent
   * the same either way.
   */
  readonly idempotent?: boolean | undefined;
}

/**
 * What the runtime needs to know about a server-stream method to call it (spec 8.1, shape 1):
 * generated code holds one per method. Beside the parameters, `yields` is the type of each item
 * and `error` the declared error type, if any.
 */
export interface ServerStreamSignature extends NotifySignature {
  readonly yields: ContractType;
  readonly error?: ContractType | undefined;
  /** Whether the method is `idempotent` in the manifest (spec 12.2), as {@link CallSignature.idempotent}. */
  readonly idempotent?: boolean | undefined;
}

/**
 * What the runtime needs to know about a client-stream method to call it (spec 8.1, shape 2):
 * generated code holds one per method. Beside the parameters, `accepts` is the type of each item the
 * caller sends, `returns` the return type and `error` the declared error type, if any.
 */
export interface ClientStreamSignature extends NotifySignature {
  readonly accepts: ContractType;
  readonly returns: ContractType;
  readonly error?: ContractType | undefined;
  /** Whether the method is `idempotent` in the manifest (spec 12.2), as {@link CallSignature.idempotent}. */
  readonly idempotent?: boolean | undefined;
}

/**
 * What the runtime needs to know about a bidirectional-stream method to call it (spec 8.1, shape 3):
 * generated code holds one per method. Beside the parameters, `accepts` is the type of each item the
 * caller sends, `yields` the type of each item it receives and `error` the declared error type, if any.
 */
export interface BidiStreamSignature extends NotifySignature {
  readonly accepts: ContractType;
  readonly yields: ContractType;
  readonly error?: ContractType | undefined;
  /** Whether the method is `idempotent` in the manifest (spec 12.2), as {@link CallSignature.idempotent}. */
  readonly idempotent?: boolean | undefined;
}

/** Every shape of method signature a call can start from. */
type Signature = CallSignature | ServerStreamSignature | ClientStreamSignature | BidiStreamSignature;

/** Call metadata as the caller writes it: a map or a plain object of names to text or bytes. */
export type MetaInput = Meta | Readonly<Record<string, string | Uint8Array>>;

/** Options of one call (spec 12.4). */
export interface CallOptions {
  /**
   * Aborting it sends CANCEL and rejects the call with CANCELLED (spec 8.5). A CALL that has not
   * left yet is dropped instead, nothing is sent, and the call rejects with `nx`. What its
   * `removeEventListener` throws when the call ends is ignored.
   */
  readonly signal?: AbortSignal | undefined;
  /**
   * Milliseconds from now, or for a server or bidirectional stream from its first `next()`, which sends
   * its CALL (a client stream sends its CALL at once, so its clock starts then): sent as CALL
   * `deadline` and enforced here too, for the whole call, a request stream's items included (spec 8.6),
   * by sending CANCEL and
   * rejecting with DEADLINE_EXCEEDED (spec 8.6), or, while the CALL has not left yet, by dropping
   * it and rejecting with `nx`. A fraction is rounded up. When the clock, rounded up, plus the
   * deadline passes 2^53 - 1 ms, no local timer runs, and the callee still enforces the deadline
   * it was sent.
   */
  readonly deadline?: number | undefined;
  /** Call metadata (spec 8.7). Names are `[a-z0-9-]`. */
  readonly meta?: MetaInput | undefined;
  /**
   * Receives the metadata (trailers) of the RESULT of a call or a client stream, or of the END of a
   * server or bidirectional stream, when it has any, right before the call resolves or the stream is
   * done. A bidirectional stream's trailers come with the callee's END, which can come before the
   * caller's own END.
   */
  readonly onTrailers?: ((meta: Meta) => void) | undefined;
}

/** Options of one notification (spec 9.1). */
export interface NotifyOptions {
  /** Notification metadata (spec 8.7). Names are `[a-z0-9-]`. */
  readonly meta?: MetaInput | undefined;
}

/** What {@link Calls} needs from the session it runs on. */
export interface CallHost {
  /** The codec WELCOME chose. */
  readonly codec: Codec;
  /** What a RESULT, an ERROR detail or an ITEM may decode to (spec 12.3). */
  readonly dataLimits: DataLimits;
  /** WELCOME `limits.max_calls`. */
  readonly maxCalls: bigint;
  /** Whether the session has ended. */
  readonly ended: boolean;
  /** Whether WELCOME granted `resume`, so every sequenced frame needs `seq` (spec 7.8). */
  readonly sequenced: boolean;
  /** Whether WELCOME granted `streams`, which a CALL of shape 1 to 3 needs (spec 7.10). */
  readonly streams: boolean;
  /**
   * Starts a client stream with `frame` and returns its handle, whose `id` is set once the frame has
   * left, when the driver hands the handle to {@link Calls.opened}. It only queues the frame: the
   * caller records the handle before any {@link send} or drain on the host, so the frame cannot
   * leave before its call is known.
   */
  open(frame: Frame): StreamHandle;
  /** Sends `frame` on `stream`: a client stream's handle, or 0 for a NOTIFY. */
  send(stream: number | StreamHandle, frame: Frame): void;
  /**
   * Takes back the opening frame of `stream` before it leaves, so nothing is sent on that stream.
   * Returns whether it took the frame back: true while the frame waits to leave, false once it has
   * left or was taken back, or once the session has ended, which dropped it.
   */
  withdraw(stream: StreamHandle): boolean;
  /**
   * Hands the frames queued so far to the transport: called once a call that started outside a
   * host call, on a server stream's first `next()`, has been recorded.
   */
  flush(): void;
  /** The monotonic clock, in milliseconds. */
  now(): number;
  /**
   * The bytes of ITEM data the call on `stream` may still send before the server's next CREDIT, or
   * `undefined` when it sends no more (spec 6.4).
   */
  sendWindow(stream: StreamHandle): number | undefined;
  /** Runs `task` outside the driver's drain, where application code may run. */
  defer(task: () => void): void;
}

/** Where a call frame goes: handled, ignored, or a protocol violation that closes the session. */
export type Delivery = "handled" | "ignored" | "protocol_error";

/** The `shape` of a unary call in CALL (spec 8.1). */
export const UNARY = 0n;

/** The `shape` of a server-stream call in CALL (spec 8.1). */
const SERVER_STREAM = 1n;

/** The `shape` of a client-stream call in CALL (spec 8.1). */
const CLIENT_STREAM = 2n;

/** The `shape` of a bidirectional-stream call in CALL (spec 8.1). */
const BIDI_STREAM = 3n;

/** The earliest `deadlineAt` of `calls`, or `undefined` when none has one. */
export function earliestDeadline(calls: Iterable<{ readonly deadlineAt: number | undefined }>): number | undefined {
  let at: number | undefined;
  for (const call of calls) {
    if (call.deadlineAt !== undefined && (at === undefined || call.deadlineAt < at)) at = call.deadlineAt;
  }
  return at;
}

/**
 * `now` rounded up plus `deadline` ms, a whole number that is never early and at most 1 ms late, or
 * `undefined` when the sum is past Number.MAX_SAFE_INTEGER and so not exact.
 */
export function deadlineAt(now: number, deadline: bigint): number | undefined {
  const from = Math.ceil(now);
  return deadline > BigInt(Number.MAX_SAFE_INTEGER - from) ? undefined : from + Number(deadline);
}

/**
 * The {@link StatusError}s this runtime built for an outgoing call or notification: a received
 * ERROR, a refusal before sending, a cancel, a passed deadline, an ended session, an answer that
 * does not decode. A WeakSet, not a field, so an application cannot mark or unmark an error by hand.
 */
const OUTGOING_FAILURES = new WeakSet<StatusError>();

/**
 * Whether `error` is a {@link StatusError} this runtime built for an outgoing call or notification,
 * not one the application made: a server-call handler that lets it through answers INTERNAL.
 */
export function isOutgoingFailure(error: unknown): boolean {
  return error instanceof StatusError && OUTGOING_FAILURES.has(error);
}

function outgoingFailure(error: StatusError): StatusError {
  OUTGOING_FAILURES.add(error);
  return error;
}

/**
 * Where a call's outcome goes: the promise of a unary or client-stream call, which the RESULT
 * resolves, or the {@link Inflow} of a server or bidirectional stream, which takes its items and END.
 */
type Answer =
  | {
      readonly kind: "result";
      readonly returns: ContractType;
      readonly resolve: (value: unknown) => void;
      readonly reject: (error: unknown) => void;
    }
  | { readonly kind: "items"; readonly inflow: Inflow };

interface Pending {
  readonly stream: StreamHandle;
  readonly signature: Signature;
  readonly answer: Answer;
  readonly outflow: Outflow | undefined;
  readonly onTrailers: ((meta: Meta) => void) | undefined;
  readonly signal: AbortSignal | undefined;
  readonly onAbort: () => void;
  deadlineAt: number | undefined;
  settled: boolean;
  /** Whether the callee's END closed the response half while the request half was still open. */
  responded: boolean;
}

/**
 * The calls this client has open, of every shape (spec 8). A call holds its stream from CALL until
 * the callee's terminal frame, RESULT, ERROR or a stream's END, even after it settled on an abort or
 * the local deadline: after CANCEL everything but the terminal frame is ignored (spec 8.5), and the
 * stream still counts toward WELCOME `max_calls` (spec 6.5). A bidirectional stream whose callee
 * sent END holds it until its own END is sent, or a cancel. A call cancelled while its CALL has
 * not left is withdrawn through {@link CallHost.withdraw} and gives its place back at once. A call
 * is found by its stream ID once {@link opened} has been told its CALL left.
 */
export class Calls {
  private readonly pending = new Map<StreamHandle, Pending>();
  private readonly streams = new Map<number, Pending>();

  constructor(private readonly host: CallHost) {}

  /** The earliest local deadline, or `undefined` when no call has one. */
  pollTimeout(): number | undefined {
    return earliestDeadline(this.pending.values());
  }

  /** Cancels, with DEADLINE_EXCEEDED, every call whose local deadline has passed. */
  expire(now: number): void {
    for (const call of this.pending.values()) {
      if (call.deadlineAt !== undefined && now >= call.deadlineAt) {
        this.cancel(call, StatusCode.DEADLINE_EXCEEDED, "the call's deadline passed");
      }
    }
  }

  /**
   * Sends NOTIFY on stream 0 for `signature.method` with `args` (spec 9.1). Nothing answers it.
   *
   * @throws {@link StatusError} with `nx`, sending nothing: UNAVAILABLE once the session has ended,
   * UNIMPLEMENTED while `resume` is granted, since NOTIFY is sequenced then and this client does not
   * number frames yet, INVALID_ARGUMENT for a metadata name outside `[a-z0-9-]`, arguments of the
   * wrong count or type, or a NOTIFY that does not encode.
   */
  notify(signature: NotifySignature, args: readonly unknown[], options: NotifyOptions = {}): void {
    if (this.host.sequenced) {
      throw refusal(StatusCode.UNIMPLEMENTED, "NOTIFY needs seq while resume is granted; this client sends none");
    }
    const meta = metaOf(options.meta);
    if (typeof meta === "string") throw refusal(StatusCode.INVALID_ARGUMENT, meta);
    const data = this.encodeArgs(signature, args);
    if (data instanceof StatusError) throw data;
    const frame: Notify = {
      type: "NOTIFY",
      method: signature.method,
      ...(meta === undefined ? {} : { meta }),
      data,
    };
    if (this.host.ended) throw refusal(StatusCode.UNAVAILABLE, "the session has ended");
    try {
      this.host.send(CONTROL_STREAM, frame);
    } catch (error) {
      if (!(error instanceof EncodeError)) throw error;
      throw refusal(StatusCode.INVALID_ARGUMENT, `the NOTIFY does not encode: ${error.message}`, error);
    }
  }

  private encodeArgs(signature: NotifySignature, args: readonly unknown[]): Uint8Array | StatusError {
    if (args.length !== signature.params.length) {
      const count = signature.params.length;
      return refusal(StatusCode.INVALID_ARGUMENT, `${signature.method} takes ${count} arguments, not ${args.length}`);
    }
    try {
      return encodeData({ tuple: signature.params }, signature.types, args, this.host.codec);
    } catch (error) {
      if (!(error instanceof EncodeError)) throw error;
      return refusal(StatusCode.INVALID_ARGUMENT, `the arguments do not encode: ${error.message}`, error);
    }
  }

  /**
   * Calls `signature.method` with `args`. The promise resolves with the decoded return value and
   * rejects with a {@link StatusError}; `nx` is true when nothing was sent. It rejects with a
   * RangeError for a `deadline` that is not a positive number of milliseconds up to 2^53 - 1.
   * What application code throws while the call is set up (a getter of `args` or `options`, or a
   * method of `options.signal`) rejects the call; the CALL is withdrawn unsent, or cancelled when
   * that code already made it leave. Code that already ended the call there (an abort, a closed
   * session) leaves it with that outcome instead.
   */
  call(signature: CallSignature, args: readonly unknown[], options: CallOptions = {}): Promise<unknown> {
    const start = this.host.now();
    return new Promise((resolve, reject) => {
      const answer: Answer = { kind: "result", returns: signature.returns, resolve, reject };
      const refused = this.start(signature, args, options, UNARY, start, answer, undefined);
      if (refused !== undefined) reject(refused);
    });
  }

  /**
   * Calls server-stream method `signature.method` with `args`, lazily: the CALL is set up and sent
   * on the first `next()` of the returned iterable, which yields the decoded items and grants each
   * one's bytes back with CREDIT once it is taken (spec 6.4). The refusals and failures are those of
   * {@link call}, each rejecting the pending or next `next()`: a refusal at the first `next()` with
   * `nx`, an ERROR after the items before it, a cancel, the deadline and the session's end at once.
   * The first `next()` also refuses with FAILED_PRECONDITION when WELCOME did not grant `streams`,
   * sending nothing, as a CALL of this shape would end the session (spec 7.10).
   * What application code throws while the first `next()` sets the call up (a getter of `args` or
   * `options`, or a method of `options.signal`) rejects that `next()`; the CALL is withdrawn unsent,
   * or cancelled when that code already made it leave. Code that already ended the call there (an
   * abort, a closed session) leaves it with that outcome instead. An ITEM that does not decode
   * rejects with INTERNAL and sends CANCEL (spec 8.10). Leaving the loop (`break`, `return`, a
   * throw in its body) or calling `return()` or `throw()` sends CANCEL while the call is open. The
   * iterable is single use: every `[Symbol.asyncIterator]()` returns the same iterator.
   */
  serverStream(
    signature: ServerStreamSignature,
    args: readonly unknown[],
    options: CallOptions = {},
  ): AsyncIterable<unknown> {
    return this.lazily(signature, args, options, SERVER_STREAM, undefined);
  }

  /**
   * The lazy iterable of a call whose answer is a stream of items: server streams, and bidirectional
   * streams, which also pass `flowOf` to make the {@link Outflow} of their items. Nothing is set up
   * until the first `next()`, which records the call, sends its CALL and starts that {@link Outflow}
   * once the CALL has left.
   */
  private lazily(
    signature: ServerStreamSignature | BidiStreamSignature,
    args: readonly unknown[],
    options: CallOptions,
    shape: bigint,
    flowOf: ((entryOf: () => Pending | undefined) => Outflow | StatusError) | undefined,
  ): AsyncIterable<unknown> {
    const host = this.host;
    let entry: Pending | undefined;
    let begun = false;
    let stopped = false;
    const stop = () => {
      stopped = true;
      if (entry !== undefined) this.cancel(entry, StatusCode.CANCELLED, "the stream's reader stopped");
    };
    const inflow = new Inflow(
      {
        get codec() {
          return host.codec;
        },
        get dataLimits() {
          return host.dataLimits;
        },
        drains: false,
        grant: (bytes) => {
          if (entry === undefined || entry.settled || host.ended) return;
          host.send(entry.stream, { type: "CREDIT", credit: BigInt(bytes) });
        },
        undecodable: (cause) => this.undecodable(entry as Pending, cause),
        trailers: (meta) => entry?.onTrailers?.(meta),
        stop,
      },
      signature.yields,
      signature.types,
    );
    const flow = flowOf === undefined ? undefined : () => flowOf(() => entry);
    const begin = () => {
      begun = true;
      const answer: Answer = { kind: "items", inflow };
      try {
        const refused = this.start(signature, args, options, shape, host.now(), answer, flow, (opened) => {
          entry = opened;
        });
        if (refused !== undefined) inflow.fail(refused);
        else if (stopped) stop();
      } catch (error) {
        inflow.fail(error);
      }
      host.flush();
    };
    const iterator: AsyncIterableIterator<unknown> = {
      [Symbol.asyncIterator]: () => iterator,
      next: () => {
        if (!begun) begin();
        return inflow.next();
      },
      return: () => {
        begun = true;
        return inflow.return();
      },
      throw: (error: unknown) => {
        begun = true;
        return inflow.throw(error);
      },
    };
    return iterator;
  }

  /**
   * Calls bidirectional-stream method `signature.method` with `args` (spec 8.1, shape 3), lazily: the
   * CALL is set up and sent on the first `next()` of the returned iterable, as {@link serverStream}
   * does, and then each value `items` yields goes out as an ITEM as {@link clientStream} sends them.
   * The refusals, failures and the iterable's behaviour are those of both. The callee's END ends the
   * iterable, and not the call: the call keeps its stream and its `max_calls` place until the
   * request half ends too, with the END sent once `items` is done, or until a cancel, the deadline,
   * an ERROR or the session's end. A cancel after the callee's END frees the place at once, and
   * leaving the loop then cancels too. A failure here after the callee's END (a cancel, the
   * deadline, the producer's failure, the session's end) comes after the items the callee sent, in
   * place of its END, but only until the reader has taken that END. A failure of the request half
   * after that is reported nowhere: the reader is done, and the producer sees only its `return()`.
   * What `onTrailers` throws at the callee's END rejects that pull and cancels the call as leaving
   * the loop does.
   * A request iterable that never ends keeps the call open after the callee's END.
   */
  bidiStream(
    signature: BidiStreamSignature,
    args: readonly unknown[],
    items: AsyncIterable<unknown> | Iterable<unknown>,
    options: CallOptions = {},
  ): AsyncIterable<unknown> {
    return this.lazily(signature, args, options, BIDI_STREAM, (entryOf) => this.flowOf(signature, items, entryOf));
  }

  /**
   * Calls client-stream method `signature.method` with `args` (spec 8.1, shape 2), sending the CALL
   * at once and then each value `items` yields as an ITEM, one at a time: the next value is pulled
   * only once the ITEM before it has left, and an ITEM above the call's send credit waits for the
   * server's CREDIT (spec 6.4). END follows the last value. The promise resolves with the decoded
   * RESULT and rejects as {@link call} does, and with FAILED_PRECONDITION and `nx` when WELCOME did
   * not grant `streams`, and INVALID_ARGUMENT and `nx` when `items` is neither an async iterable
   * nor an iterable. `items`' iterator is taken once, after the refusals that precede the CALL;
   * a refusal after it (code its getter ran closed the session or took the last `max_calls`
   * place, or the CALL does not encode) calls its `return()`.
   * A value that does not encode, or whose ITEM is above the server's `max_frame`, is thrown into
   * the iterator through its `throw()` as a {@link StatusError} with no `nx` (INVALID_ARGUMENT, or
   * RESOURCE_EXHAUSTED), and the call goes on when it catches the error and yields again. An
   * iterator with no `throw()` (an array's), one whose `throw()` rejects, and a `next()` that
   * rejects each end the call with CANCEL and reject it with CANCELLED, the cause being the
   * producer's error, or the refusal when it had no `throw()`. An abort, the deadline, a RESULT or
   * an ERROR, and the session's end stop the producer: nothing more is pulled or sent, and the
   * iterator's `return()` is called, not awaited.
   */
  clientStream(
    signature: ClientStreamSignature,
    args: readonly unknown[],
    items: AsyncIterable<unknown> | Iterable<unknown>,
    options: CallOptions = {},
  ): Promise<unknown> {
    const start = this.host.now();
    return new Promise((resolve, reject) => {
      let entry: Pending | undefined;
      const answer: Answer = { kind: "result", returns: signature.returns, resolve, reject };
      const flow = () => this.flowOf(signature, items, () => entry);
      const refused = this.start(signature, args, options, CLIENT_STREAM, start, answer, flow, (opened) => {
        entry = opened;
      });
      if (refused !== undefined) reject(refused);
    });
  }

  /** The {@link Outflow} for `items`, or why they are refused. */
  private flowOf(
    signature: ClientStreamSignature | BidiStreamSignature,
    items: AsyncIterable<unknown> | Iterable<unknown>,
    entryOf: () => Pending | undefined,
  ): Outflow | StatusError {
    const iterator = iteratorOf(items);
    if (iterator === undefined) {
      return refusal(StatusCode.INVALID_ARGUMENT, "the items are neither an async iterable nor an iterable");
    }
    return new Outflow(this.outflowHost(entryOf), iterator, signature.accepts, signature.types);
  }

  private outflowHost(entryOf: () => Pending | undefined): OutflowHost {
    const host = this.host;
    const stream = () => (entryOf() as Pending).stream;
    return {
      get codec() {
        return host.codec;
      },
      item: (data) => host.send(stream(), { type: "ITEM", data }),
      end: () => {
        host.send(stream(), { type: "END" });
        const call = entryOf();
        if (call?.responded) {
          call.settled = true;
          this.finish(call);
          this.forget(call);
        }
      },
      sendWindow: () => host.sendWindow(stream()),
      defer: (task) => host.defer(task),
      fail: (cause) => {
        const call = entryOf();
        if (call !== undefined) this.cancel(call, StatusCode.CANCELLED, "the request stream's producer failed", cause);
      },
    };
  }

  /**
   * Sets up a call of `shape` started at `start` and records it with `answer`, handing its entry to
   * `opened` before its CALL can leave; or returns why it was refused, sending nothing. What the
   * signal's `addEventListener` throws is rethrown after the call is withdrawn or cancelled, unless
   * that code already ended the call (an abort, a closed session): the call keeps that outcome.
   */
  private start(
    signature: Signature,
    args: readonly unknown[],
    options: CallOptions,
    shape: bigint,
    start: number,
    answer: Answer,
    flowOf: (() => Outflow | StatusError) | undefined,
    opened?: (entry: Pending) => void,
  ): StatusError | RangeError | undefined {
    const { signal, deadline, meta: metaInput, onTrailers } = options;
    if (signal?.aborted) return refusal(StatusCode.CANCELLED, "the call was cancelled before it was sent");
    if (deadline !== undefined && !(deadline > 0 && deadline <= Number.MAX_SAFE_INTEGER)) {
      return new RangeError(`deadline ${deadline} is not a positive number of milliseconds up to 2^53 - 1`);
    }
    const meta = metaOf(metaInput);
    if (typeof meta === "string") return refusal(StatusCode.INVALID_ARGUMENT, meta);
    const data = this.encodeArgs(signature, args);
    if (data instanceof StatusError) return data;
    const closed = this.unopenable(shape);
    if (closed !== undefined) return closed;
    const outflow = flowOf?.();
    if (outflow instanceof StatusError) return outflow;
    if (outflow !== undefined) {
      const late = this.unopenable(shape);
      if (late !== undefined) {
        outflow.stop();
        return late;
      }
    }
    const millis = deadline === undefined ? undefined : Math.ceil(deadline);
    const frame: Call = {
      type: "CALL",
      method: signature.method,
      shape,
      ...(millis === undefined ? {} : { deadline: BigInt(millis) }),
      ...(meta === undefined ? {} : { meta }),
      data,
    };
    let stream: StreamHandle;
    try {
      stream = this.host.open(frame);
    } catch (error) {
      outflow?.stop();
      if (!(error instanceof EncodeError)) throw error;
      return refusal(StatusCode.INVALID_ARGUMENT, `the CALL does not encode: ${error.message}`, error);
    }
    const entry: Pending = {
      stream,
      signature,
      answer,
      outflow,
      onTrailers,
      signal,
      onAbort: () => this.cancel(entry, StatusCode.CANCELLED, "the call was cancelled"),
      deadlineAt: frame.deadline === undefined ? undefined : deadlineAt(start, frame.deadline),
      settled: false,
      responded: false,
    };
    this.pending.set(stream, entry);
    opened?.(entry);
    try {
      signal?.addEventListener("abort", entry.onAbort, { once: true });
      if (signal?.aborted) entry.onAbort();
    } catch (error) {
      if (entry.settled) return undefined;
      this.finish(entry);
      this.abandon(entry);
      throw error;
    }
    return undefined;
  }

  /**
   * Why a call of `shape` cannot open now, sending nothing: the session ended, WELCOME did not grant
   * `streams` to a stream, or `max_calls` calls are open. Asked again after the application's code
   * that takes a request stream's iterator, which may close the session or start a call.
   */
  private unopenable(shape: bigint): StatusError | undefined {
    if (this.host.ended) return refusal(StatusCode.UNAVAILABLE, "the session has ended");
    if (shape !== UNARY && !this.host.streams) {
      return refusal(StatusCode.FAILED_PRECONDITION, 'WELCOME did not grant streams; connect with caps ["streams"]');
    }
    if (BigInt(this.pending.size) >= this.host.maxCalls) {
      return refusal(StatusCode.RESOURCE_EXHAUSTED, `${this.pending.size} calls are open, the server's max_calls`);
    }
    return undefined;
  }

  /**
   * Indexes the call on `stream` by its ID, once its CALL has left. A stream that holds no call is
   * ignored.
   */
  opened(stream: StreamHandle): void {
    const call = this.pending.get(stream);
    if (call === undefined || stream.id === undefined) return;
    this.streams.set(stream.id, call);
    call.outflow?.start();
  }

  /** The ITEM on stream `stream` has left the session: its call may pull the next value. */
  left(stream: number): void {
    this.streams.get(stream)?.outflow?.left();
  }

  /**
   * Hands a frame received on open client call stream `stream` to its call. The session has
   * already admitted it as a frame a callee sends there (spec 5.6, 6.1), so a stream that holds no
   * call is ignored. ITEM and END go to a server stream, RESULT to a unary call, and the other way
   * round they break the protocol (spec 6.3), unless the call was cancelled. CREDIT is ignored: the
   * client sends no ITEM on these calls.
   */
  receive(stream: number, frame: Frame): Delivery {
    const call = this.streams.get(stream);
    if (call === undefined) return "ignored";
    const { answer } = call;
    if (frame.type === "END" && answer.kind === "items" && call.outflow?.open === true) {
      call.responded = true;
      answer.inflow.end(frame.meta);
      return "handled";
    }
    const terminal =
      frame.type === "ERROR" ||
      (frame.type === "RESULT" && answer.kind === "result") ||
      (frame.type === "END" && answer.kind === "items");
    if (terminal) {
      this.forget(call);
      this.finish(call);
      if (!call.settled) this.completed(call, frame);
      return "handled";
    }
    if (frame.type === "CREDIT") {
      if (call.outflow === undefined) return "ignored";
      call.outflow.credited();
      return "handled";
    }
    if (frame.type === "ITEM" && answer.kind === "items") {
      if (call.settled) return "ignored";
      answer.inflow.item(frame.data);
      return "handled";
    }
    return call.settled ? "ignored" : "protocol_error";
  }

  /**
   * Rejects every open call with UNAVAILABLE: the session ended, so their outcome is unknown. A call
   * whose CALL the session dropped before it left, so whose stream has no ID, rejects with `nx`.
   */
  end(): void {
    for (const call of this.pending.values()) {
      this.finish(call);
      if (call.settled) continue;
      this.settle(
        call,
        call.stream.id === undefined
          ? refusal(StatusCode.UNAVAILABLE, "the session ended before the CALL was sent")
          : new StatusError(StatusCode.UNAVAILABLE, "the session ended"),
      );
    }
    this.pending.clear();
    this.streams.clear();
  }

  private cancel(call: Pending, code: StatusCode, message: string, cause?: unknown): void {
    this.finish(call);
    if (call.settled) return;
    const unsent = this.abandon(call);
    this.settle(
      call,
      unsent ? refusal(code, `${message} before the CALL was sent`, cause) : new StatusError(code, message, { cause }),
    );
  }

  /**
   * Stops `call` on the wire and marks it settled, without an outcome: it withdraws the CALL while it
   * is unsent, which frees the `max_calls` place at once, and otherwise sends CANCEL while the session
   * lasts, freeing the place at once when the callee already sent END, since nothing more comes for
   * it. Returns whether nothing was sent.
   */
  private abandon(call: Pending): boolean {
    call.settled = true;
    if (call.stream.id === undefined) {
      this.host.withdraw(call.stream);
      this.pending.delete(call.stream);
      return true;
    }
    if (!this.host.ended) this.host.send(call.stream, { type: "CANCEL" });
    if (call.responded) this.forget(call);
    return false;
  }

  private forget(call: Pending): void {
    this.pending.delete(call.stream);
    if (call.stream.id !== undefined) this.streams.delete(call.stream.id);
  }

  /**
   * Settles `call` with its terminal frame: ERROR, the RESULT of a unary call or a client stream, or
   * the END of a server or bidirectional stream.
   */
  private completed(call: Pending, frame: CallError | CallResult | End): void {
    const { answer } = call;
    if (frame.type === "ERROR") {
      call.settled = true;
      return failAfterItems(answer, outgoingFailure(this.failureOf(call, frame)));
    }
    let value: unknown;
    if (frame.type === "RESULT" && answer.kind === "result") {
      try {
        value = decodeData(answer.returns, call.signature.types, frame.data, this.host.codec, this.host.dataLimits);
      } catch (error) {
        if (!(error instanceof DataError)) throw error;
        return this.settle(call, internal("the RESULT does not decode", error));
      }
    }
    call.settled = true;
    if (answer.kind === "items") return answer.inflow.end(frame.meta);
    try {
      if (frame.meta !== undefined) call.onTrailers?.(frame.meta);
    } catch (error) {
      return answer.reject(error);
    }
    answer.resolve(value);
  }

  /**
   * Ends `call` on an ITEM that did not decode for `cause`, sending CANCEL while it is open, and
   * returns the INTERNAL failure its reader gets (spec 8.10).
   */
  private undecodable(call: Pending, cause: DataError): StatusError {
    this.finish(call);
    if (!call.settled) this.abandon(call);
    return outgoingFailure(internal("an ITEM does not decode", cause));
  }

  /** The failure the server's ERROR on `call` stands for: INTERNAL when its detail is not the declared one. */
  private failureOf(call: Pending, frame: CallError): StatusError {
    const { signature } = call;
    let detail: unknown;
    if (frame.data.length !== 0) {
      if (signature.error === undefined) {
        return internal("the ERROR has a detail, but the method declares no error type");
      }
      try {
        detail = decodeData(signature.error, signature.types, frame.data, this.host.codec, this.host.dataLimits);
      } catch (error) {
        if (!(error instanceof DataError)) throw error;
        return internal("the ERROR detail does not decode", error);
      }
    }
    const fields = { detail, nx: frame.nx ?? false, meta: frame.meta };
    return new StatusError(statusCodeFromWire(frame.code), frame.msg, fields);
  }

  /**
   * Stops `call`'s producer and local deadline and removes its abort listener. What the signal's
   * `removeEventListener` throws is ignored, so the ending that called this goes on; the listener
   * then stays, and an abort after it finds the call settled and does nothing.
   */
  private finish(call: Pending): void {
    call.outflow?.stop();
    call.deadlineAt = undefined;
    try {
      call.signal?.removeEventListener("abort", call.onAbort);
    } catch {
      return;
    }
  }

  /**
   * Fails `call` here and now with `error`: a stream drops the items it still holds, unless its
   * callee already sent END, whose place the failure takes after those items.
   */
  private settle(call: Pending, error: StatusError): void {
    call.settled = true;
    const failure = outgoingFailure(error);
    const { answer } = call;
    if (call.responded) failAfterItems(answer, failure);
    else if (answer.kind === "result") answer.reject(failure);
    else answer.inflow.fail(failure);
  }
}

/**
 * Rejects `answer` with `failure`, for a server stream after the items it already holds, as the
 * server's ERROR does.
 */
function failAfterItems(answer: Answer, failure: unknown): void {
  if (answer.kind === "result") answer.reject(failure);
  else answer.inflow.error(failure);
}

function internal(message: string, cause?: DataError): StatusError {
  return new StatusError(StatusCode.INTERNAL, message, { cause });
}

/** A refused metadata name as message text: quoted text, or the type of anything else. */
function nameText(name: unknown): string {
  return typeof name === "string" ? JSON.stringify(name) : `of type ${typeof name}`;
}

/** A call or notification refused before anything was sent: `nx` is true. */
function refusal(code: StatusCode, message: string, cause?: unknown): StatusError {
  return outgoingFailure(new StatusError(code, message, { nx: true, cause }));
}

/** `input` as a {@link Meta}, `undefined` when absent, or why it is not metadata. */
function metaOf(input: MetaInput | undefined): Meta | undefined | string {
  if (input === undefined) return undefined;
  const entries = isMap(input) ? [...input.entries()] : Object.entries(input);
  for (const [name, value] of entries) {
    if (!isMetaName(name)) return `metadata name ${nameText(name)} is not [a-z0-9-] text`;
    if (typeof value !== "string" && !isBytes(value)) {
      return `metadata ${JSON.stringify(name)} is neither text nor bytes`;
    }
  }
  return new Map(entries);
}
