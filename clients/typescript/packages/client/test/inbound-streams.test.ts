import { describe, expect, it } from "vitest";
import { EncodeError, StatusCode, StatusError } from "../src/index.js";
import {
  type BidiStreamSignature,
  type CallSignature,
  type ClientStreamSignature,
  Handlers,
  type ServerStreamSignature,
} from "../src/generated/index.js";
import { decodeData, DEFAULT_DATA_LIMITS, encodeData, type Frame } from "../src/wire/index.js";
import type { Inflow } from "../src/streams.js";
import { call, flush, harness, type Sent } from "./inbound-harness.js";

const FEED: ServerStreamSignature = { method: "chat/feed", params: ["u32"], yields: "u32", types: {} };
const CONFIRM: CallSignature = { method: "chat/confirm", params: ["string"], returns: "bool", types: {} };

function feedCall(shape = 1n) {
  return call("chat/feed", ["u32"], [0], { shape });
}

function types(sent: readonly Sent[]): Frame["type"][] {
  return sent.map(({ frame }) => frame.type);
}

function items(sent: readonly Sent[]): unknown[] {
  return sent.flatMap(({ frame }) =>
    frame.type === "ITEM" ? [decodeData("u32", {}, frame.data, "cbor")] : [],
  );
}

function errorOf(sent: Sent | undefined) {
  expect(sent?.frame.type).toBe("ERROR");
  const frame = sent?.frame as Extract<Frame, { type: "ERROR" }>;
  return { code: Number(frame.code), msg: frame.msg, nx: frame.nx ?? false };
}

async function* counting(...values: unknown[]): AsyncGenerator<unknown> {
  for (const value of values) yield value;
}

describe("a server-stream handler", () => {
  it("sends each value as an ITEM, pulling the next only once the ITEM has left, then END", async () => {
    const pulled: number[] = [];
    async function* source(): AsyncGenerator<unknown> {
      for (const value of [1, 2, 3]) {
        pulled.push(value);
        yield value;
      }
    }
    const { inbound, sent } = harness(new Handlers().serverStream(FEED, () => source()));
    inbound.receive(1, feedCall());
    await flush();
    expect([items(sent), pulled]).toEqual([[1], [1]]);
    await flush();
    expect(pulled).toEqual([1]);
    inbound.left(1);
    await flush();
    expect([items(sent), pulled]).toEqual([[1, 2], [1, 2]]);
    inbound.left(1);
    await flush();
    inbound.left(1);
    await flush();
    expect([items(sent), types(sent)]).toEqual([[1, 2, 3], ["ITEM", "ITEM", "ITEM", "END"]]);
  });

  it("hands the handler the decoded arguments and its context", async () => {
    const seen: unknown[] = [];
    const handlers = new Handlers().serverStream(FEED, (args, context) => {
      seen.push(args, context.signal.aborted, context.deadline);
      return [];
    });
    const { inbound } = harness(handlers);
    inbound.receive(1, call("chat/feed", ["u32"], [7], { shape: 1n, deadline: 500n }));
    await flush();
    expect(seen).toEqual([[7], false, 500]);
  });

  it("takes an array, or any iterable", async () => {
    const { inbound, sent } = harness(new Handlers().serverStream(FEED, () => [4, 5]));
    inbound.receive(1, feedCall());
    await flush();
    inbound.left(1);
    await flush();
    inbound.left(1);
    await flush();
    expect([items(sent), types(sent).at(-1)]).toEqual([[4, 5], "END"]);
  });

  it("frees its max_calls place once END is sent", async () => {
    const { inbound, sent } = harness(new Handlers().serverStream(FEED, () => []), { maxCalls: 1n });
    inbound.receive(1, feedCall());
    await flush();
    inbound.receive(3, feedCall());
    await flush();
    expect(sent.map(({ stream, frame }) => [stream, frame.type])).toEqual([
      [1, "END"],
      [3, "END"],
    ]);
  });

  it("answers INTERNAL, logged, when the handler returns a promise, a number or nothing", async () => {
    for (const value of [Promise.resolve([1]), 7, undefined, null]) {
      const { inbound, sent, warnings } = harness(new Handlers().serverStream(FEED, () => value as never));
      inbound.receive(1, feedCall());
      await flush();
      expect(errorOf(sent[0])).toEqual({ code: StatusCode.INTERNAL, msg: "internal error", nx: false });
      expect(warnings).toEqual(["pavia: CALL chat/feed failed: TypeError"]);
      expect(sent).toHaveLength(1);
    }
  });

  it("throws a value that does not encode into the generator, which goes on", async () => {
    const caught: unknown[] = [];
    async function* source(): AsyncGenerator<unknown> {
      try {
        yield "x";
      } catch (error) {
        caught.push(error);
      }
      yield 3;
    }
    const { inbound, sent } = harness(new Handlers().serverStream(FEED, () => source()));
    inbound.receive(1, feedCall());
    await flush();
    inbound.left(1);
    await flush();
    inbound.left(1);
    await flush();
    expect(caught[0]).toBeInstanceOf(StatusError);
    expect([items(sent), types(sent)]).toEqual([[3], ["ITEM", "END"]]);
  });

  it("answers INTERNAL when the generator rethrows what the runtime refused", async () => {
    async function* source(): AsyncGenerator<unknown> {
      yield "x";
    }
    const { inbound, sent } = harness(new Handlers().serverStream(FEED, () => source()));
    inbound.receive(1, feedCall());
    await flush();
    expect(sent).toHaveLength(1);
    expect(errorOf(sent[0])).toEqual({ code: StatusCode.INTERNAL, msg: "internal error", nx: false });
  });

  it("parks an ITEM the session refuses for credit until a CREDIT arrives", async () => {
    const { inbound, sent, state } = harness(new Handlers().serverStream(FEED, () => counting(9)));
    state.refuse = () => new EncodeError("no_credit");
    state.window = 0;
    inbound.receive(1, feedCall());
    await flush();
    expect(sent).toEqual([]);
    state.refuse = undefined;
    state.window = 1;
    expect(inbound.receive(1, { type: "CREDIT", credit: 1n })).toBe("handled");
    await flush();
    expect(items(sent)).toEqual([9]);
  });

  it("answers a StatusError the generator throws after the items it sent", async () => {
    async function* source(): AsyncGenerator<unknown> {
      yield 1;
      yield 2;
      throw new StatusError(StatusCode.NOT_FOUND, "gone");
    }
    const { inbound, sent } = harness(new Handlers().serverStream(FEED, () => source()));
    inbound.receive(1, feedCall());
    for (let round = 0; round < 3; round++) {
      await flush();
      inbound.left(1);
    }
    await flush();
    expect(types(sent)).toEqual(["ITEM", "ITEM", "ERROR"]);
    expect(errorOf(sent[2])).toEqual({ code: StatusCode.NOT_FOUND, msg: "gone", nx: false });
  });

  it("answers a handler that throws before returning as a thrown handler error", async () => {
    const handlers = new Handlers().serverStream(FEED, () => {
      throw new StatusError(StatusCode.PERMISSION_DENIED, "no");
    });
    const { inbound, sent } = harness(handlers);
    inbound.receive(1, feedCall());
    await flush();
    expect(errorOf(sent[0])).toEqual({ code: StatusCode.PERMISSION_DENIED, msg: "no", nx: false });
  });

  it("answers a first next() that rejects as a thrown handler error", async () => {
    async function* source(): AsyncGenerator<unknown> {
      yield await Promise.reject(new StatusError(StatusCode.ABORTED, "early"));
    }
    const { inbound, sent } = harness(new Handlers().serverStream(FEED, () => source()));
    inbound.receive(1, feedCall());
    await flush();
    expect(errorOf(sent[0])).toEqual({ code: StatusCode.ABORTED, msg: "early", nx: false });
  });

  it("refuses a call of another shape with INVALID_ARGUMENT and nx, and a stream call to a unary method", async () => {
    const handlers = new Handlers().serverStream(FEED, () => []).call(CONFIRM, () => true);
    const { inbound, sent } = harness(handlers);
    inbound.receive(1, feedCall(0n));
    inbound.receive(3, feedCall(2n));
    inbound.receive(5, feedCall(3n));
    inbound.receive(7, call("chat/confirm", ["string"], ["x"], { shape: 1n }));
    await flush();
    expect(sent.map(({ stream }) => stream)).toEqual([1, 3, 5, 7]);
    for (const entry of sent) {
      expect(errorOf(entry)).toMatchObject({ code: StatusCode.INVALID_ARGUMENT, nx: true });
    }
  });

  it("ignores a CREDIT on a call that has no ITEMs to send", async () => {
    const { inbound } = harness(new Handlers().call(CONFIRM, () => new Promise(() => {})));
    inbound.receive(1, call("chat/confirm", ["string"], ["x"]));
    await flush();
    expect(inbound.receive(1, { type: "CREDIT", credit: 1n })).toBe("ignored");
  });
});

interface Held {
  readonly iterable: AsyncIterable<unknown>;
  readonly signals: AbortSignal[];
  pulls: number;
  returns: number;
  yields(value: unknown): void;
  finishReturn(): void;
}

function held(): Held {
  const state: Held = {
    signals: [],
    pulls: 0,
    returns: 0,
    yields: () => {},
    finishReturn: () => {},
    iterable: {
      [Symbol.asyncIterator]: () => ({
        next: () =>
          new Promise<IteratorResult<unknown>>((resolve) => {
            state.pulls++;
            state.yields = (value) => resolve({ done: false, value });
          }),
        return: () =>
          new Promise<IteratorResult<unknown>>((resolve) => {
            state.returns++;
            state.finishReturn = () => resolve({ done: true, value: undefined });
          }),
      }),
    },
  };
  return state;
}

describe("a server-stream call that is stopped", () => {
  function stoppable(extra: Parameters<typeof harness>[1] = {}) {
    const source = held();
    const handlers = new Handlers().serverStream(FEED, (_args, context) => {
      source.signals.push(context.signal);
      return source.iterable;
    });
    return { source, ...harness(handlers, extra) };
  }

  it("aborts and drops its unsent frames at a CANCEL, answering CANCELLED once return() settles", async () => {
    const { source, inbound, sent, discards } = stoppable({ maxCalls: 1n });
    inbound.receive(1, feedCall());
    await flush();
    expect(source.pulls).toBe(1);
    inbound.receive(1, { type: "CANCEL" });
    source.yields(1);
    await flush();
    expect([source.signals[0]?.aborted, source.returns, sent]).toEqual([true, 1, []]);
    inbound.receive(3, feedCall());
    await flush();
    expect(errorOf(sent[0])).toMatchObject({ code: StatusCode.RESOURCE_EXHAUSTED, nx: true });
    source.finishReturn();
    await flush();
    expect(sent).toHaveLength(2);
    expect(errorOf(sent[1])).toEqual({ code: StatusCode.CANCELLED, msg: "cancelled", nx: false });
    expect(sent[1]?.stream).toBe(1);
    expect(discards).toEqual([{ stream: 1, sentBefore: 0 }]);
  });

  it("waits for the pull in flight as well as return(), then frees the slot", async () => {
    const { source, inbound, sent } = stoppable({ maxCalls: 1n });
    inbound.receive(1, feedCall());
    await flush();
    inbound.receive(1, { type: "CANCEL" });
    await flush();
    source.finishReturn();
    await flush();
    expect(sent).toEqual([]);
    source.yields(1);
    await flush();
    expect(types(sent)).toEqual(["ERROR"]);
    inbound.receive(3, feedCall());
    await flush();
    expect(sent.map(({ stream }) => stream)).toEqual([1]);
  });

  it("answers DEADLINE_EXCEEDED once the call's deadline passes", async () => {
    const { source, inbound, sent, state } = stoppable();
    inbound.receive(1, call("chat/feed", ["u32"], [0], { shape: 1n, deadline: 100n }));
    await flush();
    expect(inbound.pollTimeout()).toBe(100);
    state.clock = 100;
    inbound.expire(100);
    source.yields(1);
    await flush();
    source.finishReturn();
    await flush();
    expect(source.signals[0]?.aborted).toBe(true);
    expect(errorOf(sent[0])).toEqual({ code: StatusCode.DEADLINE_EXCEEDED, msg: "deadline exceeded", nx: false });
  });

  it("answers at once, and never starts the handler, for a CANCEL before it started", async () => {
    let started = 0;
    const { inbound, sent, discards } = harness(
      new Handlers().serverStream(FEED, () => {
        started++;
        return [];
      }),
    );
    inbound.receive(1, feedCall());
    inbound.receive(1, { type: "CANCEL" });
    await flush();
    expect([started, types(sent), discards]).toEqual([0, ["ERROR"], []]);
    expect(errorOf(sent[0])).toMatchObject({ code: StatusCode.CANCELLED });
  });

  it("aborts the signal with UNAVAILABLE and stops the iterator when the session ends, sending nothing", async () => {
    const { source, inbound, sent } = stoppable();
    inbound.receive(1, feedCall());
    await flush();
    inbound.end();
    await flush();
    expect(source.signals[0]?.aborted).toBe(true);
    expect((source.signals[0]?.reason as StatusError).code).toBe(StatusCode.UNAVAILABLE);
    expect(source.returns).toBe(1);
    source.finishReturn();
    source.yields(1);
    await flush();
    expect(sent).toEqual([]);
  });

  it("ignores a CREDIT and a second CANCEL while it waits to be answered", async () => {
    const { source, inbound, sent } = stoppable();
    inbound.receive(1, feedCall());
    await flush();
    inbound.receive(1, { type: "CANCEL" });
    expect(inbound.receive(1, { type: "CREDIT", credit: 1n })).toBe("handled");
    inbound.receive(1, { type: "CANCEL" });
    await flush();
    source.finishReturn();
    source.yields(1);
    await flush();
    expect(types(sent)).toEqual(["ERROR"]);
  });
});

const UPLOAD: ClientStreamSignature = { method: "chat/upload", params: [], accepts: "u32", returns: "u32", types: {} };

function uploadCall(shape = 2n) {
  return call("chat/upload", [], [], { shape });
}

function item(value: unknown, type: "u32" | "string" = "u32"): Frame {
  return { type: "ITEM", data: encodeData(type, {}, value, "cbor") };
}

function credits(sent: readonly Sent[]): bigint[] {
  return sent.flatMap(({ frame }) => (frame.type === "CREDIT" ? [frame.credit] : []));
}

function resultOf(sent: readonly Sent[]): unknown {
  const frame = sent.find((entry) => entry.frame.type === "RESULT")?.frame;
  return frame?.type === "RESULT" ? decodeData("u32", {}, frame.data, "cbor") : undefined;
}

function gate() {
  let open: () => void = () => {};
  const passed = new Promise<void>((resolve) => {
    open = resolve;
  });
  return { passed, open };
}

describe("a client-stream handler", () => {
  it("holds unread ITEMs in at most twice the host's starting credit", async () => {
    const credit = 65_535;
    const seen: Inflow[] = [];
    const handlers = new Handlers().clientStream(UPLOAD, (_args, items) => {
      seen.push(items as Inflow);
      return new Promise(() => {});
    });
    const { inbound } = harness(handlers, {}, "cbor", DEFAULT_DATA_LIMITS, credit);
    inbound.receive(1, uploadCall());
    await flush();
    const one: Frame = { type: "ITEM", data: new Uint8Array([1]) };
    for (let n = 0; n < credit; n++) inbound.receive(1, one);
    expect(seen).toHaveLength(1);
    expect(seen[0]?.reserved).toBeLessThanOrEqual(2 * credit);
  });

  it("reads the items in order and grants one CREDIT per item it takes, then answers RESULT after END", async () => {
    const seen: unknown[] = [];
    const handlers = new Handlers().clientStream(UPLOAD, async (_args, items) => {
      for await (const value of items) seen.push(value);
      return seen.length;
    });
    const { inbound, sent } = harness(handlers);
    inbound.receive(1, uploadCall());
    await flush();
    for (let n = 0; n < 10; n++) inbound.receive(1, item(n));
    inbound.receive(1, { type: "END" });
    for (let round = 0; round < 5; round++) await flush();
    expect(seen).toEqual([0, 1, 2, 3, 4, 5, 6, 7, 8, 9]);
    expect(credits(sent)).toEqual(Array.from({ length: 10 }, () => 1n));
    expect([types(sent).at(-1), resultOf(sent)]).toEqual(["RESULT", 10]);
  });

  it("grants nothing for items it has not taken", async () => {
    const hold = gate();
    const handlers = new Handlers().clientStream(UPLOAD, async (_args, items) => {
      const iterator = items[Symbol.asyncIterator]();
      await iterator.next();
      await iterator.next();
      await hold.passed;
      return 0;
    });
    const { inbound, sent } = harness(handlers);
    inbound.receive(1, uploadCall());
    await flush();
    for (let n = 0; n < 5; n++) inbound.receive(1, item(n));
    await flush();
    expect(credits(sent)).toEqual([1n, 1n]);
  });

  it("holds the items that arrive before the handler has started", async () => {
    const seen: unknown[] = [];
    const handlers = new Handlers().clientStream(UPLOAD, async (_args, items) => {
      for await (const value of items) seen.push(value);
      return 1;
    });
    const { inbound, sent } = harness(handlers);
    inbound.receive(1, uploadCall());
    inbound.receive(1, item(4));
    inbound.receive(1, item(5));
    inbound.receive(1, { type: "END" });
    expect(sent).toEqual([]);
    await flush();
    expect([seen, credits(sent)]).toEqual([[4, 5], [1n, 1n]]);
    expect(resultOf(sent)).toBe(1);
  });

  it("answers RESULT at once when the handler resolves before END, and ignores the frames after it", async () => {
    const handlers = new Handlers().clientStream(UPLOAD, () => 7);
    const { inbound, sent } = harness(handlers, { maxCalls: 1n });
    inbound.receive(1, uploadCall());
    inbound.receive(1, item(1));
    await flush();
    expect([types(sent), resultOf(sent)]).toEqual([["RESULT"], 7]);
    expect(inbound.receive(1, item(2))).toBe("ignored");
    expect(inbound.receive(1, { type: "END" })).toBe("ignored");
    expect(types(sent)).toEqual(["RESULT"]);
    inbound.receive(3, uploadCall());
    await flush();
    expect(sent.map(({ stream }) => stream)).toEqual([1, 3]);
  });

  const stoppers = {
    "break after one item": async (items: AsyncIterator<unknown>) => {
      await items.next();
      await items.return?.();
    },
    "items.return()": async (items: AsyncIterator<unknown>) => {
      await items.return?.();
    },
    "items.throw()": async (items: AsyncIterator<unknown>) => {
      await items.throw?.(new Error("stop")).catch(() => undefined);
    },
  };

  it.each(Object.entries(stoppers))(
    "drains the items it will not read after %s: one CREDIT of their bytes, one per later message, and still answers",
    async (name, stopReading) => {
      const before = gate();
      const after = gate();
      const handlers = new Handlers().clientStream(UPLOAD, async (_args, items) => {
        await before.passed;
        await stopReading(items[Symbol.asyncIterator]());
        await after.passed;
        return 5;
      });
      const { inbound, sent } = harness(handlers);
      inbound.receive(1, uploadCall());
      await flush();
      for (let n = 0; n < 3; n++) inbound.receive(1, item(n));
      before.open();
      await flush();
      const taken = name === "break after one item" ? [1n, 2n] : [3n];
      expect(credits(sent)).toEqual(taken);
      inbound.receive(1, item(9));
      inbound.receive(1, item("not a number", "string"));
      await flush();
      expect(credits(sent)).toEqual([...taken, 14n]);
      expect(resultOf(sent)).toBeUndefined();
      after.open();
      await flush();
      expect([types(sent).at(-1), resultOf(sent)]).toEqual(["RESULT", 5]);
    },
  );

  it("answers INVALID_ARGUMENT without nx for an ITEM that does not decode, rejecting the handler's pull", async () => {
    const outcome: unknown[] = [];
    const handlers = new Handlers().clientStream(UPLOAD, async (_args, items) => {
      try {
        for await (const value of items) outcome.push(value);
      } catch (error) {
        outcome.push(error);
        throw error;
      }
      return 0;
    });
    const { inbound, sent } = harness(handlers);
    inbound.receive(1, uploadCall());
    await flush();
    inbound.receive(1, item(1));
    inbound.receive(1, item("no", "string"));
    inbound.receive(1, item(3));
    await flush();
    expect(outcome[0]).toBe(1);
    expect(outcome[1]).toBeInstanceOf(StatusError);
    expect(types(sent).at(-1)).toBe("ERROR");
    expect(errorOf(sent.at(-1))).toMatchObject({ code: StatusCode.INVALID_ARGUMENT, nx: false });
  });

  it("rejects a waiting items.next() on CANCEL and answers CANCELLED once the handler settles", async () => {
    const outcome: unknown[] = [];
    const handlers = new Handlers().clientStream(UPLOAD, async (_args, items) => {
      try {
        for await (const value of items) outcome.push(value);
      } catch (error) {
        outcome.push(error);
      }
      return 0;
    });
    const { inbound, sent } = harness(handlers);
    inbound.receive(1, uploadCall());
    await flush();
    inbound.receive(1, { type: "CANCEL" });
    await flush();
    expect((outcome[0] as StatusError).code).toBe(StatusCode.CANCELLED);
    expect(errorOf(sent[0])).toMatchObject({ code: StatusCode.CANCELLED, nx: false });
  });

  it("rejects a waiting items.next() with UNAVAILABLE when the session ends, sending nothing", async () => {
    const outcome: unknown[] = [];
    const handlers = new Handlers().clientStream(UPLOAD, async (_args, items) => {
      try {
        for await (const value of items) outcome.push(value);
      } catch (error) {
        outcome.push(error);
      }
      return 0;
    });
    const { inbound, sent } = harness(handlers);
    inbound.receive(1, uploadCall());
    await flush();
    inbound.end();
    await flush();
    expect((outcome[0] as StatusError).code).toBe(StatusCode.UNAVAILABLE);
    expect(sent).toEqual([]);
  });

  it("refuses a CALL of another shape with INVALID_ARGUMENT and nx", async () => {
    const { inbound, sent } = harness(new Handlers().clientStream(UPLOAD, () => 0));
    for (const [at, shape] of [0n, 1n, 3n].entries()) inbound.receive(1 + at * 2, uploadCall(shape));
    await flush();
    expect(sent).toHaveLength(3);
    for (const entry of sent) expect(errorOf(entry)).toMatchObject({ code: StatusCode.INVALID_ARGUMENT, nx: true });
  });
});

const CHAT: BidiStreamSignature = { method: "chat/talk", params: [], accepts: "u32", yields: "u32", types: {} };

function talkCall(shape = 3n) {
  return call("chat/talk", [], [], { shape });
}

async function pump(inbound: { left(stream: number): void }, rounds = 12): Promise<void> {
  for (let round = 0; round < rounds; round++) {
    await flush();
    inbound.left(1);
  }
  await flush();
}

function echo(): Handlers {
  return new Handlers().bidiStream(CHAT, async function* (_args, items) {
    for await (const value of items) yield value;
  });
}

describe("a bidirectional handler", () => {
  it("echoes the items it reads, granting CREDIT for each and ending with END", async () => {
    const { inbound, sent } = harness(echo());
    inbound.receive(1, talkCall());
    await flush();
    for (const value of [4, 5, 6]) inbound.receive(1, item(value));
    inbound.receive(1, { type: "END" });
    await pump(inbound);
    expect(items(sent)).toEqual([4, 5, 6]);
    expect(credits(sent)).toEqual([1n, 1n, 1n]);
    expect(types(sent).at(-1)).toBe("END");
    expect(types(sent).filter((type) => type === "END")).toHaveLength(1);
  });

  it("frees the call once the caller's END came before its own", async () => {
    const { inbound, sent } = harness(echo(), { maxCalls: 1n });
    inbound.receive(1, talkCall());
    await flush();
    inbound.receive(1, { type: "END" });
    await pump(inbound);
    inbound.receive(3, talkCall());
    await flush();
    expect(sent.map(({ stream, frame }) => [stream, frame.type])).toEqual([[1, "END"]]);
  });

  it("discards the ITEMs it never read when its own END completes the call, granting nothing", async () => {
    const kept: AsyncIterable<unknown>[] = [];
    const handlers = new Handlers().bidiStream(CHAT, async function* (_args, items) {
      kept.push(items);
      yield 1;
    });
    const { inbound, sent } = harness(handlers, { maxCalls: 1n });
    inbound.receive(1, talkCall());
    await flush();
    inbound.receive(1, item(7));
    inbound.receive(1, item(8));
    inbound.receive(1, { type: "END" });
    await pump(inbound);
    expect(types(sent)).toEqual(["ITEM", "END"]);
    const unread = kept[0]?.[Symbol.asyncIterator]();
    await expect(unread?.next()).resolves.toEqual({ done: true, value: undefined });
    inbound.receive(3, talkCall());
    await flush();
    expect(sent.slice(2).map(({ stream, frame }) => [stream, frame.type])).toEqual([[3, "ITEM"]]);
  });

  function ending(): Handlers {
    return new Handlers().bidiStream(CHAT, async function* () {
      yield 1;
    });
  }

  async function ended(extra: Parameters<typeof harness>[1] = {}) {
    const opened = harness(ending(), extra);
    opened.inbound.receive(1, talkCall());
    await flush();
    for (const value of [7, 8, 9]) opened.inbound.receive(1, item(value));
    opened.inbound.left(1);
    await flush();
    return opened;
  }

  it("grants the bytes it holds in one CREDIT at its own END, then a later message's ITEMs in one", async () => {
    const { inbound, sent } = await ended();
    expect(types(sent)).toEqual(["ITEM", "END", "CREDIT"]);
    expect(credits(sent)).toEqual([3n]);
    inbound.receive(1, item(10));
    inbound.receive(1, { type: "ITEM", data: new Uint8Array() });
    inbound.receive(1, item(11));
    inbound.receive(1, item("not a number", "string"));
    await flush();
    expect(credits(sent)).toEqual([3n, 15n]);
    expect(sent.some(({ frame }) => frame.type === "ERROR")).toBe(false);
  });

  it("grants the ITEMs of one message after its END in one CREDIT, and each later message its own", async () => {
    const { inbound, sent } = await ended();
    for (const value of [10, 11, 12]) inbound.receive(1, item(value));
    await flush();
    expect(credits(sent)).toEqual([3n, 3n]);
    inbound.receive(1, item(13));
    await flush();
    expect(credits(sent)).toEqual([3n, 3n, 1n]);
  });

  it("grants nothing for ITEMs that come with the caller's END in one message after its own END", async () => {
    const { inbound, sent } = await ended({ maxCalls: 1n });
    const before = sent.length;
    inbound.receive(1, item(10));
    inbound.receive(1, item(11));
    inbound.receive(1, { type: "END" });
    await flush();
    expect(sent).toHaveLength(before);
    inbound.receive(3, talkCall());
    await flush();
    expect(sent.slice(before).map(({ stream, frame }) => [stream, frame.type])).toEqual([[3, "ITEM"]]);
  });

  it("keeps its max_calls place until the caller's END, which sends nothing", async () => {
    const { inbound, sent } = await ended({ maxCalls: 1n });
    const before = sent.length;
    inbound.receive(3, talkCall());
    await flush();
    expect(errorOf(sent[before])).toMatchObject({ code: StatusCode.RESOURCE_EXHAUSTED, nx: true });
    expect(inbound.receive(1, { type: "END" })).toBe("handled");
    await flush();
    expect(sent).toHaveLength(before + 1);
    inbound.receive(5, talkCall());
    await flush();
    expect(sent.slice(before + 1).map(({ stream, frame }) => [stream, frame.type])).toEqual([[5, "ITEM"]]);
  });

  it("frees its place on the caller's CANCEL after its own END, sending nothing", async () => {
    const { inbound, sent } = await ended({ maxCalls: 1n });
    const before = sent.length;
    inbound.receive(1, { type: "CANCEL" });
    inbound.receive(3, talkCall());
    await flush();
    expect(sent.slice(before).map(({ stream, frame }) => [stream, frame.type])).toEqual([[3, "ITEM"]]);
  });

  it("aborts the handler's signal on the caller's CANCEL after its own END, but not on its END", async () => {
    const signals: AbortSignal[] = [];
    const handlers = new Handlers().bidiStream(CHAT, async function* (_args, _items, { signal }) {
      signals.push(signal);
      yield 1;
    });
    const { inbound } = harness(handlers);
    for (const stream of [1, 3]) inbound.receive(stream, talkCall());
    await flush();
    inbound.left(1);
    inbound.left(3);
    await flush();
    inbound.receive(1, { type: "CANCEL" });
    inbound.receive(3, { type: "END" });
    expect(signals.map((signal) => signal.aborted)).toEqual([true, false]);
    expect((signals[0]?.reason as StatusError).code).toBe(StatusCode.CANCELLED);
  });

  it("frees the place when the deadline passes after its own END, sending nothing", async () => {
    const { inbound, sent, state, forgotten } = harness(ending(), { maxCalls: 1n });
    inbound.receive(1, call("chat/talk", [], [], { shape: 3n, deadline: 100n }));
    await flush();
    inbound.left(1);
    await flush();
    inbound.receive(1, item(7));
    const before = sent.length;
    expect(inbound.pollTimeout()).toBe(100);
    state.clock = 500;
    inbound.expire(500);
    await flush();
    expect([sent.length, forgotten]).toEqual([before, [1]]);
    expect(inbound.pollTimeout()).toBeUndefined();
    expect([inbound.receive(1, item(8)), inbound.receive(1, { type: "END" })]).toEqual(["ignored", "ignored"]);
    inbound.receive(3, talkCall());
    await flush();
    expect(sent.slice(before).map(({ stream, frame }) => [stream, frame.type])).toEqual([[3, "ITEM"]]);
  });

  it("answers an ERROR before the request half ends, completing the call and ignoring the caller's frames", async () => {
    const handlers = new Handlers().bidiStream(CHAT, async function* () {
      yield 1;
      throw new StatusError(StatusCode.ABORTED, "stop");
    });
    const { inbound, sent } = harness(handlers, { maxCalls: 1n });
    inbound.receive(1, talkCall());
    await pump(inbound, 4);
    expect(types(sent)).toEqual(["ITEM", "ERROR"]);
    expect(inbound.receive(1, item(1))).toBe("ignored");
    expect(inbound.receive(1, { type: "END" })).toBe("ignored");
    inbound.receive(3, talkCall());
    await flush();
    expect(sent.at(-1)?.stream).toBe(3);
  });

  it("answers INVALID_ARGUMENT without nx for an undecodable ITEM before its own END", async () => {
    const { inbound, sent } = harness(echo());
    inbound.receive(1, talkCall());
    await flush();
    inbound.receive(1, item("no", "string"));
    await pump(inbound, 4);
    expect(errorOf(sent.at(-1))).toMatchObject({ code: StatusCode.INVALID_ARGUMENT, nx: false });
  });

  it("answers CANCELLED after a discard on CANCEL mid-stream, once the iterator settled", async () => {
    const { inbound, sent, discards } = harness(echo());
    inbound.receive(1, talkCall());
    await flush();
    inbound.receive(1, item(1));
    await flush();
    inbound.receive(1, { type: "CANCEL" });
    await flush();
    expect(errorOf(sent.at(-1))).toMatchObject({ code: StatusCode.CANCELLED, nx: false });
    expect(discards).toHaveLength(1);
  });

  it("refuses a CALL of another shape with INVALID_ARGUMENT and nx", async () => {
    const { inbound, sent } = harness(echo());
    for (const [at, shape] of [0n, 1n, 2n].entries()) inbound.receive(1 + at * 2, talkCall(shape));
    await flush();
    expect(sent).toHaveLength(3);
    for (const entry of sent) expect(errorOf(entry)).toMatchObject({ code: StatusCode.INVALID_ARGUMENT, nx: true });
  });

  it("is refused a CALL of shape 3 by every other kind", async () => {
    const handlers = new Handlers()
      .call(CONFIRM, () => true)
      .serverStream(FEED, () => [])
      .clientStream(UPLOAD, () => 0);
    const { inbound, sent } = harness(handlers);
    inbound.receive(1, call("chat/confirm", ["string"], ["x"], { shape: 3n }));
    inbound.receive(3, feedCall(3n));
    inbound.receive(5, uploadCall(3n));
    await flush();
    expect(sent).toHaveLength(3);
    for (const entry of sent) expect(errorOf(entry)).toMatchObject({ code: StatusCode.INVALID_ARGUMENT, nx: true });
  });
});

describe("a streaming call cancelled after the caller's END", () => {
  function hanging(signals: AbortSignal[], hold: Promise<void>) {
    const aborted = (signal: AbortSignal) =>
      new Promise<void>((resolve) => signal.addEventListener("abort", () => resolve()));
    return new Handlers()
      .clientStream(UPLOAD, async (_args, _items, { signal }) => {
        signals.push(signal);
        await aborted(signal);
        await hold;
        return 1;
      })
      .bidiStream(CHAT, (_args, _items, { signal }) => {
        signals.push(signal);
        const next = async (): Promise<IteratorResult<unknown>> => {
          await aborted(signal);
          await hold;
          return { done: true, value: undefined };
        };
        return { [Symbol.asyncIterator]: () => ({ next }) };
      });
  }

  it.each([
    ["a client-stream call", () => uploadCall()],
    ["a bidirectional call", () => talkCall()],
  ])("stops %s, answers CANCELLED without nx once the handler settles and frees its place", async (_, opening) => {
    const signals: AbortSignal[] = [];
    const hold = gate();
    const { inbound, sent } = harness(hanging(signals, hold.passed), { maxCalls: 1n });
    inbound.receive(1, opening());
    await flush();
    inbound.receive(1, { type: "END" });
    await flush();
    inbound.receive(1, { type: "CANCEL" });
    await flush();
    expect([signals.map((signal) => signal.aborted), sent]).toEqual([[true], []]);
    hold.open();
    await flush();
    expect(sent).toHaveLength(1);
    expect(errorOf(sent[0])).toEqual({ code: StatusCode.CANCELLED, msg: "cancelled", nx: false });
    inbound.receive(3, opening());
    await flush();
    expect(sent.filter(({ stream }) => stream === 3)).toEqual([]);
  });
});

describe("a streaming call answered while the handler waits on items", () => {
  it("ends the handler's waiting items.next() with done once the ERROR is sent", async () => {
    let pending: Promise<IteratorResult<unknown>> | undefined;
    const handlers = new Handlers().bidiStream(CHAT, (_args, items) => ({
      [Symbol.asyncIterator]: () => ({
        next: async (): Promise<IteratorResult<unknown>> => {
          pending = items[Symbol.asyncIterator]().next();
          throw new StatusError(StatusCode.FAILED_PRECONDITION, "not now");
        },
      }),
    }));
    const { inbound, sent } = harness(handlers);
    inbound.receive(1, talkCall());
    await flush();
    expect(errorOf(sent.at(-1))).toEqual({ code: StatusCode.FAILED_PRECONDITION, msg: "not now", nx: false });
    const unsettled = Symbol("unsettled");
    const settled = await Promise.race([pending, flush().then(() => unsettled)]);
    expect(settled).toEqual({ done: true, value: undefined });
  });
});

describe("an ITEM that does not decode, under a handler that swallows the failure", () => {
  function swallowing(hold: Promise<void>) {
    return new Handlers()
      .clientStream(UPLOAD, async (_args, items) => {
        try {
          for await (const value of items) void value;
        } catch {
          await hold;
        }
        return 0;
      })
      .bidiStream(CHAT, async function* (_args, items) {
        try {
          for await (const value of items) yield value;
        } catch {
          await hold;
        }
      });
  }

  it.each([
    ["a client-stream call", () => uploadCall()],
    ["a bidirectional call", () => talkCall()],
  ])("answers %s at once and holds its place until the handler settles, sending nothing more", async (_, opening) => {
    const hold = gate();
    const { inbound, sent, discards } = harness(swallowing(hold.passed), { maxCalls: 1n });
    inbound.receive(1, opening());
    await flush();
    inbound.receive(1, item("no", "string"));
    await flush();
    expect(sent).toHaveLength(1);
    expect(errorOf(sent[0])).toEqual({ code: StatusCode.INVALID_ARGUMENT, msg: expect.any(String), nx: false });
    expect(discards.map(({ stream }) => stream)).toEqual(opening().shape === 3n ? [1] : []);
    inbound.receive(3, opening());
    await flush();
    expect(errorOf(sent[1])).toMatchObject({ code: StatusCode.RESOURCE_EXHAUSTED, nx: true });
    hold.open();
    await flush();
    expect(sent).toHaveLength(2);
    inbound.receive(5, opening());
    await flush();
    expect(sent.slice(2).filter(({ frame }) => frame.type === "ERROR")).toEqual([]);
  });
});

describe("a call answered at once for an ITEM that does not decode", () => {
  it("sends no CREDIT a take deferred before the ERROR, and throws nothing", async () => {
    const hold = gate();
    const handlers = new Handlers().clientStream(UPLOAD, async (_args, items) => {
      const iterator = items[Symbol.asyncIterator]();
      await Promise.allSettled([iterator.next(), iterator.next()]);
      await hold.passed;
      return 0;
    });
    const { inbound, sent, state } = harness(handlers);
    const thrown: unknown[] = [];
    const record = (error: unknown) => void thrown.push(error);
    process.on("uncaughtException", record);
    try {
      inbound.receive(1, uploadCall());
      await flush();
      state.refuse = (frame) =>
        frame.type === "CREDIT" && sent.some(({ frame: before }) => before.type === "ERROR")
          ? new EncodeError("invalid_value", "the session holds no open call on this stream")
          : undefined;
      inbound.receive(1, item(1));
      inbound.receive(1, item("no", "string"));
      await flush();
      hold.open();
      await flush();
    } finally {
      process.off("uncaughtException", record);
    }
    expect(types(sent)).toEqual(["ERROR"]);
    expect(errorOf(sent[0])).toMatchObject({ code: StatusCode.INVALID_ARGUMENT, nx: false });
    expect(thrown).toEqual([]);
  });
});

describe("a bidirectional handler that reads an undecodable ITEM before it returns", () => {
  it("is answered once, starts no pull, and gives the returned iterator back before freeing its place", async () => {
    let returned = 0;
    const handlers = new Handlers().bidiStream(CHAT, (_args, items) => {
      void items[Symbol.asyncIterator]()
        .next()
        .catch(() => undefined);
      return {
        [Symbol.asyncIterator]: () => ({
          next: async (): Promise<IteratorResult<unknown>> => ({ done: false, value: 5 }),
          return: async (): Promise<IteratorResult<unknown>> => {
            returned++;
            return { done: true, value: undefined };
          },
        }),
      };
    });
    const { inbound, sent } = harness(handlers, { maxCalls: 1n });
    inbound.receive(1, talkCall());
    inbound.receive(1, item("no", "string"));
    await pump(inbound);
    expect(types(sent)).toEqual(["ERROR"]);
    expect(errorOf(sent[0])).toMatchObject({ code: StatusCode.INVALID_ARGUMENT, nx: false });
    expect(returned).toBe(1);
    inbound.receive(3, talkCall());
    await flush();
    expect(sent.slice(1).filter(({ frame }) => frame.type === "ERROR")).toEqual([]);
  });
});
