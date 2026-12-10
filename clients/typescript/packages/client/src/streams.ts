import { type Codec, type DataLimits, decodeData, encodeData } from "./data.js";
import { DataError, EncodeError, runtimeFailure, StatusCode, StatusError } from "./errors.js";
import { Fifo } from "./fifo.js";
import type { Meta } from "./frames.js";
import type { ContractType, Types } from "./types.js";

/** The bytes an {@link ItemQueue} starts with, before its first item makes it grow. */
const INITIAL_BYTES = 256;

/** How many bytes the length prefix of an item of `length` data bytes takes: 7 bits per byte. */
function prefixLength(length: number): number {
  let bytes = 1;
  for (let rest = length; rest >= 0x80; rest = Math.floor(rest / 0x80)) bytes++;
  return bytes;
}

/**
 * Data sections waiting in arrival order, packed in one ring of bytes: each item's length, 7 bits
 * per byte, then its data, so a one-byte item costs 2 bytes. A queue of one copied `Uint8Array`
 * per item costs about 234 bytes for each one-byte item (node 24, measured for #94), and a peer
 * may send over a million of them within one stream's starting credit. Since a prefix is never
 * longer than its data, what waits never passes twice the credit, and the ring grows only when it
 * is full, by doubling up to that bound, as pavia-proto's `ItemQueue` reserves at most twice the
 * call's credit (spec 6.4).
 */
export class ItemQueue {
  private buffer: Uint8Array;
  private readonly limit: number;
  private head = 0;
  private used = 0;
  private data = 0;
  private count = 0;

  /** An empty queue for a stream whose receiver granted `credit` bytes of ITEM data. */
  constructor(credit: number) {
    this.limit = 2 * credit;
    this.buffer = new Uint8Array(Math.min(INITIAL_BYTES, Math.max(this.limit, 1)));
  }

  /** How many items wait. */
  get length(): number {
    return this.count;
  }

  /** How many bytes the waiting items hold. */
  get bytes(): number {
    return this.data;
  }

  /** How many bytes the queue has allocated for its items and their lengths. */
  get reserved(): number {
    return this.buffer.byteLength;
  }

  /** Adds a copy of `data` at the back. */
  push(data: Uint8Array): void {
    const { length } = data;
    const needed = prefixLength(length) + length;
    if (this.used + needed > this.buffer.length) this.grow(needed);
    const { buffer } = this;
    let at = (this.head + this.used) % buffer.length;
    let rest = length;
    do {
      const low = rest % 0x80;
      rest = Math.floor(rest / 0x80);
      buffer[at] = rest === 0 ? low : low | 0x80;
      at = at + 1 === buffer.length ? 0 : at + 1;
    } while (rest !== 0);
    const before = Math.min(length, buffer.length - at);
    buffer.set(data.subarray(0, before), at);
    if (before < length) buffer.set(data.subarray(before), 0);
    this.used += needed;
    this.data += length;
    this.count++;
  }

  /**
   * Takes the front item, or `undefined` when none waits. The item is a view into the queue's own
   * buffer, or a copy when it wraps round the ring's end, valid until the next {@link push}: read it
   * before then.
   */
  shift(): Uint8Array | undefined {
    if (this.count === 0) return undefined;
    const { buffer } = this;
    let at = this.head;
    let length = 0;
    let scale = 1;
    let prefix = 0;
    for (;;) {
      const byte = buffer[at] as number;
      at = at + 1 === buffer.length ? 0 : at + 1;
      prefix++;
      length += (byte & 0x7f) * scale;
      if (byte < 0x80) break;
      scale *= 0x80;
    }
    let item: Uint8Array;
    if (at + length <= buffer.length) item = buffer.subarray(at, at + length);
    else {
      item = new Uint8Array(length);
      const before = buffer.length - at;
      item.set(buffer.subarray(at));
      item.set(buffer.subarray(0, length - before), before);
    }
    this.head = (at + length) % buffer.length;
    this.used -= prefix + length;
    this.data -= length;
    this.count--;
    if (this.count === 0) this.head = 0;
    return item;
  }

  /** Drops every item that waits. */
  clear(): void {
    this.head = this.used = this.data = this.count = 0;
  }

  /**
   * Moves the waiting bytes to the front of a new ring, twice as long, but no longer than twice the
   * credit unless `needed` more bytes than that wait, and at least as long as they need.
   */
  private grow(needed: number): void {
    const { buffer, head, used } = this;
    const wanted = used + needed;
    const next = new Uint8Array(Math.max(wanted, Math.min(buffer.length * 2, this.limit)));
    const before = Math.min(used, buffer.length - head);
    next.set(buffer.subarray(head, head + before));
    next.set(buffer.subarray(0, used - before), before);
    this.buffer = next;
    this.head = 0;
  }
}

/** What an {@link Inflow} needs from the call it reads. */
export interface InflowHost {
  /** The codec WELCOME chose. */
  readonly codec: Codec;
  /** What an ITEM may decode to (spec 12.3). */
  readonly dataLimits: DataLimits;
  /** The ITEM data the stream may hold before the owner's first CREDIT: its starting credit (spec 6.4). */
  readonly credit: number;
  /**
   * What the application stopping reads before the stream's end means to the owner. `false`: the
   * owner cancels the call, through {@link stop}. `true`: the owner answers the call itself and
   * takes no more items, so the flow drains: it grants back the bytes of every item it holds and of
   * each one that arrives later, undecoded, and never calls {@link stop} (spec 6.3).
   */
  readonly drains: boolean;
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
   * owner hands them on. What it throws rejects that pull instead of `done`, and the owner is then
   * told to {@link stop}.
   */
  trailers(meta: Meta): void;
  /**
   * The application stopped reading before it took the stream's end, and no failure ended the call:
   * the owner cancels the call while it is open. Called after an END not yet taken too, since a
   * call whose callee ended its half may still be sending, and when {@link trailers} throws.
   */
  stop(): void;
}

/** How an {@link Inflow} ends once its items are taken: END, a failure, or an empty ITEM. */
type StreamEnd =
  | { readonly kind: "end"; readonly meta: Meta | undefined }
  | { readonly kind: "failed"; readonly failure: unknown }
  | { readonly kind: "empty" };

/**
 * Whether an {@link Inflow} is still read: `reading`; `closed` once its end was taken or it was
 * stopped; `draining` once its owner's reader stopped and every item is granted back unread.
 */
type InflowPhase = "reading" | "closed" | "draining";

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
 * once and drops the items still waiting, unless the owner hands it over as {@link error}, which
 * keeps them and replaces an END not yet taken.
 */
export class Inflow implements AsyncIterableIterator<unknown> {
  private readonly queue: ItemQueue;
  private readonly waiters = new Fifo<Waiter>();
  private ending: StreamEnd | undefined;
  private phase: InflowPhase = "reading";
  private dropped = 0;

  constructor(
    private readonly host: InflowHost,
    private readonly type: ContractType,
    private readonly types: Types,
  ) {
    this.queue = new ItemQueue(host.credit);
  }

  /**
   * An ITEM arrived with `data`. Nothing is taken after END, a failure or an empty ITEM; the bytes of
   * an item dropped behind one are counted, for {@link drain}. Once drained, its bytes are granted back
   * at once and an empty one grants nothing.
   */
  item(data: Uint8Array): void {
    if (this.phase === "draining") {
      if (data.length !== 0) this.host.grant(data.length);
      return;
    }
    if (this.phase === "closed") return;
    if (this.ending !== undefined) {
      this.dropped += data.length;
      return;
    }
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

  /**
   * The call failed after its items, as an ERROR does: the application gets `failure` after them,
   * in place of an END it has not taken yet.
   */
  error(failure: unknown): void {
    if (this.phase !== "reading") return;
    if (this.ending?.kind === "end") this.ending = undefined;
    this.endWith({ kind: "failed", failure });
  }

  /** The call failed here and now: the items still waiting are dropped and the application gets `failure`. */
  fail(failure: unknown): void {
    if (this.phase !== "reading") return;
    this.queue.clear();
    this.ending = { kind: "failed", failure };
    this.serve();
  }

  /** @internal How many bytes its queue has allocated, at most twice the host's credit. */
  get reserved(): number {
    return this.queue.reserved;
  }

  /** Returns itself: the flow is single use. */
  [Symbol.asyncIterator](): this {
    return this;
  }

  /** The next item, `done` after END, or a rejection with the call's failure. */
  next(): Promise<IteratorResult<unknown>> {
    if (this.phase !== "reading") return Promise.resolve(DONE);
    const pending = new Promise<IteratorResult<unknown>>((resolve, reject) => this.waiters.push({ resolve, reject }));
    this.serve();
    return pending;
  }

  /**
   * Stops reading: cancels the call unless the application took its end or a failure ended it, and
   * ends every waiting {@link next}. When the owner {@link InflowHost.drains}, it drains instead.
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
    if (this.phase !== "reading" || this.ending !== undefined) return;
    this.ending = ending;
    this.serve();
  }

  private close(): void {
    if (this.phase !== "reading") return;
    const failed = this.ending?.kind === "failed";
    if (this.host.drains && !failed) return this.drain();
    this.finish();
    if (!failed) this.host.stop();
  }

  private drain(): void {
    const bytes = this.queue.bytes + this.dropped;
    this.dropped = 0;
    this.finish();
    this.phase = "draining";
    if (bytes !== 0) this.host.grant(bytes);
  }

  private finish(): void {
    this.phase = "closed";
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
      value = decodeData(this.type, this.types, data, this.host.codec, this.host.dataLimits);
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
          this.host.stop();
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

/** What an {@link Outflow} needs from the call it feeds. */
export interface OutflowHost {
  /** The codec WELCOME chose. */
  readonly codec: Codec;
  /**
   * Sends one ITEM with `data`.
   *
   * @throws {@link EncodeError} when the session refuses it: `frame_too_large` for a frame above the
   * server's `max_frame`, `no_credit` for data above the send window (spec 6.4).
   */
  item(data: Uint8Array): void;
  /** Sends END: the request half is complete. */
  end(): void;
  /** The bytes of ITEM data the call may still send, or `undefined` when it sends no more. */
  sendWindow(): number | undefined;
  /** Runs `task` outside the driver's drain: the application's code never runs inside it. */
  defer(task: () => void): void;
  /** The producer failed, or its values cannot be sent: the owner ends the call, sending CANCEL. */
  fail(cause: unknown): void;
}

/**
 * The async iterator of `items`, taken once: its `[Symbol.asyncIterator]()`, else its
 * `[Symbol.iterator]()` with each value awaited, as `for await` does over a sync iterable, which
 * also closes the sync iterator through its `return()` when a value it gave from `next()` or
 * `throw()` rejects; or `undefined` when it has neither. `return()` and `throw()` are there only
 * when the iterator has them.
 */
export function iteratorOf(items: AsyncIterable<unknown> | Iterable<unknown>): AsyncIterator<unknown> | undefined {
  if (items === null || items === undefined) return undefined;
  const source = items as Partial<AsyncIterable<unknown> & Iterable<unknown>>;
  const asynchronous = source[Symbol.asyncIterator];
  if (typeof asynchronous === "function") return asynchronous.call(source);
  const synchronous = source[Symbol.iterator];
  if (typeof synchronous !== "function") return undefined;
  const sync = synchronous.call(source);
  const { return: stop, throw: reject } = sync;
  const awaited = async (result: IteratorResult<unknown>, close: boolean): Promise<IteratorResult<unknown>> => {
    if (result.done) return result;
    try {
      return { done: false, value: await result.value };
    } catch (error) {
      if (close) {
        try {
          stop?.call(sync);
        } catch {
          throw error;
        }
      }
      throw error;
    }
  };
  const iterator: AsyncIterator<unknown> = { next: async () => awaited(sync.next(), true) };
  if (stop !== undefined) iterator.return = async (value) => awaited(stop.call(sync, value), false);
  if (reject !== undefined) iterator.throw = async (error) => awaited(reject.call(sync, error), true);
  return iterator;
}

/**
 * Where an {@link Outflow} is: not started; waiting on the application's `next()` or `throw()`;
 * its ITEM handed to the session, or about to be, until it leaves; its ITEM waiting for credit; END
 * sent; or stopped.
 */
type OutflowPhase = "idle" | "pulling" | "leaving" | "parked" | "ended" | "stopped";

/**
 * The items of a stream away from this client, pulled from the application's iterator one at a time:
 * a value is pulled only once the ITEM before it has left the session (see {@link left}), so a stream
 * holds at most one ITEM in the session's queue, plus one parked here while it waits for credit.
 * Every step runs through {@link OutflowHost.defer}. A value that does not encode, or whose frame is
 * above the server's `max_frame`, goes back to the producer through `throw()` and the stream goes on
 * if it catches it (spec 6.4); a producer that fails, or has no `throw()`, ends the call through
 * {@link OutflowHost.fail}.
 */
export class Outflow {
  private phase: OutflowPhase = "idle";
  private parked: Uint8Array | undefined;
  private finished = false;
  private running: Promise<void> | undefined;
  private settled: Promise<void> = Promise.resolve();

  constructor(
    private readonly host: OutflowHost,
    private readonly iterator: AsyncIterator<unknown>,
    private readonly type: ContractType,
    private readonly types: Types,
  ) {}

  /** Whether the request half is still open: until END was sent or the flow was stopped. */
  get open(): boolean {
    return this.phase !== "ended" && this.phase !== "stopped";
  }

  /** Starts pulling, once. */
  start(): void {
    if (this.phase === "idle") this.pull(() => this.iterator.next());
  }

  /** The ITEM sent last has left the session: the next value may be pulled. */
  left(): void {
    if (this.phase === "leaving") this.pull(() => this.iterator.next());
  }

  /**
   * A CREDIT arrived on the stream: sends the parked ITEM once the send window holds it. A CREDIT
   * that leaves the window short costs one comparison.
   */
  credited(): void {
    const data = this.parked;
    if (this.phase !== "parked" || data === undefined) return;
    const window = this.host.sendWindow();
    if (window === undefined || window < data.length) return;
    this.parked = undefined;
    this.phase = "leaving";
    this.host.defer(() => {
      if (this.phase === "leaving") this.send(data);
    });
  }

  /**
   * Ends the flow: nothing more is pulled or sent, a parked ITEM and the result of a pull in flight
   * are dropped, and the iterator's `return()` runs once, unless the iterable already finished.
   * Returns a promise, the same one every time, that resolves once the producer has settled: the
   * pull in flight and `return()`, each settled or rejected. It never rejects, and waits on nothing
   * when the iterable finished or the flow ended; `return()` is looked up and called through the
   * host's `defer`, never inside this call. The caller of a call may ignore it.
   */
  stop(): Promise<void> {
    if (this.phase === "stopped") return this.settled;
    const ended = this.phase === "ended";
    this.phase = "stopped";
    this.parked = undefined;
    const returned = !ended && !this.finished ? this.giveBack() : undefined;
    this.settled = Promise.allSettled([this.running, returned]).then(() => undefined);
    return this.settled;
  }

  private pull(call: () => Promise<IteratorResult<unknown>> | IteratorResult<unknown>): void {
    this.phase = "pulling";
    this.host.defer(() => {
      this.running = this.advance(call);
    });
  }

  private async advance(call: () => Promise<IteratorResult<unknown>> | IteratorResult<unknown>): Promise<void> {
    if (this.phase !== "pulling") return;
    let result: IteratorResult<unknown>;
    try {
      result = await call();
    } catch (error) {
      this.finished = true;
      return this.failed(error);
    }
    if (this.phase !== "pulling") return;
    try {
      if (result.done) {
        this.finished = true;
        this.phase = "ended";
        return this.host.end();
      }
      this.offer(result.value);
    } catch (error) {
      this.failed(error);
    }
  }

  private offer(value: unknown): void {
    let data: Uint8Array;
    try {
      data = encodeData(this.type, this.types, value, this.host.codec);
    } catch (error) {
      if (error instanceof EncodeError) {
        return this.refuse(StatusCode.INVALID_ARGUMENT, "the item does not encode", error);
      }
      throw error;
    }
    this.send(data);
  }

  private send(data: Uint8Array): void {
    this.phase = "leaving";
    try {
      this.host.item(data);
    } catch (error) {
      if (!(error instanceof EncodeError)) throw error;
      if (error.kind === "no_credit") {
        this.phase = "parked";
        this.parked = data;
        return;
      }
      const code = error.kind === "frame_too_large" ? StatusCode.RESOURCE_EXHAUSTED : StatusCode.INVALID_ARGUMENT;
      this.refuse(code, `the item cannot be sent: ${error.message}`, error);
    }
  }

  private refuse(code: StatusCode, message: string, cause: EncodeError): void {
    const refusal = runtimeFailure(new StatusError(code, message, { cause }));
    const thrower = this.iterator.throw;
    if (thrower === undefined) return this.failed(refusal);
    this.pull(() => thrower.call(this.iterator, refusal));
  }

  private failed(cause: unknown): void {
    if (this.phase === "stopped" || this.phase === "ended") return;
    void this.stop();
    this.host.fail(cause);
  }

  private giveBack(): Promise<void> {
    return new Promise((resolve) => {
      this.host.defer(() => {
        try {
          const stop = this.iterator.return;
          if (stop === undefined) return resolve();
          Promise.resolve(stop.call(this.iterator)).then(
            () => resolve(),
            () => resolve(),
          );
        } catch {
          resolve();
        }
      });
    });
  }
}
