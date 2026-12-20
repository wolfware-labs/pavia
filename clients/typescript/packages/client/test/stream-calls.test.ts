import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { Calls } from "../src/calls.js";
import { Inflow } from "../src/streams.js";
import { type CallOptions, type Connection, StatusCode, StatusError } from "../src/index.js";
import { type ServerStreamSignature } from "../src/generated/index.js";
import { DEFAULT_DATA_LIMITS, encodeData, type Frame } from "../src/wire/index.js";
import { data, END, error, item, iterate, TYPES } from "./call-frames.js";
import { establishedQuietly, establishedStreaming, FakeSocket } from "./fake-socket.js";
import { _2faClient, type HolderInput } from "./generated/corpus.js";
import { failure, listening, welcome } from "./support.js";

const COUNT: ServerStreamSignature = {
  method: "peer/count",
  params: ["u32"],
  yields: "u32",
  error: { ref: "Problem" },
  types: TYPES,
};

function streamFrames(ws: FakeSocket): { stream: number; frame: Frame }[] {
  const types = new Set(["CALL", "CANCEL", "CREDIT"]);
  return ws.sentOn.filter(({ frame }) => types.has(frame.type));
}

beforeEach(() => {
  vi.useFakeTimers();
  FakeSocket.last = undefined;
  FakeSocket.count = 0;
});

afterEach(() => {
  vi.useRealTimers();
});

describe("serverStream", () => {
  it("refuses at the first next() with FAILED_PRECONDITION and nx when WELCOME did not grant streams", async () => {
    const { connection, ws } = await establishedQuietly();
    const refused = await failure(iterate(connection.serverStream(COUNT, [1])).next());
    expect([refused.code, refused.nx]).toEqual([StatusCode.FAILED_PRECONDITION, true]);
    expect(refused.message).toContain("streams");
    expect(streamFrames(ws)).toEqual([]);
    expect(connection.closedWith).toBeUndefined();
  });

  it("sends nothing until the first next(), then CALL with shape 1, and grants each item back once taken", async () => {
    const { connection, ws } = await establishedStreaming();
    const items = iterate(connection.serverStream<number>(COUNT, [3]));
    expect(streamFrames(ws)).toEqual([]);
    const first = items.next();
    const args = encodeData({ tuple: ["u32"] }, {}, [3], "cbor");
    const call = { type: "CALL", method: "peer/count", shape: 1n, data: args };
    expect(streamFrames(ws)).toEqual([{ stream: 2, frame: call }]);
    ws.receive(item(1), 2);
    ws.receive(item(300), 2);
    await expect(first).resolves.toEqual({ done: false, value: 1 });
    expect(streamFrames(ws).slice(1)).toEqual([{ stream: 2, frame: { type: "CREDIT", credit: 1n } }]);
    await expect(items.next()).resolves.toEqual({ done: false, value: 300 });
    expect(streamFrames(ws).at(-1)).toEqual({ stream: 2, frame: { type: "CREDIT", credit: 3n } });
    ws.receive(END, 2);
    await expect(items.next()).resolves.toEqual({ done: true, value: undefined });
    expect(streamFrames(ws)).toHaveLength(3);
  });

  it("reads every item with for await and sends no CANCEL after END", async () => {
    const { connection, ws } = await establishedStreaming();
    const seen: number[] = [];
    const reading = (async () => {
      for await (const value of connection.serverStream<number>(COUNT, [3])) seen.push(value);
    })();
    await vi.advanceTimersByTimeAsync(0);
    for (const value of [1, 2, 3]) ws.receive(item(value), 2);
    ws.receive(END, 2);
    await reading;
    expect(seen).toEqual([1, 2, 3]);
    expect(streamFrames(ws).filter(({ frame }) => frame.type === "CANCEL")).toEqual([]);
  });

  it("ignores the server's CREDIT between items, as the client sends no ITEM on a server stream", async () => {
    const { connection, ws } = await establishedStreaming();
    const items = iterate(connection.serverStream<number>(COUNT, [2]));
    const first = items.next();
    ws.receive(item(1), 2);
    ws.receive({ type: "CREDIT", credit: 2n ** 62n }, 2);
    ws.receive(item(2), 2);
    ws.receive(END, 2);
    await expect(first).resolves.toEqual({ done: false, value: 1 });
    await expect(items.next()).resolves.toEqual({ done: false, value: 2 });
    await expect(items.next()).resolves.toEqual({ done: true, value: undefined });
    expect(connection.closedWith).toBeUndefined();
  });

  it("returns the same iterator from a second [Symbol.asyncIterator]()", async () => {
    const { connection } = await establishedStreaming();
    const stream = connection.serverStream(COUNT, [1]);
    expect(stream[Symbol.asyncIterator]()).toBe(stream[Symbol.asyncIterator]());
  });

  it("keeps a u64 item a bigint", async () => {
    const { connection, ws } = await establishedStreaming();
    const items = iterate(connection.serverStream({ ...COUNT, yields: "u64" }, [1]));
    const next = items.next();
    ws.receive(item(2n ** 64n - 1n, "u64"), 2);
    await expect(next).resolves.toEqual({ done: false, value: 2n ** 64n - 1n });
  });

  it("sends CANCEL once on break, on return(), and on throw(), and nothing after END", async () => {
    const { connection, ws } = await establishedStreaming();
    const reading = (async () => {
      for await (const value of connection.serverStream<number>(COUNT, [3])) if (value === 1) break;
    })();
    await vi.advanceTimersByTimeAsync(0);
    ws.receive(item(1), 2);
    await reading;
    const returned = iterate(connection.serverStream(COUNT, [3]));
    returned.next().catch(() => {});
    await returned.return?.();
    await returned.return?.();
    const thrown = iterate(connection.serverStream(COUNT, [3]));
    thrown.next().catch(() => {});
    const reason = new Error("stop");
    await expect(thrown.throw?.(reason)).rejects.toBe(reason);
    const ended = iterate(connection.serverStream(COUNT, [3]));
    ended.next().catch(() => {});
    ws.receive(END, 8);
    await ended.return?.();
    const cancels = streamFrames(ws).filter(({ frame }) => frame.type === "CANCEL");
    expect(cancels.map(({ stream }) => stream)).toEqual([2, 4, 6]);
  });

  it("sends nothing for return() before the first next(), and then stays done", async () => {
    const { connection, ws } = await establishedStreaming();
    const items = iterate(connection.serverStream(COUNT, [3]));
    await items.return?.();
    await expect(items.next()).resolves.toEqual({ done: true, value: undefined });
    expect(streamFrames(ws)).toEqual([]);
  });

  it("refuses at the first next(), unsent with nx, in the order call does", async () => {
    const { connection, ws } = await establishedStreaming({ limits: { ...welcome().limits, maxCalls: 1n } });
    const first = async (stream: AsyncIterable<unknown>) => failure(iterate(stream).next());
    const aborted = await first(connection.serverStream(COUNT, [1], { signal: AbortSignal.abort(), meta: { A: "x" } }));
    const badMeta = await first(connection.serverStream(COUNT, ["x"], { meta: { A: "x" } }));
    const badArgs = await first(connection.serverStream(COUNT, ["x"]));
    const open = iterate(connection.serverStream(COUNT, [1]));
    open.next().catch(() => {});
    const busy = await first(connection.serverStream(COUNT, [1]));
    const outcomes = [aborted, badMeta, badArgs, busy].map(({ code, nx }) => [code, nx]);
    expect(outcomes).toEqual([
      [StatusCode.CANCELLED, true],
      [StatusCode.INVALID_ARGUMENT, true],
      [StatusCode.INVALID_ARGUMENT, true],
      [StatusCode.RESOURCE_EXHAUSTED, true],
    ]);
    expect(streamFrames(ws).map(({ frame }) => frame.type)).toEqual(["CALL"]);
    const refused = iterate(connection.serverStream(COUNT, ["x"]));
    await failure(refused.next());
    await expect(refused.next()).resolves.toEqual({ done: true, value: undefined });
  });

  it("refuses for missing streams after the abort, deadline, meta and args checks, before max_calls", async () => {
    const { connection, ws } = await establishedQuietly({ limits: { ...welcome().limits, maxCalls: 1n } });
    const first = async (stream: AsyncIterable<unknown>) => failure(iterate(stream).next());
    const aborted = await first(connection.serverStream(COUNT, [1], { signal: AbortSignal.abort() }));
    const late = iterate(connection.serverStream(COUNT, [1], { deadline: 0 }));
    await expect(late.next()).rejects.toBeInstanceOf(RangeError);
    const badMeta = await first(connection.serverStream(COUNT, [1], { meta: { A: "x" } }));
    const badArgs = await first(connection.serverStream(COUNT, ["x"]));
    connection.call({ ...COUNT, returns: "u32" }, [1]).catch(() => {});
    const busy = await first(connection.serverStream(COUNT, [1]));
    expect([aborted, badMeta, badArgs, busy].map(({ code, nx }) => [code, nx])).toEqual([
      [StatusCode.CANCELLED, true],
      [StatusCode.INVALID_ARGUMENT, true],
      [StatusCode.INVALID_ARGUMENT, true],
      [StatusCode.FAILED_PRECONDITION, true],
    ]);
    expect(streamFrames(ws).map(({ frame }) => frame.type)).toEqual(["CALL"]);
    ws.drop(1006);
    await vi.advanceTimersByTimeAsync(0);
    expect((await first(connection.serverStream(COUNT, [1]))).code).toBe(StatusCode.UNAVAILABLE);
  });

  it("rejects the first next() with a RangeError for a deadline that is not a positive number", async () => {
    const { connection } = await establishedStreaming();
    const items = iterate(connection.serverStream(COUNT, [1], { deadline: 0 }));
    await expect(items.next()).rejects.toBeInstanceOf(RangeError);
  });

  it("counts toward max_calls with unary calls", async () => {
    const { connection } = await establishedStreaming({ limits: { ...welcome().limits, maxCalls: 1n } });
    iterate(connection.serverStream(COUNT, [1])).next().catch(() => {});
    const busy = await failure(connection.call({ ...COUNT, returns: "u32" }, [1]));
    expect([busy.code, busy.nx]).toEqual([StatusCode.RESOURCE_EXHAUSTED, true]);
  });

  it("sends CANCEL on abort once the CALL left, rejects CANCELLED, and holds the stream to its end", async () => {
    const { connection, ws } = await establishedStreaming({ limits: { ...welcome().limits, maxCalls: 1n } });
    const controller = new AbortController();
    const items = iterate(connection.serverStream(COUNT, [3], { signal: controller.signal }));
    const next = items.next();
    controller.abort();
    expect(streamFrames(ws).at(-1)).toEqual({ stream: 2, frame: { type: "CANCEL" } });
    const cancelled = await failure(next);
    expect([cancelled.code, cancelled.nx]).toEqual([StatusCode.CANCELLED, false]);
    const busy = await failure(iterate(connection.serverStream(COUNT, [1])).next());
    expect(busy.code).toBe(StatusCode.RESOURCE_EXHAUSTED);
    ws.receive(item(1), 2);
    ws.receive(error(StatusCode.CANCELLED), 2);
    expect(connection.closedWith).toBeUndefined();
    iterate(connection.serverStream(COUNT, [1])).next().catch(() => {});
    expect(streamFrames(ws).at(-1)?.stream).toBe(4);
  });

  it("withdraws a stream aborted before its CALL left, sending nothing, with nx", async () => {
    const { connection, ws } = await establishedStreaming();
    const controller = new AbortController();
    let next: Promise<StatusError> | undefined;
    connection.addEventListener("frame", () => {
      next = failure(iterate(connection.serverStream(COUNT, [1], { signal: controller.signal })).next());
      controller.abort();
    });
    ws.receive({ type: "GOAWAY", code: 7n, msg: "bye" });
    await vi.advanceTimersByTimeAsync(0);
    const cancelled = await (next as Promise<StatusError>);
    expect([cancelled.code, cancelled.nx]).toEqual([StatusCode.CANCELLED, true]);
    expect(streamFrames(ws)).toEqual([]);
  });

  it("counts the deadline from the first next(), then rejects DEADLINE_EXCEEDED and sends CANCEL", async () => {
    const { connection, ws } = await establishedStreaming();
    const items = iterate(connection.serverStream(COUNT, [1], { deadline: 100 }));
    await vi.advanceTimersByTimeAsync(500);
    const next = items.next();
    expect(streamFrames(ws)[0]?.frame).toMatchObject({ type: "CALL", deadline: 100n });
    let settled = false;
    next.then(
      () => (settled = true),
      () => (settled = true),
    );
    await vi.advanceTimersByTimeAsync(99);
    expect(settled).toBe(false);
    await vi.advanceTimersByTimeAsync(1);
    const expired = await failure(next);
    expect([expired.code, expired.nx]).toEqual([StatusCode.DEADLINE_EXCEEDED, false]);
    expect(streamFrames(ws).at(-1)).toEqual({ stream: 2, frame: { type: "CANCEL" } });
  });

  it("rejects with the server's ERROR after the items before it, its detail typed", async () => {
    const { connection, ws } = await establishedStreaming();
    const items = iterate(connection.serverStream(COUNT, [3]));
    const first = items.next();
    ws.receive(item(1), 2);
    const detail = data({ ref: "Problem" }, { reason: "banned" });
    ws.receive(error(StatusCode.PERMISSION_DENIED, { data: detail, nx: true }), 2);
    await expect(first).resolves.toEqual({ done: false, value: 1 });
    const denied = await failure(items.next());
    expect([denied.code, denied.detail, denied.nx]).toEqual([StatusCode.PERMISSION_DENIED, { reason: "banned" }, true]);
    const plain = iterate(connection.serverStream(COUNT, [3]));
    const pending = plain.next();
    ws.receive(error(StatusCode.NOT_FOUND), 4);
    const notFound = await failure(pending);
    expect([notFound.code, notFound.detail, notFound.nx]).toEqual([StatusCode.NOT_FOUND, undefined, false]);
  });

  it("rejects INTERNAL for an ERROR detail that does not decode, sending no CANCEL", async () => {
    const { connection, ws } = await establishedStreaming();
    const items = iterate(connection.serverStream(COUNT, [3]));
    const next = items.next();
    ws.receive(error(StatusCode.NOT_FOUND, { data: new Uint8Array([0xff]) }), 2);
    expect((await failure(next)).code).toBe(StatusCode.INTERNAL);
    expect(streamFrames(ws).map(({ frame }) => frame.type)).toEqual(["CALL"]);
  });

  it("rejects INTERNAL and sends CANCEL for an ITEM that does not decode, after the good items", async () => {
    const { connection, ws } = await establishedStreaming();
    const items = iterate(connection.serverStream(COUNT, [3]));
    const first = items.next();
    ws.receive(item(1), 2);
    ws.receive(item("not a number", "string"), 2);
    await expect(first).resolves.toEqual({ done: false, value: 1 });
    const internal = await failure(items.next());
    expect([internal.code, internal.nx]).toEqual([StatusCode.INTERNAL, false]);
    expect(streamFrames(ws).map(({ frame }) => frame.type)).toEqual(["CALL", "CREDIT", "CANCEL"]);
    expect(connection.closedWith).toBeUndefined();
  });

  it("sends no CREDIT for an item taken after END", async () => {
    const { connection, ws } = await establishedStreaming();
    const items = iterate(connection.serverStream(COUNT, [3]));
    items.next().catch(() => {});
    await vi.advanceTimersByTimeAsync(0);
    ws.receive(item(1), 2);
    ws.receive(item(2), 2);
    ws.receive(END, 2);
    await expect(items.next()).resolves.toEqual({ done: false, value: 2 });
    expect(streamFrames(ws).map(({ frame }) => frame.type)).toEqual(["CALL", "CREDIT"]);
    expect(connection.closedWith).toBeUndefined();
  });

  it("hands END's metadata to onTrailers before done", async () => {
    const { connection, ws } = await establishedStreaming();
    let trailers: unknown;
    const items = iterate(connection.serverStream(COUNT, [3], { onTrailers: (meta) => (trailers = meta) }));
    const next = items.next();
    ws.receive({ type: "END", meta: new Map([["x-n", "3"]]) }, 2);
    await expect(next).resolves.toEqual({ done: true, value: undefined });
    expect(trailers).toEqual(new Map([["x-n", "3"]]));
  });

  it("hands END's metadata to onTrailers only once the items before END are taken", async () => {
    const { connection, ws } = await establishedStreaming();
    let trailers: unknown;
    const items = iterate(connection.serverStream(COUNT, [3], { onTrailers: (meta) => (trailers = meta) }));
    const first = items.next();
    ws.receive(item(1), 2);
    ws.receive(item(2), 2);
    ws.receive({ type: "END", meta: new Map([["x-n", "2"]]) }, 2);
    await expect(first).resolves.toEqual({ done: false, value: 1 });
    await expect(items.next()).resolves.toEqual({ done: false, value: 2 });
    expect(trailers).toBeUndefined();
    await expect(items.next()).resolves.toEqual({ done: true, value: undefined });
    expect(trailers).toEqual(new Map([["x-n", "2"]]));
  });

  it("sends CANCEL when the reader leaves before taking an empty ITEM", async () => {
    const { connection, ws } = await establishedStreaming();
    const items = iterate(connection.serverStream(COUNT, [3]));
    const first = items.next();
    ws.receive(item(1), 2);
    ws.receive({ type: "ITEM", data: new Uint8Array() }, 2);
    await expect(first).resolves.toEqual({ done: false, value: 1 });
    await items.return?.();
    expect(streamFrames(ws).map(({ frame }) => frame.type)).toEqual(["CALL", "CREDIT", "CANCEL"]);
  });

  it("sends no CALL when return() runs while the first next() sets the call up", async () => {
    const { connection, ws } = await establishedStreaming();
    const meta = {
      get "x-a"() {
        void items.return?.();
        return "a";
      },
    };
    const items = iterate(connection.serverStream(COUNT, [3], { meta }));
    await expect(items.next()).resolves.toEqual({ done: true, value: undefined });
    await vi.advanceTimersByTimeAsync(0);
    expect(streamFrames(ws)).toEqual([]);
    const after = iterate(connection.serverStream(COUNT, [3]));
    after.next().catch(() => {});
    expect(streamFrames(ws).map(({ stream }) => stream)).toEqual([2]);
  });

  it("hands a waiting next() the ITEM that shares a message with the call's END or ERROR", async () => {
    for (const terminal of [END, error(StatusCode.NOT_FOUND)]) {
      const { connection, ws } = await establishedStreaming();
      const items = iterate(connection.serverStream(COUNT, [3]));
      const next = items.next();
      ws.receiveTogether({ stream: 2, frame: item(1) }, { stream: 2, frame: terminal });
      await expect(next).resolves.toEqual({ done: false, value: 1 });
      expect(streamFrames(ws).map(({ frame }) => frame.type)).toEqual(["CALL"]);
      expect(connection.closedWith).toBeUndefined();
    }
  });

  it("hands a waiting next() the ITEM that shares a message with CLOSE, then rejects UNAVAILABLE", async () => {
    const { connection, ws } = await establishedStreaming();
    const items = iterate(connection.serverStream(COUNT, [3]));
    const next = items.next();
    ws.receiveTogether({ stream: 2, frame: item(1) }, { stream: 0, frame: { type: "CLOSE", code: 0n } });
    await expect(next).resolves.toEqual({ done: false, value: 1 });
    expect((await failure(items.next())).code).toBe(StatusCode.UNAVAILABLE);
    expect(streamFrames(ws).map(({ frame }) => frame.type)).toEqual(["CALL"]);
  });

  it("rejects with what onTrailers throws", async () => {
    const { connection, ws } = await establishedStreaming();
    const thrown = new Error("trailers");
    const items = iterate(connection.serverStream(COUNT, [3], { onTrailers: () => { throw thrown; } }));
    const next = items.next();
    ws.receive({ type: "END", meta: new Map([["x-n", "3"]]) }, 2);
    await expect(next).rejects.toBe(thrown);
    expect(streamFrames(ws).map(({ frame }) => frame.type)).toEqual(["CALL"]);
    expect(connection.closedWith).toBeUndefined();
  });

  it("rejects open streams UNAVAILABLE when the session ends, and later first pulls with nx", async () => {
    const { connection, ws } = await establishedStreaming();
    const open = iterate(connection.serverStream(COUNT, [3]));
    const next = open.next();
    const later = iterate(connection.serverStream(COUNT, [3]));
    ws.receive({ type: "CLOSE", code: 0n });
    const ended = await failure(next);
    expect([ended.code, ended.nx]).toEqual([StatusCode.UNAVAILABLE, false]);
    const refused = await failure(later.next());
    expect([refused.code, refused.nx]).toEqual([StatusCode.UNAVAILABLE, true]);
  });

  it("rejects UNAVAILABLE with nx a stream whose CALL a close dropped before it left", async () => {
    const { connection, ws } = await establishedStreaming();
    let next: Promise<StatusError> | undefined;
    connection.addEventListener("frame", () => {
      next = failure(iterate(connection.serverStream(COUNT, [1])).next());
      void connection.close();
    });
    ws.receive({ type: "GOAWAY", code: 7n, msg: "bye" });
    await vi.advanceTimersByTimeAsync(0);
    const dropped = await (next as Promise<StatusError>);
    expect([dropped.code, dropped.nx]).toEqual([StatusCode.UNAVAILABLE, true]);
    expect(streamFrames(ws)).toEqual([]);
  });
});

describe("user code that a server stream's first next() runs", () => {
  interface Route {
    readonly name: string;
    readonly arg: object;
    readonly field: string;
    open(connection: Connection, arg: unknown, options: CallOptions): AsyncIterable<unknown>;
  }

  interface Hook {
    readonly name: string;
    readonly option: boolean;
    setUp(route: Route, signal: AbortSignal, touch: () => void): { arg: unknown; options: CallOptions };
  }

  const WATCH: ServerStreamSignature = {
    method: "peer/watch",
    params: [{ ref: "Problem" }],
    yields: "u32",
    types: TYPES,
  };

  const HOLDER: HolderInput = { status: { kind: "Idle" }, new: 1, class: "a", default: false };

  const ROUTES: readonly Route[] = [
    {
      name: "Connection.serverStream",
      arg: { reason: "r" },
      field: "reason",
      open: (connection, arg, options) => connection.serverStream(WATCH, [arg], options),
    },
    {
      name: "the generated proxy",
      arg: HOLDER,
      field: "class",
      open: (connection, arg, options) => new _2faClient(connection).watch(arg as HolderInput, options),
    },
  ];

  function withGetter<T extends object>(value: T, key: string, touch: () => void): T {
    const copy: Record<string, unknown> = Object.fromEntries(Object.entries(value));
    const held = copy[key];
    Object.defineProperty(copy, key, {
      enumerable: true,
      get: () => {
        touch();
        return held;
      },
    });
    return copy as T;
  }

  const HOOKS: readonly Hook[] = [
    {
      name: "an argument getter",
      option: false,
      setUp: (route, signal, touch) => ({ arg: withGetter(route.arg, route.field, touch), options: { signal } }),
    },
    {
      name: "a metadata getter",
      option: true,
      setUp: (route, signal, touch) => ({
        arg: route.arg,
        options: { signal, meta: withGetter({ "x-a": "a" }, "x-a", touch) },
      }),
    },
    {
      name: "the meta option",
      option: true,
      setUp: (route, signal, touch) => ({
        arg: route.arg,
        options: withGetter({ signal, meta: { "x-a": "a" } }, "meta", touch),
      }),
    },
    {
      name: "the signal option",
      option: true,
      setUp: (route, signal, touch) => ({ arg: route.arg, options: withGetter({ signal }, "signal", touch) }),
    },
    {
      name: "the deadline option",
      option: true,
      setUp: (route, signal, touch) => ({
        arg: route.arg,
        options: withGetter({ signal, deadline: 1000 }, "deadline", touch),
      }),
    },
    {
      name: "the onTrailers option",
      option: true,
      setUp: (route, signal, touch) => ({
        arg: route.arg,
        options: withGetter({ signal, onTrailers: () => {} }, "onTrailers", touch),
      }),
    },
    {
      name: "the signal's addEventListener",
      option: false,
      setUp: (route, signal, touch) => ({ arg: route.arg, options: { signal: listening(signal, touch) } }),
    },
  ];

  function throwingAfter(signal: AbortSignal, act: () => void): AbortSignal {
    Object.defineProperty(signal, "addEventListener", {
      value: (...args: Parameters<AbortSignal["addEventListener"]>) => {
        EventTarget.prototype.addEventListener.apply(signal, args);
        act();
        throw new Error("user code");
      },
    });
    return signal;
  }

  async function oneCall() {
    return establishedStreaming({ limits: { ...welcome().limits, maxCalls: 1n } });
  }

  async function expectNothingSentAndSlotFree(connection: Connection, ws: FakeSocket, route: Route) {
    await vi.advanceTimersByTimeAsync(0);
    expect(streamFrames(ws)).toEqual([]);
    iterate(route.open(connection, route.arg, {})).next().catch(() => {});
    expect(streamFrames(ws).map(({ stream, frame }) => [stream, frame.type])).toEqual([[2, "CALL"]]);
  }

  for (const route of ROUTES) {
    for (const hook of HOOKS) {
      it(`${route.name}: rejects the first next() with what ${hook.name} throws, then is done`, async () => {
        const { connection, ws } = await oneCall();
        const thrown = new Error("user code");
        const { arg, options } = hook.setUp(route, new AbortController().signal, () => {
          throw thrown;
        });
        const items = iterate(route.open(connection, arg, options));
        let next: Promise<IteratorResult<unknown>> | undefined;
        expect(() => {
          next = items.next();
        }).not.toThrow();
        await expect(next).rejects.toBe(thrown);
        await expect(items.next()).resolves.toEqual({ done: true, value: undefined });
        await expectNothingSentAndSlotFree(connection, ws, route);
      });

      it(`${route.name}: sends no CALL when ${hook.name} calls return(), and is done`, async () => {
        const { connection, ws } = await oneCall();
        const { arg, options } = hook.setUp(route, new AbortController().signal, () => void items.return?.());
        const items = iterate(route.open(connection, arg, options));
        await expect(items.next()).resolves.toEqual({ done: true, value: undefined });
        await expectNothingSentAndSlotFree(connection, ws, route);
      });

      it(`${route.name}: rejects the first next() CANCELLED with nx when ${hook.name} aborts the signal`, async () => {
        const { connection, ws } = await oneCall();
        const controller = new AbortController();
        const { arg, options } = hook.setUp(route, controller.signal, () => controller.abort());
        const cancelled = await failure(iterate(route.open(connection, arg, options)).next());
        expect([cancelled.code, cancelled.nx]).toEqual([StatusCode.CANCELLED, true]);
        await expectNothingSentAndSlotFree(connection, ws, route);
      });

      it(
        `${route.name}: rejects the first next() UNAVAILABLE nx when ${hook.name} closes the connection, and is done`,
        async () => {
          const { connection, ws } = await oneCall();
          const { arg, options } = hook.setUp(route, new AbortController().signal, () => void connection.close());
          const items = iterate(route.open(connection, arg, options));
          const closed = await failure(items.next());
          expect([closed.code, closed.nx]).toEqual([StatusCode.UNAVAILABLE, true]);
          await expect(items.next()).resolves.toEqual({ done: true, value: undefined });
          expect(streamFrames(ws)).toEqual([]);
        },
      );

      if (!hook.option) continue;
      it(`${route.name}: reads ${hook.name} once, through the stream's END`, async () => {
        const { connection, ws } = await establishedStreaming();
        let reads = 0;
        const { arg, options } = hook.setUp(route, new AbortController().signal, () => void reads++);
        const items = iterate(route.open(connection, arg, options));
        const next = items.next();
        ws.receive({ type: "END", meta: new Map([["x-n", "1"]]) }, 2);
        await expect(next).resolves.toEqual({ done: true, value: undefined });
        expect(reads).toBe(1);
      });
    }

    it(`${route.name}: keeps CANCELLED with nx when addEventListener aborts the signal and then throws`, async () => {
      const { connection, ws } = await oneCall();
      const controller = new AbortController();
      const signal = throwingAfter(controller.signal, () => controller.abort());
      const items = iterate(route.open(connection, route.arg, { signal }));
      const cancelled = await failure(items.next());
      expect([cancelled.code, cancelled.nx]).toEqual([StatusCode.CANCELLED, true]);
      await expect(items.next()).resolves.toEqual({ done: true, value: undefined });
      await expectNothingSentAndSlotFree(connection, ws, route);
    });

    it(`${route.name}: keeps UNAVAILABLE with nx when addEventListener closes the session, then throws`, async () => {
      const { connection, ws } = await oneCall();
      const signal = throwingAfter(new AbortController().signal, () => void connection.close());
      const items = iterate(route.open(connection, route.arg, { signal }));
      const closed = await failure(items.next());
      expect([closed.code, closed.nx]).toEqual([StatusCode.UNAVAILABLE, true]);
      await expect(items.next()).resolves.toEqual({ done: true, value: undefined });
      expect(streamFrames(ws)).toEqual([]);
    });

    it(`${route.name}: keeps CANCELLED when addEventListener sends the CALL, aborts, and then throws`, async () => {
      const { connection, ws } = await establishedStreaming();
      const controller = new AbortController();
      const signal = throwingAfter(controller.signal, () => {
        iterate(route.open(connection, route.arg, {})).next().catch(() => {});
        controller.abort();
      });
      const items = iterate(route.open(connection, route.arg, { signal }));
      const cancelled = await failure(items.next());
      expect([cancelled.code, cancelled.nx]).toEqual([StatusCode.CANCELLED, false]);
      const onFirst = streamFrames(ws).filter(({ stream }) => stream === 2);
      expect(onFirst.map(({ frame }) => frame.type)).toEqual(["CALL", "CANCEL"]);
      await expect(items.next()).resolves.toEqual({ done: true, value: undefined });
    });
  }
});

describe("server streams in the call table", () => {
  function host(startingCredit = 1_048_575) {
    const handle: { id: number | undefined } = { id: undefined };
    const sent: Frame[] = [];
    let flushed = 0;
    const calls = new Calls({
      codec: "cbor",
      dataLimits: DEFAULT_DATA_LIMITS,
      startingCredit,
      maxCalls: 100n,
      ended: false,
      sequenced: false,
      streams: true,
      open: () => handle,
      send: (_, frame) => void sent.push(frame),
      withdraw: () => false,
      flush: () => void flushed++,
      now: () => 0,
      sendWindow: () => undefined,
      defer: (task) => task(),
    });
    return { calls, handle, sent, flushed: () => flushed };
  }

  it("holds the server's unread ITEMs in at most twice the host's starting credit", async () => {
    const credit = 65_535;
    const { calls, handle } = host(credit);
    const flows = vi.spyOn(Inflow.prototype, "item");
    try {
      const items = iterate(calls.serverStream(COUNT, [1]));
      void items.next();
      handle.id = 2;
      calls.opened(handle);
      const one: Frame = { type: "ITEM", data: new Uint8Array([1]) };
      for (let n = 0; n < credit; n++) calls.receive(2, one);
      const flow = flows.mock.contexts[0] as Inflow;
      expect(flow.reserved).toBeLessThanOrEqual(2 * credit);
    } finally {
      flows.mockRestore();
    }
  });

  it("flushes once the stream is recorded, and closes the session for a RESULT on it", async () => {
    const { calls, handle, flushed } = host();
    const items = iterate(calls.serverStream(COUNT, [1]));
    expect(flushed()).toBe(0);
    const next = items.next();
    expect(flushed()).toBe(1);
    handle.id = 2;
    calls.opened(handle);
    expect(calls.receive(2, { type: "RESULT", data: data("u32", 1) })).toBe("protocol_error");
    expect(calls.receive(2, item(1))).toBe("handled");
    await expect(next).resolves.toEqual({ done: false, value: 1 });
  });

  it("ignores ITEM and END on a stream cancelled by its reader, until its terminal frame", async () => {
    const { calls, handle, sent } = host();
    const items = iterate(calls.serverStream(COUNT, [1]));
    items.next().catch(() => {});
    handle.id = 2;
    calls.opened(handle);
    await items.return?.();
    expect(sent).toEqual([{ type: "CANCEL" }]);
    expect(calls.receive(2, item(1))).toBe("ignored");
    expect(calls.receive(2, END)).toBe("handled");
    expect(calls.receive(2, END)).toBe("ignored");
  });

  it("closes the session for an ITEM or END on a unary call", () => {
    const { calls, handle } = host();
    void calls.call({ ...COUNT, returns: "u32" }, [1]).catch(() => {});
    handle.id = 2;
    calls.opened(handle);
    expect([calls.receive(2, item(1)), calls.receive(2, END)]).toEqual(["protocol_error", "protocol_error"]);
  });

  it("builds its failures as outgoing failures", async () => {
    const { calls } = host();
    const refused = await failure(iterate(calls.serverStream(COUNT, ["x"])).next());
    expect(refused).toBeInstanceOf(StatusError);
    const { isRuntimeFailure } = await import("../src/errors.js");
    expect(isRuntimeFailure(refused)).toBe(true);
  });
});
