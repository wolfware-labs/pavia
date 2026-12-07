import { describe, expect, it } from "vitest";
import {
  type Codec,
  type ContractType,
  DataError,
  encodeData,
  mapFailures,
  type Meta,
  StatusCode,
  StatusError,
} from "../src/index.js";
import { type InflowHost, Inflow, ItemQueue } from "../src/streams.js";

function bytesOf(...values: number[]): Uint8Array {
  return new Uint8Array(values);
}

describe("ItemQueue", () => {
  it("gives the items back in order, each with its own length", () => {
    const queue = new ItemQueue();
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
    const queue = new ItemQueue();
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

  it("copies what it is given, so a later change to the source does not reach the item", () => {
    const queue = new ItemQueue();
    const source = bytesOf(7, 8, 9);
    queue.push(source.subarray(1));
    source.fill(0);
    expect([...(queue.shift() ?? [])]).toEqual([8, 9]);
  });

  it("drops every waiting item on clear and takes new ones after", () => {
    const queue = new ItemQueue();
    queue.push(bytesOf(1));
    queue.push(bytesOf(2));
    queue.clear();
    expect([queue.length, queue.shift()]).toEqual([0, undefined]);
    queue.push(bytesOf(3));
    expect([...(queue.shift() ?? [])]).toEqual([3]);
  });
});

interface TestHost extends InflowHost {
  readonly grants: number[];
  readonly undecodable: (cause: DataError) => StatusError;
  readonly refused: DataError[];
  readonly handed: Meta[];
  stops: number;
}

function host(codec: Codec = "cbor"): TestHost {
  const grants: number[] = [];
  const refused: DataError[] = [];
  const handed: Meta[] = [];
  const test: TestHost = {
    codec,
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

  it("does not stop the call on return() or throw() after END or a failure", async () => {
    for (const close of [(f: Inflow) => f.end(), (f: Inflow) => f.error(new StatusError(StatusCode.ABORTED, "x"))]) {
      const { flow, host: h } = inflow();
      close(flow);
      await flow.return();
      await rejection(flow.throw(new Error("late")));
      expect(h.stops).toBe(0);
    }
  });

  it("reads items with the host's codec", async () => {
    const { flow } = inflow("u32", host("json"));
    flow.item(new TextEncoder().encode("12"));
    await expect(flow.next()).resolves.toEqual({ done: false, value: 12 });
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
