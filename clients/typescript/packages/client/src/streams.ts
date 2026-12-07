import { type Codec, decodeData } from "./data.js";
import { DataError, StatusError } from "./errors.js";
import { Fifo } from "./fifo.js";
import type { Meta } from "./frames.js";
import type { ContractType, Types } from "./types.js";

/** The bytes an {@link ItemQueue} starts with, before its first item makes it grow. */
const INITIAL_BYTES = 256;

/** The item lengths an {@link ItemQueue} starts with room for. */
const INITIAL_ITEMS = 16;

/**
 * Data sections waiting in arrival order, packed: one byte buffer that holds them back to back and
 * one 32-bit length per item, so a one-byte item costs 5 bytes. A queue of one copied `Uint8Array`
 * per item costs about 234 bytes for each one-byte item (node 24, measured for #94), and a peer
 * may send over a million of them within one stream's starting credit.
 */
export class ItemQueue {
  private bytes = new Uint8Array(INITIAL_BYTES);
  private lengths = new Uint32Array(INITIAL_ITEMS);
  private start = 0;
  private end = 0;
  private first = 0;
  private count = 0;

  /** How many items wait. */
  get length(): number {
    return this.count;
  }

  /** Adds a copy of `data` at the back. */
  push(data: Uint8Array): void {
    if (this.first + this.count === this.lengths.length) this.roomForLength();
    this.lengths[this.first + this.count] = data.length;
    this.count++;
    if (this.end + data.length > this.bytes.length) this.roomForBytes(data.length);
    this.bytes.set(data, this.end);
    this.end += data.length;
  }

  /**
   * Takes the front item, or `undefined` when none waits. The item is a view into the queue's own
   * buffer, valid until the next {@link push}: read it before then.
   */
  shift(): Uint8Array | undefined {
    if (this.count === 0) return undefined;
    const length = this.lengths[this.first] as number;
    const item = this.bytes.subarray(this.start, this.start + length);
    this.start += length;
    this.first++;
    this.count--;
    if (this.count === 0) this.start = this.end = this.first = 0;
    return item;
  }

  /** Drops every item that waits. */
  clear(): void {
    this.start = this.end = this.first = this.count = 0;
  }

  /** Moves the waiting lengths to the front, into a buffer twice as long unless half of it was taken. */
  private roomForLength(): void {
    const { lengths, first, count } = this;
    if (first * 2 >= lengths.length) lengths.copyWithin(0, first, first + count);
    else (this.lengths = new Uint32Array(lengths.length * 2)).set(lengths.subarray(first, first + count));
    this.first = 0;
  }

  /**
   * Moves the waiting bytes to the front, in place when they and `extra` more fill at most half of
   * the buffer, else into one twice as long, or as long as they need.
   */
  private roomForBytes(extra: number): void {
    const { bytes, start, end } = this;
    const needed = end - start + extra;
    if (needed * 2 <= bytes.length) bytes.copyWithin(0, start, end);
    else (this.bytes = new Uint8Array(Math.max(needed, bytes.length * 2))).set(bytes.subarray(start, end));
    this.start = 0;
    this.end = end - start;
  }
}

/** What an {@link Inflow} needs from the call it reads. */
export interface InflowHost {
  /** The codec WELCOME chose. */
  readonly codec: Codec;
  /**
   * The application took an item whose data section held `bytes` bytes: the owner grants them back
   * with CREDIT while the stream is open (spec 6.4). Never called with 0.
   */
  grant(bytes: number): void;
  /**
   * An item did not decode, `cause` says why: the owner ends the call, sending CANCEL while it is
   * open, and returns the failure the pull rejects with (spec 8.10).
   */
  undecodable(cause: DataError): unknown;
  /**
   * The application reached the END that carried `meta` as trailers, after the items before it: the
   * owner hands them on. What it throws rejects that pull instead of `done`.
   */
  trailers(meta: Meta): void;
  /** The application stopped reading before the stream ended: the owner cancels the call. */
  stop(): void;
}

/** How an {@link Inflow} ends once its items are taken: END, a failure, or an empty ITEM. */
type StreamEnd =
  | { readonly kind: "end"; readonly meta: Meta | undefined }
  | { readonly kind: "failed"; readonly failure: unknown }
  | { readonly kind: "empty" };

interface Waiter {
  readonly resolve: (result: IteratorResult<unknown>) => void;
  readonly reject: (error: unknown) => void;
}

const DONE: IteratorResult<unknown> = Object.freeze({ done: true, value: undefined });

/**
 * The items of a stream toward this client, read by the application as an async iterator. Each
 * ITEM's data section is copied out of its message and waits in an {@link ItemQueue} until the
 * application pulls it; it is decoded only then, so a failure comes in order, after the good items
 * before it, and its bytes are granted back through {@link InflowHost.grant} only once it decoded
 * (spec 6.4). END, an ERROR's failure and an empty ITEM, which no type encodes to (spec 12.3), come
 * after the items before them; a local failure (a cancel, a deadline, the session's end) comes at
 * once and drops the items still waiting.
 */
export class Inflow implements AsyncIterator<unknown> {
  private readonly queue = new ItemQueue();
  private readonly waiters = new Fifo<Waiter>();
  private ending: StreamEnd | undefined;
  private closed = false;

  constructor(
    private readonly host: InflowHost,
    private readonly type: ContractType,
    private readonly types: Types,
  ) {}

  /** An ITEM arrived with `data`. Nothing is taken after END, a failure or an empty ITEM. */
  item(data: Uint8Array): void {
    if (this.closed || this.ending !== undefined) return;
    if (data.length === 0) this.ending = { kind: "empty" };
    else this.queue.push(data);
    this.serve();
  }

  /**
   * END arrived, with `meta` as trailers when it has any: the application gets `done`, and the host
   * the trailers, once it has taken the items before it.
   */
  end(meta?: Meta): void {
    this.endWith({ kind: "end", meta });
  }

  /** The call failed after its items, as an ERROR does: the application gets `failure` after them. */
  error(failure: unknown): void {
    this.endWith({ kind: "failed", failure });
  }

  /** The call failed here and now: the items still waiting are dropped and the application gets `failure`. */
  fail(failure: unknown): void {
    if (this.closed) return;
    this.queue.clear();
    this.ending = { kind: "failed", failure };
    this.serve();
  }

  /** The next item, `done` after END, or a rejection with the call's failure. */
  next(): Promise<IteratorResult<unknown>> {
    if (this.closed) return Promise.resolve(DONE);
    const pending = new Promise<IteratorResult<unknown>>((resolve, reject) => this.waiters.push({ resolve, reject }));
    this.serve();
    return pending;
  }

  /**
   * Stops reading: cancels the call unless END or a failure already ended it, and ends every waiting
   * {@link next}.
   */
  return(): Promise<IteratorResult<unknown>> {
    this.close();
    return Promise.resolve(DONE);
  }

  /** Stops reading as {@link return} does, and rejects with `error`. */
  throw(error: unknown): Promise<IteratorResult<unknown>> {
    this.close();
    return Promise.reject(error);
  }

  private endWith(ending: StreamEnd): void {
    if (this.closed || this.ending !== undefined) return;
    this.ending = ending;
    this.serve();
  }

  private close(): void {
    if (this.closed) return;
    const open = this.ending === undefined || this.ending.kind === "empty";
    this.finish();
    if (open) this.host.stop();
  }

  private finish(): void {
    this.closed = true;
    this.queue.clear();
    for (let waiter = this.waiters.shift(); waiter !== undefined; waiter = this.waiters.shift()) waiter.resolve(DONE);
  }

  private serve(): void {
    while (this.waiters.length !== 0) {
      const data = this.queue.shift();
      if (data !== undefined) this.take(this.waiters.shift() as Waiter, data);
      else if (this.ending !== undefined) this.settle(this.waiters.shift() as Waiter, this.ending);
      else return;
    }
  }

  private take(waiter: Waiter, data: Uint8Array): void {
    let value: unknown;
    try {
      value = decodeData(this.type, this.types, data, this.host.codec);
    } catch (error) {
      if (!(error instanceof DataError)) throw error;
      return this.refuse(waiter, error);
    }
    this.host.grant(data.length);
    waiter.resolve({ done: false, value });
  }

  private settle(waiter: Waiter, ending: StreamEnd): void {
    switch (ending.kind) {
      case "end":
        this.finish();
        try {
          if (ending.meta !== undefined) this.host.trailers(ending.meta);
        } catch (error) {
          return waiter.reject(error);
        }
        return waiter.resolve(DONE);
      case "failed":
        this.finish();
        return waiter.reject(ending.failure);
      case "empty":
        return this.refuse(waiter, new DataError(this.host.codec, "malformed", "an empty data section"));
    }
  }

  private refuse(waiter: Waiter, cause: DataError): void {
    const failure = this.host.undecodable(cause);
    this.finish();
    waiter.reject(failure);
  }
}

/**
 * `stream` with each {@link StatusError} its `next()` rejects with replaced by `map(error)`; any
 * other failure rejects unchanged. `return()` and `throw()` go straight to the stream's iterator,
 * unmapped, so leaving the loop while a `next()` waits stops the call at once, as the stream itself
 * does. The stream's iterator is taken once, here; `Connection.serverStream` sends nothing until the
 * first `next()`. The result is single use: its `[Symbol.asyncIterator]()` returns itself.
 */
export function mapFailures<T>(
  stream: AsyncIterable<T>,
  map: (error: StatusError) => StatusError,
): AsyncIterableIterator<T> {
  const inner = stream[Symbol.asyncIterator]();
  const rethrow = (error: unknown): never => {
    throw error instanceof StatusError ? map(error) : error;
  };
  const iterator: AsyncIterableIterator<T> = {
    [Symbol.asyncIterator]: () => iterator,
    next: () => inner.next().catch(rethrow),
    return: (value?: unknown) => inner.return?.(value) ?? Promise.resolve({ done: true, value: undefined }),
    throw: (error: unknown) => inner.throw?.(error) ?? Promise.reject(error),
  };
  return iterator;
}
