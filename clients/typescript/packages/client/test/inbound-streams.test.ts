import { describe, expect, it } from "vitest";
import {
  type CallSignature,
  decodeData,
  EncodeError,
  type Frame,
  Handlers,
  type ServerStreamSignature,
  StatusCode,
  StatusError,
} from "../src/index.js";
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

  it("aborts the signal on CANCEL and answers CANCELLED once return() has settled, after a discard", async () => {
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
    expect(discards).toEqual([{ stream: 1, sentBefore: 1 }]);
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
