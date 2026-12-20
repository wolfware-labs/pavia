import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { type CallOptions, type Connection, EncodeError, StatusCode, type StatusError } from "../src/index.js";
import {
  type BidiStreamSignature,
  type CallSignature,
  type ClientStreamSignature,
  type ContractType,
  type ServerStreamSignature,
} from "../src/generated/index.js";
import { type Frame } from "../src/wire/index.js";
import { data, END, error, item, iterate, TYPES } from "./call-frames.js";
import { establishedQuietly, establishedStreaming, FakeSocket } from "./fake-socket.js";
import { failure, welcome } from "./support.js";

const UPLOAD: ClientStreamSignature = {
  method: "peer/upload",
  params: ["u32"],
  accepts: "u32",
  returns: "u32",
  error: { ref: "Problem" },
  types: TYPES,
};

function result(value: number): Frame {
  return { type: "RESULT", data: data("u32", value) };
}

const CHAT: BidiStreamSignature = {
  method: "peer/chat",
  params: ["u32"],
  accepts: "u32",
  yields: "u32",
  error: { ref: "Problem" },
  types: TYPES,
};

interface Manual {
  readonly items: AsyncIterable<number>;
  finish(): void;
  fail(error: unknown): void;
  returns: number;
}

function manual(): Manual {
  const state = { returns: 0, release: (_: IteratorResult<number>) => {}, reject: (_: unknown) => {} };
  const items: AsyncIterable<number> = {
    [Symbol.asyncIterator]: () => ({
      next: () =>
        new Promise<IteratorResult<number>>((resolve, reject) => {
          state.release = resolve;
          state.reject = reject;
        }),
      return: () => {
        state.returns++;
        return Promise.resolve({ done: true, value: undefined });
      },
    }),
  };
  return {
    items,
    finish: () => state.release({ done: true, value: undefined }),
    fail: (error) => state.reject(error),
    get returns() {
      return state.returns;
    },
  };
}

const BLOBS: ClientStreamSignature = { ...UPLOAD, accepts: "bytes" };

async function* chunks(source: Tracked, size: number): AsyncGenerator<Uint8Array> {
  for await (const value of source.items) yield new Uint8Array(size).fill(value);
}

function onCalls(ws: FakeSocket): { stream: number; frame: Frame }[] {
  return ws.sentOn.filter(({ stream }) => stream !== 0);
}

function kinds(ws: FakeSocket): string[] {
  return onCalls(ws).map(({ stream, frame }) => `${stream} ${frame.type}`);
}

function itemValues(ws: FakeSocket): number[] {
  return onCalls(ws).flatMap(({ frame }) =>
    frame.type === "ITEM" ? [frame.data[frame.data.length - 1] as number] : [],
  );
}

interface Tracked {
  readonly items: AsyncIterable<number>;
  readonly pulled: number[];
  returns: number;
}

function tracked(values: readonly number[], hang = false): Tracked {
  const state: Tracked = { items: undefined as unknown as AsyncIterable<number>, pulled: [], returns: 0 };
  let index = 0;
  const items: AsyncIterable<number> = {
    [Symbol.asyncIterator]: () => ({
      next: () => {
        state.pulled.push(index);
        if (hang && index >= values.length) return new Promise<IteratorResult<number>>(() => {});
        return Promise.resolve(
          index < values.length ? { done: false, value: values[index++] as number } : { done: true, value: undefined },
        );
      },
      return: () => {
        state.returns++;
        return Promise.resolve({ done: true, value: undefined });
      },
    }),
  };
  return Object.assign(state, { items });
}

function atTheFloor() {
  return establishedStreaming({ limits: { ...welcome().limits, window: 65_536n, maxFrame: 65_536n } });
}

async function flush(): Promise<void> {
  await vi.advanceTimersByTimeAsync(0);
}

beforeEach(() => {
  vi.useFakeTimers();
  FakeSocket.last = undefined;
  FakeSocket.count = 0;
});

afterEach(() => {
  vi.useRealTimers();
});

describe("clientStream", () => {
  it("sends CALL with shape 2 at once, then each ITEM and END, and resolves with the RESULT", async () => {
    const { connection, ws } = await establishedStreaming();
    const values = [1, 2, 3, 4, 5, 6, 7, 8, 9, 10];
    const outcome = connection.clientStream<number>(UPLOAD, [7], tracked(values).items);
    expect(onCalls(ws).map(({ frame }) => frame.type)).toEqual(["CALL"]);
    expect(onCalls(ws)[0]?.frame).toMatchObject({ type: "CALL", method: "peer/upload", shape: 2n });
    await flush();
    expect(kinds(ws)).toEqual(["2 CALL", ...values.map(() => "2 ITEM"), "2 END"]);
    expect(itemValues(ws)).toEqual(values);
    ws.receive(result(10), 2);
    await expect(outcome).resolves.toBe(10);
  });

  it("takes a sync iterable and an array", async () => {
    const { connection, ws } = await establishedStreaming();
    const outcome = connection.clientStream<number>(UPLOAD, [7], [1, 2, 3]);
    await flush();
    expect(kinds(ws)).toEqual(["2 CALL", "2 ITEM", "2 ITEM", "2 ITEM", "2 END"]);
    ws.receive(result(3), 2);
    await expect(outcome).resolves.toBe(3);
  });

  it("refuses with FAILED_PRECONDITION and nx when WELCOME did not grant streams", async () => {
    const { connection, ws } = await establishedQuietly();
    const refused = await failure(connection.clientStream(UPLOAD, [7], [1]));
    expect([refused.code, refused.nx]).toEqual([StatusCode.FAILED_PRECONDITION, true]);
    expect(onCalls(ws)).toEqual([]);
  });

  it("refuses a value that is not iterable with INVALID_ARGUMENT and nx, sending nothing", async () => {
    const { connection, ws } = await establishedStreaming();
    const refused = await failure(connection.clientStream(UPLOAD, [7], {} as unknown as Iterable<number>));
    expect([refused.code, refused.nx]).toEqual([StatusCode.INVALID_ARGUMENT, true]);
    expect(onCalls(ws)).toEqual([]);
  });

  it("rejects with what the iterator getter throws, sending nothing", async () => {
    const { connection, ws } = await establishedStreaming();
    const boom = new Error("getter");
    const items = {
      get [Symbol.asyncIterator](): () => AsyncIterator<number> {
        throw boom;
      },
    };
    await expect(connection.clientStream(UPLOAD, [7], items as unknown as AsyncIterable<number>)).rejects.toBe(boom);
    expect(onCalls(ws)).toEqual([]);
  });

  it("refuses in the order call does, taking the iterator only after max_calls", async () => {
    const { connection, ws } = await establishedStreaming({ limits: { ...welcome().limits, maxCalls: 1n } });
    let taken = 0;
    const counted: AsyncIterable<number> = {
      [Symbol.asyncIterator]: () => {
        taken++;
        return { next: () => Promise.resolve({ done: true, value: undefined }) };
      },
    };
    const aborted = await failure(connection.clientStream(UPLOAD, [7], counted, { signal: AbortSignal.abort() }));
    const badArgs = await failure(connection.clientStream(UPLOAD, ["x"], counted));
    connection.call({ ...UPLOAD, returns: "u32" }, [1]).catch(() => {});
    const busy = await failure(connection.clientStream(UPLOAD, [7], counted));
    expect([aborted, badArgs, busy].map(({ code, nx }) => [code, nx])).toEqual([
      [StatusCode.CANCELLED, true],
      [StatusCode.INVALID_ARGUMENT, true],
      [StatusCode.RESOURCE_EXHAUSTED, true],
    ]);
    expect(taken).toBe(0);
    expect(onCalls(ws).map(({ frame }) => frame.type)).toEqual(["CALL"]);
  });

  it("counts toward max_calls with unary calls", async () => {
    const { connection } = await establishedStreaming({ limits: { ...welcome().limits, maxCalls: 1n } });
    connection.clientStream(UPLOAD, [7], tracked([], true).items).catch(() => {});
    const busy = await failure(connection.call({ ...UPLOAD, returns: "u32" }, [1]));
    expect([busy.code, busy.nx]).toEqual([StatusCode.RESOURCE_EXHAUSTED, true]);
  });

  it("sends CANCEL on abort, rejects CANCELLED and calls return()", async () => {
    const { connection, ws } = await establishedStreaming();
    const controller = new AbortController();
    const source = tracked([1], true);
    const outcome = failure(connection.clientStream(UPLOAD, [7], source.items, { signal: controller.signal }));
    await flush();
    controller.abort();
    await flush();
    const cancelled = await outcome;
    expect([cancelled.code, cancelled.nx]).toEqual([StatusCode.CANCELLED, false]);
    expect(kinds(ws)).toEqual(["2 CALL", "2 ITEM", "2 CANCEL"]);
    expect(source.returns).toBe(1);
  });

  it("stops the producer when the signal's addEventListener sends the CALL and then throws", async () => {
    const { connection, ws } = await establishedStreaming();
    const signal = new AbortController().signal;
    const thrown = new Error("user code");
    Object.defineProperty(signal, "addEventListener", {
      value: (...args: Parameters<AbortSignal["addEventListener"]>) => {
        EventTarget.prototype.addEventListener.apply(signal, args);
        connection.clientStream(UPLOAD, [8], tracked([], true).items).catch(() => {});
        throw thrown;
      },
    });
    const source = tracked([1]);
    const outcome = connection.clientStream(UPLOAD, [7], source.items, { signal });
    await expect(outcome).rejects.toBe(thrown);
    await flush();
    expect(kinds(ws).filter((kind) => kind.startsWith("2 "))).toEqual(["2 CALL", "2 CANCEL"]);
    expect([source.pulled, source.returns]).toEqual([[], 1]);
  });

  it("sends CANCEL at the deadline, rejects DEADLINE_EXCEEDED and calls return()", async () => {
    const { connection, ws } = await establishedStreaming();
    const source = tracked([], true);
    const options: CallOptions = { deadline: 100 };
    const outcome = failure(connection.clientStream(UPLOAD, [7], source.items, options));
    await vi.advanceTimersByTimeAsync(100);
    expect((await outcome).code).toBe(StatusCode.DEADLINE_EXCEEDED);
    expect(kinds(ws)).toEqual(["2 CALL", "2 CANCEL"]);
    expect(source.returns).toBe(1);
  });

  it("stops pulling on an early ERROR, calls return() and sends no ITEM, END or CANCEL after it", async () => {
    const { connection, ws } = await atTheFloor();
    const source = tracked([1, 2, 3, 4], false);
    const outcome = failure(connection.clientStream(UPLOAD, [7], source.items));
    ws.receive(error(StatusCode.PERMISSION_DENIED), 2);
    await flush();
    expect((await outcome).code).toBe(StatusCode.PERMISSION_DENIED);
    expect(onCalls(ws).map(({ frame }) => frame.type)).toEqual(["CALL"]);
    expect(source.pulled).toEqual([]);
    expect(source.returns).toBe(1);
    await vi.advanceTimersByTimeAsync(1000);
    expect(onCalls(ws).map(({ frame }) => frame.type)).toEqual(["CALL"]);
  });

  it("stops on an early RESULT while a next() is in flight, with nothing thrown and return() called", async () => {
    const { connection, ws } = await establishedStreaming();
    const source = tracked([1], true);
    const outcome = connection.clientStream<number>(UPLOAD, [7], source.items);
    await flush();
    expect(kinds(ws)).toEqual(["2 CALL", "2 ITEM"]);
    ws.receive(result(5), 2);
    await expect(outcome).resolves.toBe(5);
    await flush();
    expect(kinds(ws)).toEqual(["2 CALL", "2 ITEM"]);
    expect([source.returns, connection.closedWith]).toEqual([1, undefined]);
  });

  it("stops on an early RESULT while an ITEM is parked for credit", async () => {
    const { connection, ws } = await atTheFloor();
    const source = tracked([1, 2, 3]);
    const outcome = connection.clientStream<number>(BLOBS, [7], chunks(source, 40_000));
    await flush();
    expect(kinds(ws)).toEqual(["2 CALL", "2 ITEM"]);
    ws.receive(result(5), 2);
    await expect(outcome).resolves.toBe(5);
    ws.receive({ type: "CREDIT", credit: 1_000_000n }, 2);
    await flush();
    expect([kinds(ws), source.returns, connection.closedWith]).toEqual([["2 CALL", "2 ITEM"], 1, undefined]);
  });

  it("sends a parked ITEM once a CREDIT makes it fit, in order before END", async () => {
    const { connection, ws } = await atTheFloor();
    const outcome = connection.clientStream<number>(BLOBS, [7], chunks(tracked([1, 2]), 40_000));
    await flush();
    expect(kinds(ws)).toEqual(["2 CALL", "2 ITEM"]);
    ws.receive({ type: "CREDIT", credit: 1_000n }, 2);
    await flush();
    expect(kinds(ws)).toEqual(["2 CALL", "2 ITEM"]);
    ws.receive({ type: "CREDIT", credit: 20_000n }, 2);
    await flush();
    expect(kinds(ws)).toEqual(["2 CALL", "2 ITEM", "2 ITEM", "2 END"]);
    ws.receive(result(3), 2);
    await expect(outcome).resolves.toBe(3);
  });

  it("rejects UNAVAILABLE when the session ends, and calls return()", async () => {
    const { connection, ws } = await establishedStreaming();
    const source = tracked([], true);
    const outcome = failure(connection.clientStream(UPLOAD, [7], source.items));
    await flush();
    ws.drop(1006);
    await flush();
    const lost = await outcome;
    expect([lost.code, lost.nx]).toEqual([StatusCode.UNAVAILABLE, false]);
    expect(source.returns).toBe(1);
  });

  it("rejects CANCELLED with the producer's error as cause when it fails, and sends CANCEL", async () => {
    const { connection, ws } = await establishedStreaming();
    const boom = new Error("producer");
    async function* producer(): AsyncGenerator<number> {
      yield 1;
      throw boom;
    }
    const outcome = failure(connection.clientStream(UPLOAD, [7], producer()));
    await flush();
    const cancelled = await outcome;
    expect([cancelled.code, cancelled.cause, cancelled.nx]).toEqual([StatusCode.CANCELLED, boom, false]);
    expect(kinds(ws)).toEqual(["2 CALL", "2 ITEM", "2 CANCEL"]);
  });

  it("throws a value that does not encode into the generator, which goes on", async () => {
    const { connection, ws } = await establishedStreaming();
    const caught: unknown[] = [];
    async function* producer(): AsyncGenerator<unknown> {
      for (const value of [1, "x", 3]) {
        try {
          yield value;
        } catch (error) {
          caught.push(error);
        }
      }
    }
    const outcome = connection.clientStream<number>(UPLOAD, [7], producer() as AsyncIterable<number>);
    await flush();
    expect(itemValues(ws)).toEqual([1, 3]);
    expect(kinds(ws).at(-1)).toBe("2 END");
    const refusal = caught[0] as StatusError;
    expect([refusal.code, refusal.nx, refusal.cause instanceof EncodeError]).toEqual([
      StatusCode.INVALID_ARGUMENT,
      false,
      true,
    ]);
    ws.receive(result(2), 2);
    await expect(outcome).resolves.toBe(2);
  });
});

describe("bidiStream", () => {
  it("sends nothing before the first next(), then CALL with shape 3, the producer's ITEMs and END", async () => {
    const { connection, ws } = await establishedStreaming();
    const reader = iterate(connection.bidiStream<number>(CHAT, [7], tracked([1, 2, 3]).items));
    await flush();
    expect(onCalls(ws)).toEqual([]);
    const first = reader.next();
    expect(onCalls(ws)[0]?.frame).toMatchObject({ type: "CALL", method: "peer/chat", shape: 3n });
    await flush();
    expect(kinds(ws)).toEqual(["2 CALL", "2 ITEM", "2 ITEM", "2 ITEM", "2 END"]);
    ws.receive(item(10), 2);
    await expect(first).resolves.toEqual({ done: false, value: 10 });
    expect(kinds(ws).at(-1)).toBe("2 CREDIT");
    expect(itemValues(ws)).toEqual([1, 2, 3]);
  });

  it("ends the reader at the callee's END, keeping the call and its max_calls place to the client's END", async () => {
    const { connection, ws } = await establishedStreaming({ limits: { ...welcome().limits, maxCalls: 1n } });
    const source = manual();
    const reader = iterate(connection.bidiStream<number>(CHAT, [7], source.items));
    const first = reader.next();
    await flush();
    ws.receive(END, 2);
    await expect(first).resolves.toEqual({ done: true, value: undefined });
    const busy = await failure(connection.call({ ...CHAT, returns: "u32" }, [1]));
    expect(busy.code).toBe(StatusCode.RESOURCE_EXHAUSTED);
    source.finish();
    await flush();
    expect(kinds(ws)).toEqual(["2 CALL", "2 END"]);
    connection.call({ ...CHAT, returns: "u32" }, [1]).catch(() => {});
    expect(kinds(ws).at(-1)).toBe("4 CALL");
    expect(connection.closedWith).toBeUndefined();
  });

  it("holds the call's place when the client's END comes first, until the callee's END", async () => {
    const { connection, ws } = await establishedStreaming({ limits: { ...welcome().limits, maxCalls: 1n } });
    const reader = iterate(connection.bidiStream<number>(CHAT, [7], tracked([]).items));
    const first = reader.next();
    await flush();
    expect(kinds(ws)).toEqual(["2 CALL", "2 END"]);
    expect((await failure(connection.call({ ...CHAT, returns: "u32" }, [1]))).code).toBe(StatusCode.RESOURCE_EXHAUSTED);
    ws.receive(END, 2);
    await expect(first).resolves.toEqual({ done: true, value: undefined });
    connection.call({ ...CHAT, returns: "u32" }, [1]).catch(() => {});
    expect(kinds(ws).at(-1)).toBe("4 CALL");
  });

  it("sends one CANCEL on break, stops the producer and sends nothing more", async () => {
    const { connection, ws } = await establishedStreaming();
    const source = tracked([1, 2], true);
    const reading = (async () => {
      for await (const value of connection.bidiStream<number>(CHAT, [7], source.items)) if (value === 10) break;
    })();
    await flush();
    ws.receive(item(10), 2);
    await reading;
    await flush();
    const types = onCalls(ws).map(({ frame }) => frame.type);
    expect(types.filter((type) => type === "CANCEL")).toHaveLength(1);
    expect(types.at(-1)).not.toBe("END");
    expect(source.returns).toBe(1);
    const count = types.length;
    await vi.advanceTimersByTimeAsync(1000);
    expect(onCalls(ws)).toHaveLength(count);
  });

  it("frees the max_calls place at once when a cancel follows the callee's END", async () => {
    const { connection, ws } = await establishedStreaming({ limits: { ...welcome().limits, maxCalls: 1n } });
    const controller = new AbortController();
    const source = manual();
    const reader = iterate(connection.bidiStream<number>(CHAT, [7], source.items, { signal: controller.signal }));
    const first = reader.next();
    await flush();
    ws.receive(END, 2);
    await first;
    controller.abort();
    await flush();
    expect(kinds(ws)).toEqual(["2 CALL", "2 CANCEL"]);
    expect(source.returns).toBe(1);
    connection.call({ ...CHAT, returns: "u32" }, [1]).catch(() => {});
    expect(kinds(ws).at(-1)).toBe("4 CALL");
  });

  it("rejects INTERNAL, sends CANCEL and stops the producer for a server ITEM that does not decode", async () => {
    const { connection, ws } = await establishedStreaming();
    const source = manual();
    const reader = iterate(connection.bidiStream<number>(CHAT, [7], source.items));
    const first = reader.next();
    await flush();
    ws.receive(item("not a number", "string"), 2);
    const internal = await failure(first);
    expect([internal.code, internal.nx]).toEqual([StatusCode.INTERNAL, false]);
    expect(kinds(ws)).toEqual(["2 CALL", "2 CANCEL"]);
    expect(source.returns).toBe(1);
    expect(connection.closedWith).toBeUndefined();
  });

  it("stops both halves on an ERROR, with the reader rejecting and no frame sent after it", async () => {
    const { connection, ws } = await establishedStreaming();
    const source = manual();
    const reader = iterate(connection.bidiStream<number>(CHAT, [7], source.items));
    const first = reader.next();
    await flush();
    ws.receive(error(StatusCode.PERMISSION_DENIED), 2);
    expect((await failure(first)).code).toBe(StatusCode.PERMISSION_DENIED);
    source.finish();
    await flush();
    expect([kinds(ws), source.returns]).toEqual([["2 CALL"], 1]);
  });

  it("refuses a first next() with a non-iterable as INVALID_ARGUMENT and nx, sending nothing", async () => {
    const { connection, ws } = await establishedStreaming();
    const reader = iterate(connection.bidiStream<number>(CHAT, [7], {} as unknown as Iterable<number>));
    const refused = await failure(reader.next());
    expect([refused.code, refused.nx]).toEqual([StatusCode.INVALID_ARGUMENT, true]);
    expect(onCalls(ws)).toEqual([]);
  });

  it("returns the same iterator from a second [Symbol.asyncIterator]()", async () => {
    const { connection } = await establishedStreaming();
    const stream = connection.bidiStream(CHAT, [7], []);
    expect(stream[Symbol.asyncIterator]()).toBe(stream[Symbol.asyncIterator]());
  });

  it("sends one CANCEL, stops the producer and frees the place on a break after an unread callee END", async () => {
    const { connection, ws } = await establishedStreaming({ limits: { ...welcome().limits, maxCalls: 1n } });
    const source = manual();
    const reading = (async () => {
      for await (const value of connection.bidiStream<number>(CHAT, [7], source.items)) if (value === 10) break;
    })();
    await flush();
    for (const frame of [item(10), item(11), END]) ws.receive(frame, 2);
    await reading;
    await flush();
    expect(kinds(ws)).toEqual(["2 CALL", "2 CREDIT", "2 CANCEL"]);
    expect(source.returns).toBe(1);
    connection.call({ ...CHAT, returns: "u32" }, [1]).catch(() => {});
    expect(kinds(ws).at(-1)).toBe("4 CALL");
  });

  it("frees the max_calls place when an ITEM read after the callee's END does not decode", async () => {
    const { connection, ws } = await establishedStreaming({ limits: { ...welcome().limits, maxCalls: 1n } });
    const source = manual();
    const reader = iterate(connection.bidiStream<number>(CHAT, [7], source.items));
    const first = reader.next();
    await flush();
    for (const frame of [item(10), item("not a number", "string"), END]) ws.receive(frame, 2);
    await expect(first).resolves.toEqual({ done: false, value: 10 });
    expect((await failure(reader.next())).code).toBe(StatusCode.INTERNAL);
    await flush();
    expect([kinds(ws), source.returns]).toEqual([["2 CALL", "2 CREDIT", "2 CANCEL"], 1]);
    connection.call({ ...CHAT, returns: "u32" }, [1]).catch(() => {});
    expect(kinds(ws).at(-1)).toBe("4 CALL");
  });

  it("sends one CANCEL, stops the producer and frees the place when onTrailers throws at the callee's END", async () => {
    const { connection, ws } = await establishedStreaming({ limits: { ...welcome().limits, maxCalls: 1n } });
    const source = manual();
    const thrown = new Error("trailers");
    const onTrailers = () => {
      throw thrown;
    };
    const reader = iterate(connection.bidiStream<number>(CHAT, [7], source.items, { onTrailers }));
    const first = reader.next();
    await flush();
    ws.receive(item(10), 2);
    ws.receive({ type: "END", meta: new Map([["x-n", "1"]]) }, 2);
    await expect(first).resolves.toEqual({ done: false, value: 10 });
    await expect(reader.next()).rejects.toBe(thrown);
    await flush();
    expect([kinds(ws), source.returns]).toEqual([["2 CALL", "2 CREDIT", "2 CANCEL"], 1]);
    connection.call({ ...CHAT, returns: "u32" }, [1]).catch(() => {});
    expect(kinds(ws).at(-1)).toBe("4 CALL");
    expect(connection.closedWith).toBeUndefined();
  });

  it("sends nothing after both ENDs when onTrailers throws once the request half has ended", async () => {
    const { connection, ws } = await establishedStreaming({ limits: { ...welcome().limits, maxCalls: 1n } });
    const source = manual();
    const onTrailers = () => {
      throw new Error("trailers");
    };
    const reader = iterate(connection.bidiStream<number>(CHAT, [7], source.items, { onTrailers }));
    const first = reader.next();
    await flush();
    ws.receive(item(10), 2);
    ws.receive({ type: "END", meta: new Map([["x-n", "1"]]) }, 2);
    await expect(first).resolves.toEqual({ done: false, value: 10 });
    source.finish();
    await flush();
    await expect(reader.next()).rejects.toThrow("trailers");
    await flush();
    expect([kinds(ws), source.returns]).toEqual([["2 CALL", "2 CREDIT", "2 END"], 0]);
    connection.call({ ...CHAT, returns: "u32" }, [1]).catch(() => {});
    expect(kinds(ws).at(-1)).toBe("4 CALL");
    expect(connection.closedWith).toBeUndefined();
  });
});

describe("bidiStream failing here after the callee's END, with items unread", () => {
  async function unread(options: CallOptions = {}) {
    const opened = await establishedStreaming();
    const source = manual();
    const reader = iterate(opened.connection.bidiStream<number>(CHAT, [7], source.items, options));
    const first = reader.next();
    await flush();
    for (const frame of [item(10), item(11), END]) opened.ws.receive(frame, 2);
    await expect(first).resolves.toEqual({ done: false, value: 10 });
    return { ...opened, source, reader };
  }

  async function rest(reader: AsyncIterator<number>): Promise<StatusError> {
    await expect(reader.next()).resolves.toEqual({ done: false, value: 11 });
    return failure(reader.next());
  }

  it("hands out the items, then UNAVAILABLE in place of the END when the session ends", async () => {
    const { ws, reader } = await unread();
    ws.drop(1006);
    await flush();
    const lost = await rest(reader);
    expect([lost.code, lost.nx]).toEqual([StatusCode.UNAVAILABLE, false]);
  });

  it("hands out the items, then DEADLINE_EXCEEDED in place of the END at the deadline", async () => {
    const { ws, reader } = await unread({ deadline: 100 });
    await vi.advanceTimersByTimeAsync(100);
    expect((await rest(reader)).code).toBe(StatusCode.DEADLINE_EXCEEDED);
    expect(kinds(ws).at(-1)).toBe("2 CANCEL");
  });

  it("hands out the items, then CANCELLED in place of the END on abort", async () => {
    const controller = new AbortController();
    const { ws, reader } = await unread({ signal: controller.signal });
    controller.abort();
    await flush();
    expect((await rest(reader)).code).toBe(StatusCode.CANCELLED);
    expect(kinds(ws).at(-1)).toBe("2 CANCEL");
  });

  it("hands out the items, then CANCELLED with the cause in place of the END when the producer fails", async () => {
    const { ws, source, reader } = await unread();
    const boom = new Error("producer");
    source.fail(boom);
    await flush();
    const cancelled = await rest(reader);
    expect([cancelled.code, cancelled.cause]).toEqual([StatusCode.CANCELLED, boom]);
    expect(kinds(ws).at(-1)).toBe("2 CANCEL");
  });
});

type Entry = (
  connection: Connection,
  params: ContractType[],
  args: unknown[],
  items: AsyncIterable<number>,
) => Promise<unknown>;

const ENTRIES: [string, Entry][] = [
  ["clientStream", (connection, params, args, items) => connection.clientStream({ ...UPLOAD, params }, args, items)],
  ["bidiStream", (connection, params, args, items) => iterate(connection.bidiStream({ ...CHAT, params }, args, items)).next()],
];

function gotten(source: Tracked, run: () => void): AsyncIterable<number> {
  return {
    get [Symbol.asyncIterator]() {
      run();
      return source.items[Symbol.asyncIterator];
    },
  } as AsyncIterable<number>;
}

describe.each(ENTRIES)("%s with the items iterator taken as the call is set up", (_, open) => {
  it("refuses UNAVAILABLE with nx and calls return() when the getter closes the connection", async () => {
    const { connection, ws } = await establishedStreaming();
    const source = tracked([1]);
    const refused = await failure(open(connection, ["u32"], [7], gotten(source, () => void connection.close())));
    await flush();
    expect([refused.code, refused.nx]).toEqual([StatusCode.UNAVAILABLE, true]);
    expect([onCalls(ws), source.returns]).toEqual([[], 1]);
  });

  it("refuses RESOURCE_EXHAUSTED with nx and calls return() when the getter takes the last max_calls place", async () => {
    const { connection, ws } = await establishedStreaming({ limits: { ...welcome().limits, maxCalls: 1n } });
    const source = tracked([1]);
    const unary = () => void connection.call({ ...UPLOAD, returns: "u32" }, [1]).catch(() => {});
    const refused = await failure(open(connection, ["u32"], [7], gotten(source, unary)));
    await flush();
    expect([refused.code, refused.nx]).toEqual([StatusCode.RESOURCE_EXHAUSTED, true]);
    expect([kinds(ws), source.returns]).toEqual([["2 CALL"], 1]);
  });

  it("calls return() when the CALL is refused after the iterator was taken", async () => {
    const { connection, ws } = await atTheFloor();
    const source = tracked([1]);
    const refused = await failure(open(connection, ["bytes"], [new Uint8Array(70_000)], source.items));
    await flush();
    expect([refused.code, refused.nx]).toEqual([StatusCode.INVALID_ARGUMENT, true]);
    expect([onCalls(ws), source.returns]).toEqual([[], 1]);
  });
});

const ECHO: CallSignature = {
  method: "peer/echo",
  params: ["u32"],
  returns: "u32",
  error: { ref: "Problem" },
  types: TYPES,
};

const FEED: ServerStreamSignature = {
  method: "peer/feed",
  params: ["u32"],
  yields: "u32",
  error: { ref: "Problem" },
  types: TYPES,
};

describe("a signal whose removeEventListener throws, at each ending", () => {
  function unremovable(controller = new AbortController()): AbortSignal {
    const { signal } = controller;
    Object.defineProperty(signal, "removeEventListener", {
      value: () => {
        throw new Error("remove");
      },
    });
    return signal;
  }

  function single() {
    return establishedStreaming({ limits: { ...welcome().limits, maxCalls: 1n } });
  }

  function placeFree(connection: Connection, ws: FakeSocket, expected: string): void {
    connection.call(ECHO, [1]).catch(() => {});
    expect(kinds(ws).at(-1)).toBe(expected);
  }

  it("resolves a unary call with its RESULT and frees the place", async () => {
    const { connection, ws } = await single();
    const outcome = connection.call(ECHO, [7], { signal: unremovable() });
    ws.receive(result(5), 2);
    await expect(outcome).resolves.toBe(5);
    placeFree(connection, ws, "4 CALL");
  });

  it("rejects a unary call with its ERROR and frees the place", async () => {
    const { connection, ws } = await single();
    const outcome = failure(connection.call(ECHO, [7], { signal: unremovable() }));
    ws.receive(error(StatusCode.NOT_FOUND), 2);
    expect((await outcome).code).toBe(StatusCode.NOT_FOUND);
    placeFree(connection, ws, "4 CALL");
  });

  it("ends a server stream at its END and frees the place", async () => {
    const { connection, ws } = await single();
    const reader = iterate(connection.serverStream<number>(FEED, [7], { signal: unremovable() }));
    const first = reader.next();
    ws.receive(item(10), 2);
    ws.receive(END, 2);
    await expect(first).resolves.toEqual({ done: false, value: 10 });
    await expect(reader.next()).resolves.toEqual({ done: true, value: undefined });
    placeFree(connection, ws, "4 CALL");
  });

  it("resolves a client stream with its RESULT, stops the producer and frees the place", async () => {
    const { connection, ws } = await single();
    const source = tracked([1], true);
    const outcome = connection.clientStream(UPLOAD, [7], source.items, { signal: unremovable() });
    await flush();
    ws.receive(result(5), 2);
    await expect(outcome).resolves.toBe(5);
    await flush();
    expect(source.returns).toBe(1);
    placeFree(connection, ws, "4 CALL");
  });

  it("sends one CANCEL on a bidi break before the callee's END, and frees the place at its answer", async () => {
    const { connection, ws } = await single();
    const source = manual();
    const reading = (async () => {
      for await (const value of connection.bidiStream<number>(CHAT, [7], source.items, { signal: unremovable() })) {
        if (value === 10) break;
      }
    })();
    await flush();
    ws.receive(item(10), 2);
    await reading;
    await flush();
    expect([kinds(ws), source.returns]).toEqual([["2 CALL", "2 CREDIT", "2 CANCEL"], 1]);
    ws.receive(error(StatusCode.CANCELLED), 2);
    placeFree(connection, ws, "4 CALL");
  });

  it("sends one CANCEL on a bidi break after the callee's END, and frees the place at once", async () => {
    const { connection, ws } = await single();
    const source = manual();
    const reading = (async () => {
      for await (const value of connection.bidiStream<number>(CHAT, [7], source.items, { signal: unremovable() })) {
        if (value === 10) break;
      }
    })();
    await flush();
    for (const frame of [item(10), item(11), END]) ws.receive(frame, 2);
    await reading;
    await flush();
    expect([kinds(ws), source.returns]).toEqual([["2 CALL", "2 CREDIT", "2 CANCEL"], 1]);
    placeFree(connection, ws, "4 CALL");
  });

  it("sends CANCEL at the deadline, rejects DEADLINE_EXCEEDED and frees the place at the answer", async () => {
    const { connection, ws } = await single();
    const source = manual();
    const options: CallOptions = { deadline: 100, signal: unremovable() };
    const reader = iterate(connection.bidiStream<number>(CHAT, [7], source.items, options));
    const first = failure(reader.next());
    await vi.advanceTimersByTimeAsync(100);
    expect((await first).code).toBe(StatusCode.DEADLINE_EXCEEDED);
    expect([kinds(ws), source.returns]).toEqual([["2 CALL", "2 CANCEL"], 1]);
    ws.receive(error(StatusCode.DEADLINE_EXCEEDED), 2);
    placeFree(connection, ws, "4 CALL");
  });

  it("sends CANCEL on abort, rejects CANCELLED and frees the place at the answer", async () => {
    const { connection, ws } = await single();
    const controller = new AbortController();
    const source = manual();
    const reader = iterate(connection.bidiStream<number>(CHAT, [7], source.items, { signal: unremovable(controller) }));
    const first = failure(reader.next());
    await flush();
    controller.abort();
    expect((await first).code).toBe(StatusCode.CANCELLED);
    await flush();
    expect([kinds(ws), source.returns]).toEqual([["2 CALL", "2 CANCEL"], 1]);
    ws.receive(error(StatusCode.CANCELLED), 2);
    placeFree(connection, ws, "4 CALL");
  });

  it("frees the place at the producer's END after the callee's END, and a later abort changes nothing", async () => {
    const { connection, ws } = await single();
    const controller = new AbortController();
    const source = manual();
    const reader = iterate(connection.bidiStream<number>(CHAT, [7], source.items, { signal: unremovable(controller) }));
    const first = reader.next();
    await flush();
    for (const frame of [item(10), END]) ws.receive(frame, 2);
    await expect(first).resolves.toEqual({ done: false, value: 10 });
    source.finish();
    await flush();
    controller.abort();
    await flush();
    await expect(reader.next()).resolves.toEqual({ done: true, value: undefined });
    expect([kinds(ws), source.returns]).toEqual([["2 CALL", "2 CREDIT", "2 END"], 0]);
    placeFree(connection, ws, "4 CALL");
  });

  it("rejects every open call with UNAVAILABLE when the session ends", async () => {
    const { connection, ws } = await establishedStreaming();
    const outcomes = [7, 8].map((n) => failure(connection.call(ECHO, [n], { signal: unremovable() })));
    ws.drop(1006);
    for (const outcome of outcomes) expect((await outcome).code).toBe(StatusCode.UNAVAILABLE);
    expect(connection.closedWith?.kind).toBe("transport_lost");
  });

  it("rethrows what addEventListener throws at setup, withdrawing the CALL and freeing the place", async () => {
    const { connection, ws } = await single();
    const signal = unremovable();
    const thrown = new Error("add");
    Object.defineProperty(signal, "addEventListener", {
      value: () => {
        throw thrown;
      },
    });
    await expect(connection.clientStream(UPLOAD, [7], tracked([1]).items, { signal })).rejects.toBe(thrown);
    expect(onCalls(ws)).toEqual([]);
    placeFree(connection, ws, "2 CALL");
  });
});
