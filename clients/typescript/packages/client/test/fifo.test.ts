import { describe, expect, it } from "vitest";
import { Fifo } from "../src/fifo.js";

function drain<T>(fifo: Fifo<T>): T[] {
  const out: T[] = [];
  for (let item = fifo.shift(); item !== undefined; item = fifo.shift()) out.push(item);
  return out;
}

describe("Fifo", () => {
  it("returns items in the order they were pushed, then undefined", () => {
    const fifo = new Fifo<number>();
    for (const n of [1, 2, 3]) fifo.push(n);
    expect([fifo.length, fifo.shift(), fifo.length]).toEqual([3, 1, 2]);
    fifo.push(4);
    expect([drain(fifo), fifo.length, fifo.shift()]).toEqual([[2, 3, 4], 0, undefined]);
  });

  it("drops every item left after shifts when cleared, and takes new ones after", () => {
    const fifo = new Fifo<number>();
    for (let n = 1; n <= 6; n++) fifo.push(n);
    fifo.shift();
    fifo.clear();
    expect([fifo.length, fifo.shift()]).toEqual([0, undefined]);
    fifo.push(7);
    expect(drain(fifo)).toEqual([7]);
  });

  it("keeps only the items retain accepts, in order, after shifts, and takes new ones after", () => {
    const fifo = new Fifo<number>();
    for (let n = 1; n <= 6; n++) fifo.push(n);
    fifo.shift();
    fifo.shift();
    fifo.retain((n) => n % 2 === 0);
    expect(fifo.length).toBe(2);
    fifo.push(7);
    expect(drain(fifo)).toEqual([4, 6, 7]);
    fifo.push(8);
    fifo.retain(() => false);
    expect([fifo.length, fifo.shift()]).toEqual([0, undefined]);
  });

  it("keeps its order across many pushes and shifts that never empty it", () => {
    const fifo = new Fifo<number>();
    const taken: number[] = [];
    for (let n = 0; n < 1000; n++) {
      fifo.push(n);
      fifo.push(n + 0.5);
      taken.push(fifo.shift() as number);
    }
    expect(taken.slice(0, 4)).toEqual([0, 0.5, 1, 1.5]);
    expect([fifo.length, fifo.shift()]).toEqual([1000, 500]);
  });

  it("keeps at most twice its length of backing items while it drains", () => {
    const fifo = new Fifo<number>();
    const backing = () => (fifo as unknown as { items: unknown[] }).items.length;
    for (let n = 0; n < 10_000; n++) fifo.push(n);
    let widest = 0;
    while (fifo.length > 0) {
      fifo.shift();
      widest = Math.max(widest, backing() - 2 * fifo.length);
    }
    expect([widest <= 1, backing()]).toEqual([true, 0]);
  });

  it("says whether a waiting item satisfies a test, and ignores the ones already taken", () => {
    const fifo = new Fifo<number>();
    for (const n of [1, 2, 3]) fifo.push(n);
    fifo.shift();
    const found = [fifo.some((n) => n === 3), fifo.some((n) => n === 1), new Fifo<number>().some(() => true)];
    expect(found).toEqual([true, false, false]);
  });
});
