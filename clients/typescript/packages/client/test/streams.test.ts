import { describe, expect, it } from "vitest";
import {
  type Codec,
  DataError,
  EncodeError,
  type EncodeErrorKind,
  type Meta,
  StatusCode,
  StatusError,
} from "../src/index.js";
import { type ContractType, mapFailures } from "../src/generated/index.js";
import { DEFAULT_DATA_LIMITS, encodeData } from "../src/wire/index.js";
import { isRuntimeFailure } from "../src/errors.js";
import { type InflowHost, Inflow, ItemQueue, Outflow, type OutflowHost, iteratorOf } from "../src/streams.js";

const CREDIT = 1_048_575;

function bytesOf(...values: number[]): Uint8Array {
  return new Uint8Array(values);
}

describe("ItemQueue", () => {
  it("allocates at most twice the credit, filled with one-byte items and refilled as they are taken", () => {
    const credit = 65_535;
    const queue = new ItemQueue(credit);
    let peak = 0;
    const one = bytesOf(1);
    for (let n = 0; n < credit; n++) queue.push(one);
    peak = Math.max(peak, queue.reserved);
    for (let round = 0; round < 4 * credit; round++) {
      queue.shift();
      if (round % 1000 === 999) for (let n = 0; n < 500; n++) queue.shift();
      queue.push(one);
      if (round % 1000 === 999) for (let n = 0; n < 500; n++) queue.push(one);
      peak = Math.max(peak, queue.reserved);
    }
    expect(queue.length).toBe(credit);
    expect(peak).toBeLessThanOrEqual(2 * credit + 1);
  });

  it("gives the items back in order, each with its own length", () => {
    const queue = new ItemQueue(CREDIT);
    queue.push(bytesOf(1));
    queue.push(bytesOf(2, 3));
    queue.push(bytesOf(4, 5, 6));
    expect(queue.length).toBe(3);
    expect([...(queue.shift() ?? [])]).toEqual([1]);
    expect([...(queue.shift() ?? [])]).toEqual([2, 3]);
    expect([...(queue.shift() ?? [])]).toEqual([4, 5, 6]);
    expect(queue.shift()).toBeUndefined();
    expect(queue.length).toBe(0);
  });

  it("keeps every byte while it grows and reuses its space, whatever the mix of pushes and shifts", () => {
    const queue = new ItemQueue(CREDIT);
    const expected: number[][] = [];
    let next = 0;
    for (let round = 0; round < 2000; round++) {
      const size = (round * 7) % 300;
      const item = Array.from({ length: size + 1 }, () => next++ & 0xff);
      queue.push(new Uint8Array(item));
      expected.push(item);
      if (round % 3 === 2) {
        expect([...(queue.shift() ?? [])]).toEqual(expected.shift());
        expect([...(queue.shift() ?? [])]).toEqual(expected.shift());
      }
    }
    expect(queue.length).toBe(expected.length);
    for (const item of expected) expect([...(queue.shift() ?? [])]).toEqual(item);
    expect(queue.shift()).toBeUndefined();
  });

  it("gives back items and length prefixes that wrap round the end of its ring, within twice the credit", () => {
    const credit = 200;
    const queue = new ItemQueue(credit);
    const waiting: number[][] = [];
    let next = 0;
    for (let round = 0; round < 3000; round++) {
      const item = Array.from({ length: ((round * 37) % 150) + 1 }, () => next++ & 0xff);
      queue.push(new Uint8Array(item));
      waiting.push(item);
      while (waiting.length > 1 && waiting.reduce((sum, entry) => sum + entry.length, 0) > credit) {
        expect([...(queue.shift() ?? [])]).toEqual(waiting.shift());
      }
      expect(queue.reserved).toBeLessThanOrEqual(2 * credit);
    }
    expect(queue.bytes).toBe(waiting.reduce((sum, entry) => sum + entry.length, 0));
  });

  it("reads a two-byte length prefix split across the end of its ring", () => {
    const queue = new ItemQueue(200);
    const filler = new Uint8Array(251).fill(7);
    const item = Uint8Array.from({ length: 130 }, (_, n) => n);
    queue.push(filler);
    queue.push(bytesOf(9));
    expect([...(queue.shift() ?? [])]).toEqual([...filler]);
    queue.push(item);
    expect(queue.reserved).toBe(256);
    expect([...(queue.shift() ?? [])]).toEqual([9]);
    expect([...(queue.shift() ?? [])]).toEqual([...item]);
    expect(queue.length).toBe(0);
  });

  it("copies what it is given, so a later change to the source does not reach the item", () => {
    const queue = new ItemQueue(CREDIT);
    const source = bytesOf(7, 8, 9);
    queue.push(source.subarray(1));
    source.fill(0);
    expect([...(queue.shift() ?? [])]).toEqual([8, 9]);
  });

  it("drops every waiting item on clear and takes new ones after", () => {
    const queue = new ItemQueue(CREDIT);
    queue.push(bytesOf(1));
    queue.push(bytesOf(2));
    queue.clear();
    expect([queue.length, queue.shift()]).toEqual([0, undefined]);
    queue.push(bytesOf(3));
    expect([...(queue.shift() ?? [])]).toEqual([3]);
  });

  it("counts the bytes of the items that wait, through pushes, shifts and clear", () => {
    const queue = new ItemQueue(CREDIT);
    expect(queue.bytes).toBe(0);
    queue.push(bytesOf(1));
    queue.push(bytesOf(2, 3));
    queue.push(bytesOf(4, 5, 6));
    expect(queue.bytes).toBe(6);
    queue.shift();
    expect(queue.bytes).toBe(5);
    queue.push(new Uint8Array(1000));
    expect(queue.bytes).toBe(1005);
    queue.clear();
    expect(queue.bytes).toBe(0);
    queue.push(bytesOf(7));
    expect(queue.bytes).toBe(1);
    queue.shift();
    expect(queue.bytes).toBe(0);
  });
});

interface TestHost extends InflowHost {
  readonly grants: number[];
  readonly undecodable: (cause: DataError) => StatusError;
  readonly refused: DataError[];
  readonly handed: Meta[];
  stops: number;
}

function host(codec: Codec = "cbor", drains = false): TestHost {
  const grants: number[] = [];
  const refused: DataError[] = [];
  const handed: Meta[] = [];
  const test: TestHost = {
    codec,
    drains,
    dataLimits: DEFAULT_DATA_LIMITS,
    credit: 1_048_575,
    grants,
    refused,
    handed,
    stops: 0,
    grant: (bytes) => grants.push(bytes),
    trailers: (meta) => {
      if (meta.has("x-throw")) throw new Error("trailers");
      handed.push(meta);
    },
    undecodable: (cause) => {
      refused.push(cause);
      return new StatusError(StatusCode.INTERNAL, "an ITEM does not decode", { cause });
    },
    stop: () => {
      test.stops++;
    },
  };
  return test;
}

function data(type: ContractType, value: unknown): Uint8Array {
  return encodeData(type, {}, value, "cbor");
}

describe("Inflow's queue", () => {
  it("is sized from the host's credit: that many one-byte ITEMs left unread take at most twice it", () => {
    const credit = 65_535;
    const flow = new Inflow({ ...host(), credit }, "u32", {});
    const one = bytesOf(1);
    for (let n = 0; n < credit; n++) flow.item(one);
    expect(flow.reserved).toBeLessThanOrEqual(2 * credit);
  });
});

function inflow(type: ContractType = "u32", flowHost: TestHost = host()): { flow: Inflow; host: TestHost } {
  return { flow: new Inflow(flowHost, type, {}), host: flowHost };
}

async function rejection(promise: Promise<unknown>): Promise<unknown> {
  return promise.then(
    () => {
      throw new Error("resolved");
    },
    (error: unknown) => error,
  );
}

describe("Inflow", () => {
  it("hands items out in order and grants one CREDIT per item pulled, none for those still waiting", async () => {
    const { flow, host: h } = inflow("bytes");
    const chunk = new Uint8Array(16 * 1024);
    const sections = [1, 2, 3, 4].map((n) => data("bytes", chunk.fill(n)));
    for (const section of sections) flow.item(section);
    expect(h.grants).toEqual([]);
    const first = await flow.next();
    const second = await flow.next();
    expect([first.done, (first.value as Uint8Array)[0], second.done, (second.value as Uint8Array)[0]]).toEqual([
      false,
      1,
      false,
      2,
    ]);
    expect(h.grants).toEqual([sections[0]?.length, sections[1]?.length]);
  });

  it("resolves a next() that waits once its item arrives, granting it then", async () => {
    const { flow, host: h } = inflow();
    const pending = flow.next();
    expect(h.grants).toEqual([]);
    flow.item(data("u32", 7));
    await expect(pending).resolves.toEqual({ done: false, value: 7 });
    expect(h.grants).toEqual([1]);
  });

  it("ends with done after the items before END, and stays done", async () => {
    const { flow } = inflow();
    flow.item(data("u32", 1));
    flow.end();
    flow.item(data("u32", 2));
    await expect(flow.next()).resolves.toEqual({ done: false, value: 1 });
    await expect(flow.next()).resolves.toEqual({ done: true, value: undefined });
    await expect(flow.next()).resolves.toEqual({ done: true, value: undefined });
  });

  it("hands END's metadata to the host once done is served, and rejects with what the host throws", async () => {
    const { flow, host: h } = inflow();
    flow.item(data("u32", 1));
    flow.end(new Map([["x-n", "1"]]));
    await expect(flow.next()).resolves.toEqual({ done: false, value: 1 });
    expect(h.handed).toEqual([]);
    await expect(flow.next()).resolves.toEqual({ done: true, value: undefined });
    expect(h.handed).toEqual([new Map([["x-n", "1"]])]);
    const throwing = inflow();
    throwing.flow.end(new Map([["x-throw", "1"]]));
    expect(await rejection(throwing.flow.next())).toEqual(new Error("trailers"));
    await expect(throwing.flow.next()).resolves.toEqual({ done: true, value: undefined });
  });

  it("resolves every waiting next() with done at END", async () => {
    const { flow } = inflow();
    const waiting = [flow.next(), flow.next()];
    flow.end();
    await expect(Promise.all(waiting)).resolves.toEqual([
      { done: true, value: undefined },
      { done: true, value: undefined },
    ]);
  });

  it("rejects with an ERROR's failure after the items before it, then is done", async () => {
    const { flow } = inflow();
    const failure = new StatusError(StatusCode.NOT_FOUND, "gone", { detail: "why" });
    flow.item(data("u32", 1));
    flow.error(failure);
    await expect(flow.next()).resolves.toEqual({ done: false, value: 1 });
    expect(await rejection(flow.next())).toBe(failure);
    await expect(flow.next()).resolves.toEqual({ done: true, value: undefined });
  });

  it("rejects a local failure at once, dropping the items still waiting", async () => {
    const { flow, host: h } = inflow();
    const pending = flow.next();
    const failure = new StatusError(StatusCode.DEADLINE_EXCEEDED, "late");
    flow.fail(failure);
    expect(await rejection(pending)).toBe(failure);
    const other = inflow();
    other.flow.item(data("u32", 1));
    other.flow.fail(failure);
    expect(await rejection(other.flow.next())).toBe(failure);
    expect([h.grants, other.host.grants]).toEqual([[], []]);
  });

  it("rejects an undecodable item with the host's failure, grants nothing and takes nothing after", async () => {
    const { flow, host: h } = inflow();
    flow.item(data("u32", 1));
    flow.item(data("string", "no"));
    flow.item(data("u32", 3));
    await expect(flow.next()).resolves.toEqual({ done: false, value: 1 });
    const failure = await rejection(flow.next());
    expect(failure).toBeInstanceOf(StatusError);
    expect((failure as StatusError).cause).toBe(h.refused[0]);
    expect(h.refused[0]).toBeInstanceOf(DataError);
    flow.item(data("u32", 4));
    await expect(flow.next()).resolves.toEqual({ done: true, value: undefined });
    expect([h.grants, h.stops]).toEqual([[1], 0]);
  });

  it("delivers the items before an empty one, then fails without ever granting 0", async () => {
    const { flow, host: h } = inflow();
    flow.item(data("u32", 1));
    flow.item(data("u32", 2));
    flow.item(new Uint8Array());
    flow.item(data("u32", 3));
    await expect(flow.next()).resolves.toEqual({ done: false, value: 1 });
    await expect(flow.next()).resolves.toEqual({ done: false, value: 2 });
    const failure = await rejection(flow.next());
    expect((failure as StatusError).code).toBe(StatusCode.INTERNAL);
    expect(h.refused.map(({ reason }) => reason)).toEqual(["malformed"]);
    expect(h.grants).toEqual([1, 1]);
    await expect(flow.next()).resolves.toEqual({ done: true, value: undefined });
  });

  it("keeps a copy of each item, so a change to the received message does not reach it", async () => {
    const { flow } = inflow("bytes");
    const message = new Uint8Array([0xff, ...data("bytes", bytesOf(1, 2, 3))]);
    flow.item(message.subarray(1));
    message.fill(0);
    const { value } = await flow.next();
    expect([...(value as Uint8Array)]).toEqual([1, 2, 3]);
  });

  it("hands out bytes values of their own, unchanged by the items the queue takes after them", async () => {
    const type: ContractType = { tuple: ["bytes", { list: "bytes" }] };
    for (const codec of ["cbor", "json"] as const) {
      const flow = new Inflow(host(codec), type, {});
      const encode = (n: number) => encodeData(type, {}, [bytesOf(n, n), [bytesOf(n), bytesOf(n, n, n)]], codec);
      const served = [flow.next(), flow.next()];
      flow.item(encode(1));
      flow.item(encode(2));
      const [first] = await Promise.all(served);
      for (let n = 3; n < 300; n++) flow.item(encode(n % 256));
      for (let n = 3; n < 300; n++) await flow.next();
      const [top, [one, three]] = first?.value as [Uint8Array, Uint8Array[]];
      const seen = [[...top], [...(one as Uint8Array)], [...(three as Uint8Array)]];
      expect([codec, seen]).toEqual([codec, [[1, 1], [1], [1, 1, 1]]]);
    }
  });

  it("stops the call on return() while it is open, ending a waiting next(), and stays done", async () => {
    const { flow, host: h } = inflow();
    const pending = flow.next();
    await expect(flow.return()).resolves.toEqual({ done: true, value: undefined });
    await expect(pending).resolves.toEqual({ done: true, value: undefined });
    await flow.return();
    flow.item(data("u32", 1));
    await expect(flow.next()).resolves.toEqual({ done: true, value: undefined });
    expect([h.stops, h.grants]).toEqual([1, []]);
  });

  it("stops the call on return() after an empty ITEM it has not handed out", async () => {
    const { flow, host: h } = inflow();
    flow.item(new Uint8Array());
    await flow.return();
    expect([h.stops, h.refused]).toEqual([1, []]);
  });

  it("stops the call on throw() and rejects with what it was given", async () => {
    const { flow, host: h } = inflow();
    const reason = new Error("stop");
    expect(await rejection(flow.throw(reason))).toBe(reason);
    expect(h.stops).toBe(1);
  });

  it("does not stop the call on return() or throw() after a failure", async () => {
    const { flow, host: h } = inflow();
    flow.error(new StatusError(StatusCode.ABORTED, "x"));
    await flow.return();
    await rejection(flow.throw(new Error("late")));
    expect(h.stops).toBe(0);
  });

  it("stops the call once on return() after an END it has not handed out", async () => {
    const { flow, host: h } = inflow();
    flow.end();
    await flow.return();
    await rejection(flow.throw(new Error("late")));
    expect(h.stops).toBe(1);
  });

  it("does not stop the call on return() after it handed out the END", async () => {
    const { flow, host: h } = inflow();
    flow.end();
    await expect(flow.next()).resolves.toEqual({ done: true, value: undefined });
    await flow.return();
    expect(h.stops).toBe(0);
  });

  it("hands out the items before a failure that follows an END it has not handed out, in place of it", async () => {
    const { flow } = inflow();
    flow.item(new Uint8Array([0x0a]));
    flow.end(new Map([["x-throw", "v"]]));
    const failed = new StatusError(StatusCode.UNAVAILABLE, "gone");
    flow.error(failed);
    await expect(flow.next()).resolves.toEqual({ done: false, value: 10 });
    expect(await rejection(flow.next())).toBe(failed);
  });

  it("reads items with the host's codec", async () => {
    const { flow } = inflow("u32", host("json"));
    flow.item(new TextEncoder().encode("12"));
    await expect(flow.next()).resolves.toEqual({ done: false, value: 12 });
  });

  it("is its own async iterator, so the same object serves as the items of a handler", () => {
    const { flow } = inflow();
    expect(flow[Symbol.asyncIterator]()).toBe(flow);
  });
});

describe("Inflow whose owner drains", () => {
  const draining = () => inflow("u32", host("cbor", true));
  const pushed = (flow: Inflow, ...values: number[]) => values.forEach((value) => flow.item(data("u32", value)));

  it("grants the bytes waiting in one grant on return(), without stopping the call", async () => {
    const { flow, host: h } = draining();
    pushed(flow, 1, 2, 3);
    const waiting = h.grants.length;
    await expect(flow.return()).resolves.toEqual({ done: true, value: undefined });
    expect([waiting, h.grants, h.stops]).toEqual([0, [3], 0]);
    await expect(flow.next()).resolves.toEqual({ done: true, value: undefined });
  });

  it("grants the bytes waiting in one grant on throw(), and still rejects with its error", async () => {
    const { flow, host: h } = draining();
    pushed(flow, 1, 2, 3);
    const reason = new Error("stop");
    expect(await rejection(flow.throw(reason))).toBe(reason);
    expect([h.grants, h.stops]).toEqual([[3], 0]);
  });

  it("grants each later item's bytes at arrival, undecoded", async () => {
    const { flow, host: h } = draining();
    pushed(flow, 1, 2, 3);
    await flow.return();
    flow.item(data("string", "no longer read"));
    flow.item(data("u32", 4));
    flow.end();
    flow.item(data("u32", 5));
    expect(h.grants).toEqual([3, data("string", "no longer read").length, 1, 1]);
    expect(h.refused).toEqual([]);
  });

  it("ends every waiting next() with done and grants nothing when nothing waits", async () => {
    const { flow, host: h } = draining();
    const waiting = [flow.next(), flow.next()];
    await flow.return();
    await expect(Promise.all(waiting)).resolves.toEqual([
      { done: true, value: undefined },
      { done: true, value: undefined },
    ]);
    expect([h.grants, h.stops]).toEqual([[], 0]);
  });

  it("grants the bytes of the items an empty ITEM dropped, and of the later ones", async () => {
    const { flow, host: h } = draining();
    pushed(flow, 1, 2);
    flow.item(new Uint8Array());
    pushed(flow, 3, 4);
    await flow.return();
    expect(h.grants).toEqual([4]);
    pushed(flow, 5);
    expect(h.grants).toEqual([4, 1]);
  });

  it("grants nothing for an empty ITEM after the drain, and still grants the ones behind it", async () => {
    const { flow, host: h } = draining();
    await flow.return();
    flow.item(new Uint8Array());
    pushed(flow, 1);
    expect(h.grants).toEqual([1]);
  });

  it("does not drain after a failure, and a local failure after the drain changes nothing", async () => {
    const failed = draining();
    pushed(failed.flow, 1);
    failed.flow.error(new StatusError(StatusCode.ABORTED, "x"));
    await failed.flow.return();
    expect([failed.host.grants, failed.host.stops]).toEqual([[], 0]);
    const drained = draining();
    await drained.flow.return();
    drained.flow.fail(new StatusError(StatusCode.CANCELLED, "x"));
    await expect(drained.flow.next()).resolves.toEqual({ done: true, value: undefined });
  });

  it("does not drain after it handed out the END", async () => {
    const { flow, host: h } = draining();
    flow.end();
    await expect(flow.next()).resolves.toEqual({ done: true, value: undefined });
    await flow.return();
    flow.item(data("u32", 1));
    expect([h.grants, h.stops]).toEqual([[], 0]);
  });
});

interface Inner extends AsyncIterator<number> {
  readonly calls: string[];
  readonly pending: { resolve: (result: IteratorResult<number>) => void; reject: (error: unknown) => void }[];
}

function inner(): Inner {
  const calls: string[] = [];
  const pending: Inner["pending"] = [];
  return {
    calls,
    pending,
    next: () => {
      calls.push("next");
      return new Promise((resolve, reject) => pending.push({ resolve, reject }));
    },
    return: () => {
      calls.push("return");
      return Promise.resolve({ done: true, value: undefined });
    },
    throw: (error: unknown) => {
      calls.push("throw");
      return Promise.reject(error);
    },
  };
}

function iterable(source: Inner): AsyncIterable<number> & { readonly taken: number } {
  const counted = {
    taken: 0,
    [Symbol.asyncIterator]: () => {
      counted.taken++;
      return source;
    },
  };
  return counted;
}

const relabel = (error: StatusError) => new StatusError(error.code, `mapped: ${error.message}`);

describe("mapFailures", () => {
  it("takes the inner iterator once and returns itself as its iterator", () => {
    const source = inner();
    const counted = iterable(source);
    const mapped = mapFailures(counted, relabel);
    expect(mapped[Symbol.asyncIterator]()).toBe(mapped);
    expect([counted.taken, source.calls]).toEqual([1, []]);
  });

  it("passes return() straight to the inner iterator while its next() waits", async () => {
    const source = inner();
    const mapped = mapFailures(iterable(source), relabel);
    void mapped.next();
    await expect(mapped.return?.()).resolves.toEqual({ done: true, value: undefined });
    expect(source.calls).toEqual(["next", "return"]);
  });

  it("hands items on as they are", async () => {
    const source = inner();
    const mapped = mapFailures(iterable(source), relabel);
    const first = mapped.next();
    source.pending[0]?.resolve({ done: false, value: 7 });
    await expect(first).resolves.toEqual({ done: false, value: 7 });
  });

  it("rejects with the mapped error when the inner next() rejects with a StatusError", async () => {
    const source = inner();
    const mapped = mapFailures(iterable(source), relabel);
    const first = mapped.next();
    source.pending[0]?.reject(new StatusError(StatusCode.ABORTED, "held"));
    const error = await rejection(first);
    expect(error).toBeInstanceOf(StatusError);
    expect([(error as StatusError).code, (error as StatusError).message]).toEqual([StatusCode.ABORTED, "mapped: held"]);
  });

  it("rejects with any other failure unchanged", async () => {
    const source = inner();
    const mapped = mapFailures(iterable(source), relabel);
    const first = mapped.next();
    const other = new Error("other");
    source.pending[0]?.reject(other);
    expect(await rejection(first)).toBe(other);
  });

  it("passes throw() straight to the inner iterator and rejects with its error unmapped", async () => {
    const source = inner();
    const mapped = mapFailures(iterable(source), relabel);
    const reason = new StatusError(StatusCode.ABORTED, "stop");
    expect(await rejection(mapped.throw?.(reason) ?? Promise.resolve())).toBe(reason);
    expect(source.calls).toEqual(["throw"]);
  });
});

type Sent = Uint8Array | "END";

interface OutHost extends OutflowHost {
  readonly sent: Sent[];
  readonly failures: unknown[];
  readonly tasks: (() => void)[];
  window: number | undefined;
  refuse: EncodeErrorKind | undefined;
  onItem: (() => void) | undefined;
}

function outHost(): OutHost {
  const test: OutHost = {
    codec: "cbor",
    sent: [],
    failures: [],
    tasks: [],
    window: 1 << 20,
    refuse: undefined,
    onItem: undefined,
    item: (bytes) => {
      if (test.refuse !== undefined) throw new EncodeError(test.refuse);
      test.sent.push(bytes);
      test.onItem?.();
    },
    end: () => {
      test.sent.push("END");
    },
    sendWindow: () => test.window,
    defer: (task) => {
      test.tasks.push(task);
    },
    fail: (cause) => {
      test.failures.push(cause);
    },
  };
  return test;
}

async function settle(h: OutHost): Promise<void> {
  for (let round = 0; round < 20; round++) {
    for (let task = h.tasks.shift(); task !== undefined; task = h.tasks.shift()) task();
    await Promise.resolve();
  }
}

function numbers(h: OutHost): unknown[] {
  return h.sent.map((sent) => (sent === "END" ? sent : sent[sent.length - 1]));
}

function outflow(items: AsyncIterable<unknown> | Iterable<unknown>, h = outHost(), type: ContractType = "u32") {
  const iterator = iteratorOf(items);
  if (iterator === undefined) throw new Error("not iterable");
  return { flow: new Outflow(h, iterator, type, {}), host: h };
}

interface Probe {
  readonly pulls: number[];
  returns: number;
  readonly thrown: unknown[];
}

function counting(values: unknown[], probe: Probe, options: { returnRejects?: boolean } = {}): AsyncIterable<unknown> {
  let index = 0;
  return {
    [Symbol.asyncIterator]: () => ({
      next: async () => {
        probe.pulls.push(index);
        return index < values.length ? { done: false, value: values[index++] } : { done: true, value: undefined };
      },
      return: async () => {
        probe.returns++;
        if (options.returnRejects) throw new Error("return");
        return { done: true, value: undefined };
      },
    }),
  };
}

function probe(): Probe {
  return { pulls: [], returns: 0, thrown: [] };
}

describe("Outflow", () => {
  it("pulls nothing before start(), and nothing inside the call that starts it", async () => {
    const seen = probe();
    const { flow, host: h } = outflow(counting([1], seen));
    await settle(h);
    expect(seen.pulls).toEqual([]);
    flow.start();
    expect(seen.pulls).toEqual([]);
    await settle(h);
    expect(seen.pulls).toEqual([0]);
  });

  it("pulls the next value only once the ITEM it sent has left", async () => {
    const seen = probe();
    const { flow, host: h } = outflow(counting([1, 2, 3], seen));
    flow.start();
    await settle(h);
    expect([seen.pulls, numbers(h)]).toEqual([[0], [1]]);
    await settle(h);
    expect(seen.pulls).toEqual([0]);
    flow.left();
    expect(seen.pulls).toEqual([0]);
    await settle(h);
    expect([seen.pulls, numbers(h)]).toEqual([[0, 1], [1, 2]]);
  });

  it("sends END once the iterable is done, leaves open false, and does not call return()", async () => {
    const seen = probe();
    const { flow, host: h } = outflow(counting([1], seen));
    expect(flow.open).toBe(true);
    flow.start();
    await settle(h);
    flow.left();
    await settle(h);
    expect([numbers(h), flow.open, seen.returns]).toEqual([[1, "END"], false, 0]);
  });

  it("takes a sync iterable, awaiting each value as for await does", async () => {
    const { flow, host: h } = outflow([1, Promise.resolve(2)]);
    flow.start();
    await settle(h);
    flow.left();
    await settle(h);
    flow.left();
    await settle(h);
    expect(numbers(h)).toEqual([1, 2, "END"]);
  });

  it("parks an ITEM refused for credit, and resends it only once a CREDIT leaves a window that holds it", async () => {
    const h = outHost();
    h.refuse = "no_credit";
    h.window = 0;
    const { flow } = outflow([1], h);
    flow.start();
    await settle(h);
    expect(h.sent).toEqual([]);
    h.window = 0;
    flow.credited();
    await settle(h);
    expect(h.sent).toEqual([]);
    h.refuse = undefined;
    h.window = 1;
    flow.credited();
    expect(h.tasks.length).toBe(1);
    await settle(h);
    expect(numbers(h)).toEqual([1]);
    flow.credited();
    await settle(h);
    expect(numbers(h)).toEqual([1]);
  });

  it("sends an ITEM above the window to the session, so a frame above max_frame is refused, not parked", async () => {
    const h = outHost();
    h.refuse = "frame_too_large";
    h.window = 0;
    const seen = probe();
    const { flow } = outflow(counting([1], seen), h);
    flow.start();
    await settle(h);
    expect([h.failures.length, seen.returns]).toEqual([1, 1]);
    expect((h.failures[0] as StatusError).code).toBe(StatusCode.RESOURCE_EXHAUSTED);
  });

  it("throws a value that does not encode into the generator, with no nx, and goes on when it catches", async () => {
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
    const { flow, host: h } = outflow(producer());
    flow.start();
    await settle(h);
    flow.left();
    await settle(h);
    flow.left();
    await settle(h);
    flow.left();
    await settle(h);
    const error = caught[0] as StatusError;
    expect([numbers(h), error.code, error.nx, error.cause instanceof EncodeError, h.failures]).toEqual([
      [1, 3, "END"],
      StatusCode.INVALID_ARGUMENT,
      false,
      true,
      [],
    ]);
  });

  it("throws an ITEM refused as too large into the generator as RESOURCE_EXHAUSTED", async () => {
    const caught: unknown[] = [];
    async function* producer(): AsyncGenerator<unknown> {
      try {
        yield 1;
      } catch (error) {
        caught.push(error);
      }
      yield 2;
    }
    const h = outHost();
    h.refuse = "frame_too_large";
    const refusing = h.item;
    h.item = (bytes) => {
      try {
        refusing(bytes);
      } finally {
        h.refuse = undefined;
      }
    };
    const { flow } = outflow(producer(), h);
    flow.start();
    await settle(h);
    expect([(caught[0] as StatusError).code, (caught[0] as StatusError).nx, numbers(h)]).toEqual([
      StatusCode.RESOURCE_EXHAUSTED,
      false,
      [2],
    ]);
  });

  it("ends the call with the producer's error as cause when the generator rethrows", async () => {
    const boom = new Error("boom");
    async function* rethrowing(): AsyncGenerator<unknown> {
      try {
        yield "x";
      } catch {
        throw boom;
      }
    }
    const { flow, host: h } = outflow(rethrowing());
    flow.start();
    await settle(h);
    expect([h.failures, flow.open, h.sent]).toEqual([[boom], false, []]);
  });

  it("ends the call with the encode refusal when the iterator has no throw(), as an array has", async () => {
    const { flow, host: h } = outflow(["x"]);
    flow.start();
    await settle(h);
    const failure = h.failures[0] as StatusError;
    expect([h.failures.length, failure.code, failure.cause instanceof EncodeError, flow.open]).toEqual([
      1,
      StatusCode.INVALID_ARGUMENT,
      true,
      false,
    ]);
  });

  it("ends the call with the rejection of a next() that rejects", async () => {
    const boom = new Error("next");
    const iterable: AsyncIterable<unknown> = {
      [Symbol.asyncIterator]: () => ({ next: () => Promise.reject(boom) }),
    };
    const { flow, host: h } = outflow(iterable);
    flow.start();
    await settle(h);
    expect([h.failures, flow.open]).toEqual([[boom], false]);
  });

  it("closes a sync iterable whose value rejects, as for await does, and ends the call with it", async () => {
    const boom = new Error("value");
    const closed: string[] = [];
    function* values() {
      try {
        yield Promise.reject(boom);
        yield 2;
      } finally {
        closed.push("finally");
      }
    }
    const { flow, host: h } = outflow(values());
    flow.start();
    await settle(h);
    expect([h.failures, closed, h.sent]).toEqual([[boom], ["finally"], []]);
  });

  it("drops a parked ITEM on stop(), calls return() once and swallows its rejection", async () => {
    const seen = probe();
    const h = outHost();
    h.refuse = "no_credit";
    const { flow } = outflow(counting([1, 2], seen, { returnRejects: true }), h);
    flow.start();
    await settle(h);
    flow.stop();
    flow.stop();
    h.refuse = undefined;
    flow.credited();
    await settle(h);
    expect([h.sent, seen.returns, flow.open, seen.pulls]).toEqual([[], 1, false, [0]]);
  });

  it("drops the result of a next() in flight on stop()", async () => {
    let resolve: (result: IteratorResult<unknown>) => void = () => {};
    const seen = probe();
    const iterable: AsyncIterable<unknown> = {
      [Symbol.asyncIterator]: () => ({
        next: () => new Promise((done) => (resolve = done)),
        return: async () => {
          seen.returns++;
          return { done: true, value: undefined };
        },
      }),
    };
    const { flow, host: h } = outflow(iterable);
    flow.start();
    await settle(h);
    flow.stop();
    resolve({ done: false, value: 1 });
    await settle(h);
    expect([h.sent, seen.returns]).toEqual([[], 1]);
  });

  describe("stop()'s promise", () => {
    interface Gate {
      readonly iterable: AsyncIterable<unknown>;
      next: ((result: IteratorResult<unknown>) => void) | undefined;
      nextFails: ((error: unknown) => void) | undefined;
      returned: (() => void) | undefined;
      returnFails: ((error: unknown) => void) | undefined;
    }

    function gate(): Gate {
      const state: Gate = {
        next: undefined,
        nextFails: undefined,
        returned: undefined,
        returnFails: undefined,
        iterable: {
          [Symbol.asyncIterator]: () => ({
            next: () =>
              new Promise<IteratorResult<unknown>>((resolve, reject) => {
                state.next = resolve;
                state.nextFails = reject;
              }),
            return: () =>
              new Promise<IteratorResult<unknown>>((resolve, reject) => {
                state.returned = () => resolve({ done: true, value: undefined });
                state.returnFails = reject;
              }),
          }),
        },
      };
      return state;
    }

    function watched(promise: Promise<void>): { readonly settled: () => boolean } {
      let done = false;
      void promise.then(() => {
        done = true;
      });
      return { settled: () => done };
    }

    it("stays pending while the pull in flight is, and resolves once it settles", async () => {
      const source = gate();
      const { flow, host: h } = outflow(source.iterable);
      flow.start();
      await settle(h);
      const stopped = watched(flow.stop());
      await settle(h);
      source.returned?.();
      await settle(h);
      expect(stopped.settled()).toBe(false);
      source.next?.({ done: false, value: 1 });
      await settle(h);
      expect(stopped.settled()).toBe(true);
    });

    it("resolves once the pull in flight rejects", async () => {
      const source = gate();
      const { flow, host: h } = outflow(source.iterable);
      flow.start();
      await settle(h);
      const stopped = watched(flow.stop());
      await settle(h);
      source.returned?.();
      source.nextFails?.(new Error("next"));
      await settle(h);
      expect([stopped.settled(), h.failures]).toEqual([true, []]);
    });

    it("stays pending while return() is, and resolves once it settles", async () => {
      const source = gate();
      const { flow, host: h } = outflow(source.iterable);
      flow.start();
      await settle(h);
      source.next?.({ done: false, value: 1 });
      await settle(h);
      const stopped = watched(flow.stop());
      await settle(h);
      expect(stopped.settled()).toBe(false);
      source.returned?.();
      await settle(h);
      expect(stopped.settled()).toBe(true);
    });

    it("resolves once return() rejects", async () => {
      const source = gate();
      const { flow, host: h } = outflow(source.iterable);
      flow.start();
      await settle(h);
      source.next?.({ done: false, value: 1 });
      await settle(h);
      const stopped = watched(flow.stop());
      await settle(h);
      source.returnFails?.(new Error("return"));
      await settle(h);
      expect(stopped.settled()).toBe(true);
    });

    it("resolves at once after the iterable finished", async () => {
      const seen = probe();
      const { flow, host: h } = outflow(counting([], seen));
      flow.start();
      await settle(h);
      const stopped = watched(flow.stop());
      await settle(h);
      expect([stopped.settled(), seen.returns]).toEqual([true, 0]);
    });

    it("resolves at once after the flow ended", async () => {
      const seen = probe();
      const { flow, host: h } = outflow(counting([1], seen));
      flow.start();
      await settle(h);
      flow.left();
      await settle(h);
      const stopped = watched(flow.stop());
      await settle(h);
      expect([numbers(h), stopped.settled(), seen.returns]).toEqual([[1, "END"], true, 0]);
    });

    it("resolves at once for an iterator with no return() and no pull in flight", async () => {
      const { flow, host: h } = outflow([1], outHost());
      const stopped = watched(flow.stop());
      await settle(h);
      expect(stopped.settled()).toBe(true);
    });

    it("waits for the pull in flight of an iterator with no return()", async () => {
      const iterable: AsyncIterable<unknown> = {
        [Symbol.asyncIterator]: () => ({ next: () => new Promise<IteratorResult<unknown>>(() => {}) }),
      };
      const { flow, host: h } = outflow(iterable);
      flow.start();
      await settle(h);
      const stopped = watched(flow.stop());
      await settle(h);
      expect(stopped.settled()).toBe(false);
    });

    it("resolves with the same promise for a second stop()", async () => {
      const source = gate();
      const { flow, host: h } = outflow(source.iterable);
      flow.start();
      await settle(h);
      source.next?.({ done: false, value: 1 });
      await settle(h);
      expect(flow.stop()).toBe(flow.stop());
    });
  });

  it("marks the refusal it throws into the producer as built by this runtime", async () => {
    const caught: unknown[] = [];
    async function* producer(): AsyncGenerator<unknown> {
      try {
        yield "x";
      } catch (error) {
        caught.push(error);
      }
    }
    const { flow, host: h } = outflow(producer());
    flow.start();
    await settle(h);
    const ending = outflow(["x"]);
    ending.flow.start();
    await settle(ending.host);
    expect([isRuntimeFailure(caught[0]), isRuntimeFailure(ending.host.failures[0])]).toEqual([true, true]);
    expect(isRuntimeFailure(new StatusError(StatusCode.INVALID_ARGUMENT, "mine"))).toBe(false);
  });

  it("does not stop an iterable that already finished by calling return()", async () => {
    const seen = probe();
    const { flow, host: h } = outflow(counting([], seen));
    flow.start();
    await settle(h);
    flow.stop();
    await settle(h);
    expect([numbers(h), seen.returns]).toEqual([["END"], 0]);
  });

  it("runs every step through the host's defer, none inside the call that wakes it", async () => {
    const seen = probe();
    const { flow, host: h } = outflow(counting([1, 2], seen));
    flow.start();
    expect(h.tasks.length).toBe(1);
    await settle(h);
    flow.left();
    expect([h.tasks.length, seen.pulls]).toEqual([1, [0]]);
  });

  it("still sends every item, one pull per left(), when the host's send reports left() before it returns", async () => {
    const seen = probe();
    const h = outHost();
    const { flow } = outflow(counting([1, 2, 3], seen), h);
    h.onItem = () => flow.left();
    flow.start();
    await settle(h);
    expect([numbers(h), seen.pulls]).toEqual([[1, 2, 3, "END"], [0, 1, 2, 3]]);
  });
});

describe("Outflow with a producer that throws at an ending", () => {
  const boom = new Error("producer");
  const fail = (): never => {
    throw boom;
  };

  function producer(parts: Record<string, unknown>, seen: Probe): AsyncIterable<unknown> {
    const iterator = {
      return: () => {
        seen.returns++;
        return Promise.resolve({ done: true, value: undefined });
      },
    };
    const own = Object.getOwnPropertyDescriptors(parts);
    return { [Symbol.asyncIterator]: () => Object.defineProperties(iterator, own) as AsyncIterator<unknown> };
  }

  it.each([
    ["a next() that resolves to no result", { next: async () => undefined }, TypeError, 1],
    ["a result whose done getter throws", { next: async () => ({ get done() { return fail(); } }) }, boom, 1],
    ["a result whose value getter throws", { next: async () => ({ done: false, get value() { return fail(); } }) }, boom, 1],
    ["a next() that throws before it returns", { next: fail }, boom, 0],
  ])("ends the call for %s, calling return() as a failed pull allows", async (_, parts, expected, returns) => {
    const seen = probe();
    const { flow, host: h } = outflow(producer(parts, seen));
    flow.start();
    await settle(h);
    expect(h.failures).toHaveLength(1);
    if (expected === TypeError) expect(h.failures[0]).toBeInstanceOf(TypeError);
    else expect(h.failures[0]).toBe(expected);
    expect([flow.open, h.sent, seen.returns]).toEqual([false, [], returns]);
  });

  it("ends the call with what the iterator's throw getter throws when a value does not encode", async () => {
    const seen = probe();
    const parts = { next: async () => ({ done: false, value: "not a number" }), get throw() { return fail(); } };
    const { flow, host: h } = outflow(producer(parts, seen));
    flow.start();
    await settle(h);
    expect([h.failures, flow.open, h.sent, seen.returns]).toEqual([[boom], false, [], 1]);
  });

  it.each([
    ["a return() that throws before it returns", { next: () => new Promise(() => {}), return: fail }],
    ["a return getter that throws", { next: () => new Promise(() => {}), get return() { return fail(); } }],
    [
      "a return() whose result has a then getter that throws",
      { next: () => new Promise(() => {}), return: () => ({ get then() { return fail(); } }) },
    ],
  ])("swallows %s on stop(), sending nothing", async (_, parts) => {
    const { flow, host: h } = outflow(producer(parts, probe()));
    flow.start();
    await settle(h);
    expect(() => flow.stop()).not.toThrow();
    await settle(h);
    expect([h.failures, h.sent, flow.open]).toEqual([[], [], false]);
  });

  it("reads the iterator's return getter only through defer, after stop() has returned", async () => {
    let reads = 0;
    const parts = {
      next: () => new Promise(() => {}),
      get return() {
        reads++;
        return undefined;
      },
    };
    const { flow, host: h } = outflow(producer(parts, probe()));
    flow.start();
    await settle(h);
    flow.stop();
    expect([reads, h.tasks.length]).toEqual([0, 1]);
    await settle(h);
    expect([reads, h.failures, h.sent]).toEqual([1, [], []]);
  });
});
