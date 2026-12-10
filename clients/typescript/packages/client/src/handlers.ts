import type {
  BidiStreamSignature,
  CallSignature,
  ClientStreamSignature,
  NotifySignature,
  ServerStreamSignature,
} from "./calls.js";
import { MAX_NAME_BYTES, NAME } from "./data.js";
import type { Meta } from "./frames.js";

/** What a client-method handler learns about the call it answers (spec 8.8). */
export interface CallContext {
  /** Aborts when the server cancels the call or its deadline passes (spec 8.5, 8.6), or the session ends. */
  readonly signal: AbortSignal;
  /** The CALL's metadata (spec 8.7). */
  readonly meta: Meta | undefined;
  /**
   * Milliseconds left before the CALL's deadline when the handler started, or `undefined` without one.
   * The deadline is placed at the clock on receipt, rounded up to a whole millisecond, plus the CALL's
   * `deadline`, so it is never early and at most 1 ms late. A deadline too large to be exact once added
   * (past Number.MAX_SAFE_INTEGER ms) counts as none: it is `undefined` here and never ends the call.
   */
  readonly deadline: number | undefined;
}

/** What a notification handler learns about the NOTIFY it handles (spec 9.1). */
export interface NotifyContext {
  /** The NOTIFY's metadata (spec 8.7). */
  readonly meta: Meta | undefined;
}

/**
 * Answers a server call: the arguments decoded in contract order, and the value to return, or a
 * promise of it. For a result of type `unit`, or an alias of unit, returning nothing (or a promise
 * of nothing) answers RESULT null. A thrown {@link StatusError} is sent with its message, metadata
 * and detail (in the method's error type), never with `nx`, and with INTERNAL in place of a code an
 * ERROR may not carry. One whose detail has no error type or does not encode, or whose metadata
 * does not encode, and anything else thrown, is the generic INTERNAL, logged with the method and
 * the error class. So is a StatusError this client built for a call or notification the handler
 * made (an ERROR the server sent, a refusal before sending, a cancel, a deadline, the session's
 * end) and let through: to pass its code on, throw a new StatusError. With
 * `discloseInternalErrors`, such an error's message is sent as the INTERNAL text, as any unexpected
 * exception's, never its metadata or detail.
 */
export type CallHandler = (args: readonly unknown[], context: CallContext) => unknown;

/** Handles a notification from the server; what it returns, or the promise it returns, is awaited and dropped. */
export type NotifyHandler = (args: readonly unknown[], context: NotifyContext) => unknown;

/**
 * Answers a server call of a server-stream method (shape 1): the arguments decoded in contract
 * order, and the values to send, which it returns synchronously as an iterable, async or not (an
 * `async function*` covers asynchronous set-up). A promise, or any value that is not iterable,
 * answers INTERNAL, logged. Each value is encoded as the method's `yields` type and sent as an ITEM
 * once the one before it has left; END follows the last. A value that does not encode, or whose
 * frame is above the server's `max_frame`, is thrown into the iterator as a {@link StatusError},
 * which the generator may catch to go on; an array, or an iterator with no `throw()`, ends the call
 * with INTERNAL instead, and so does a generator that lets the refusal through. What the iterator
 * throws answers as {@link CallHandler} does, after the ITEMs already sent. The CALL's `deadline`
 * covers the whole call.
 */
export type ServerStreamHandler = (
  args: readonly unknown[],
  context: CallContext,
) => AsyncIterable<unknown> | Iterable<unknown>;

/**
 * Answers a server call of a client-stream method (shape 2): the arguments decoded in contract
 * order, then `items`, the caller's ITEMs decoded, and the value to return, or a promise of it,
 * as {@link CallHandler} does. `items` is single use. Taking an item grants its bytes back with
 * CREDIT (spec 6.4), and the caller's END makes it `done`. A handler that stops reading before END
 * (`break`, `return`, a throw in the loop body, `items.return()` or `items.throw()`) is not
 * cancelled: every item not taken, and each one that arrives later, is granted back undecoded,
 * one CREDIT for the items of each message (spec 6.3), and it still answers when it settles. An
 * ITEM that does not decode rejects the pull with a {@link StatusError}, aborts the signal and
 * answers INVALID_ARGUMENT, without `nx`, at once, whatever the handler does next (spec 8.10); the
 * call keeps its `max_calls` place until the handler settles, and what it returns is dropped. A
 * handler that resolves before END answers at once, and the caller's later frames are ignored
 * (spec 6.3). The CALL's `deadline` covers the whole call.
 */
export type ClientStreamHandler = (
  args: readonly unknown[],
  items: AsyncIterable<unknown>,
  context: CallContext,
) => unknown;

/**
 * Answers a server call of a bidirectional method (shape 3): the arguments decoded in contract
 * order, `items` as {@link ClientStreamHandler} gets it, and the values to send, which it returns
 * synchronously as {@link ServerStreamHandler} does. The two directions are independent. When the
 * returned iterable ends the handler's END is sent, the items it has not taken are granted back in
 * one CREDIT and the later ITEMs of each message in one more, undecoded, and the call keeps its
 * `max_calls` place until the caller's END or CANCEL (spec 6.3), or until its `deadline`, which
 * covers the whole call, passes: nothing is sent then, and the call is forgotten. An ERROR before
 * the caller's END completes the call, and the caller's later frames are ignored.
 */
export type BidiStreamHandler = (
  args: readonly unknown[],
  items: AsyncIterable<unknown>,
  context: CallContext,
) => AsyncIterable<unknown> | Iterable<unknown>;

/** One registered client method. */
export type ClientMethod =
  | { readonly kind: "call"; readonly signature: CallSignature; readonly run: CallHandler }
  | { readonly kind: "notify"; readonly signature: NotifySignature; readonly run: NotifyHandler }
  | { readonly kind: "serverStream"; readonly signature: ServerStreamSignature; readonly run: ServerStreamHandler }
  | { readonly kind: "clientStream"; readonly signature: ClientStreamSignature; readonly run: ClientStreamHandler }
  | { readonly kind: "bidiStream"; readonly signature: BidiStreamSignature; readonly run: BidiStreamHandler };

/** Whether `method` answers a call of a streaming shape (1 to 3), which HELLO needs `streams` for (spec 7.10). */
export function isStreamingMethod(method: ClientMethod): boolean {
  return method.kind !== "call" && method.kind !== "notify";
}

/**
 * The client methods this client answers (spec 8.8, 9.1), keyed by their full `service/method`
 * path. Generated code registers each method with a closure that turns the argument array into the
 * application's typed call; pass the registry to {@link connect} as `handlers`.
 */
export class Handlers {
  private readonly registered = new Map<string, ClientMethod>();

  /** How many methods are registered. */
  get size(): number {
    return this.registered.size;
  }

  /**
   * Registers `run` for server calls of `signature.method`.
   *
   * @throws RangeError for a method that is not a `service/method` path of names of at most 255
   * bytes (spec 8.1, 12.2), and Error for a path that already has a handler.
   */
  call(signature: CallSignature, run: CallHandler): this {
    return this.add({ kind: "call", signature, run });
  }

  /**
   * Registers `run` for notifications of `signature.method`.
   *
   * @throws RangeError for a method that is not a `service/method` path of names of at most 255
   * bytes (spec 8.1, 12.2), and Error for a path that already has a handler.
   */
  notify(signature: NotifySignature, run: NotifyHandler): this {
    return this.add({ kind: "notify", signature, run });
  }

  /**
   * Registers `run` for server calls of shape 1 of `signature.method`.
   *
   * @throws RangeError for a method that is not a `service/method` path of names of at most 255
   * bytes (spec 8.1, 12.2), and Error for a path that already has a handler.
   */
  serverStream(signature: ServerStreamSignature, run: ServerStreamHandler): this {
    return this.add({ kind: "serverStream", signature, run });
  }

  /**
   * Registers `run` for server calls of shape 2 of `signature.method`.
   *
   * @throws RangeError for a method that is not a `service/method` path of names of at most 255
   * bytes (spec 8.1, 12.2), and Error for a path that already has a handler.
   */
  clientStream(signature: ClientStreamSignature, run: ClientStreamHandler): this {
    return this.add({ kind: "clientStream", signature, run });
  }

  /**
   * Registers `run` for server calls of shape 3 of `signature.method`.
   *
   * @throws RangeError for a method that is not a `service/method` path of names of at most 255
   * bytes (spec 8.1, 12.2), and Error for a path that already has a handler.
   */
  bidiStream(signature: BidiStreamSignature, run: BidiStreamHandler): this {
    return this.add({ kind: "bidiStream", signature, run });
  }

  /** @internal A copy of the registered methods, taken when a connection starts. */
  methods(): ReadonlyMap<string, ClientMethod> {
    return new Map(this.registered);
  }

  private add(method: ClientMethod): this {
    const path = method.signature.method;
    if (!isMethodPath(path)) throw new RangeError(`${JSON.stringify(path)} is not a service/method path`);
    if (this.registered.has(path)) throw new Error(`${path} already has a handler`);
    this.registered.set(path, method);
    return this;
  }
}

/**
 * The method registered for `path`, checked against spec 8.1's grammar first, so a peer-chosen
 * name never reaches anything but the registered entries.
 */
export function findMethod(methods: ReadonlyMap<string, ClientMethod>, path: string): ClientMethod | undefined {
  return isMethodPath(path) ? methods.get(path) : undefined;
}

/** Whether `path` is `service/method` of two names of at most 255 bytes each (spec 8.1, 12.2). */
export function isMethodPath(path: string): boolean {
  const parts = path.split("/");
  return parts.length === 2 && parts.every((part) => part.length <= MAX_NAME_BYTES && NAME.test(part));
}
