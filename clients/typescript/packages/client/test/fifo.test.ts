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

  it("inserts counting from the front that is left after shifts", () => {
    const fifo = new Fifo<string>();
    for (const s of ["a", "b", "c", "d"]) fifo.push(s);
    fifo.shift();
    fifo.insert(0, "x");
    fifo.insert(2, "y");
    expect(drain(fifo)).toEqual(["x", "b", "y", "c", "d"]);
  });

  it("truncates to the first items that are left after shifts", () => {
    const fifo = new Fifo<number>();
    for (let n = 1; n <= 6; n++) fifo.push(n);
    fifo.shift();
    fifo.truncate(2);
    expect([fifo.length, drain(fifo)]).toEqual([2, [2, 3]]);
    fifo.truncate(0);
    fifo.push(7);
    expect(drain(fifo)).toEqual([7]);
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
});
