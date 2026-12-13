import { describe, expect, it } from "vitest";
import { Lines } from "../src/lines.js";

async function take(lines: Lines, count: number): Promise<string[]> {
  const taken: string[] = [];
  for await (const line of lines) {
    taken.push(line);
    if (taken.length === count) break;
  }
  return taken;
}

describe("Lines", () => {
  it("hands out the lines pushed before the reader waits, in order", async () => {
    const lines = new Lines();
    lines.push("a");
    lines.push("b");
    expect(await take(lines, 2)).toEqual(["a", "b"]);
  });

  it("hands a line pushed while the reader waits to that reader", async () => {
    const lines = new Lines();
    const reading = take(lines, 2);
    lines.push("a");
    await Promise.resolve();
    lines.push("b");
    expect(await reading).toEqual(["a", "b"]);
  });

  it("finishes the iteration after the queued lines once it ends", async () => {
    const lines = new Lines();
    lines.push("a");
    lines.end();
    const seen: string[] = [];
    for await (const line of lines) seen.push(line);
    expect(seen).toEqual(["a"]);
  });

  it("finishes a waiting reader when it ends", async () => {
    const lines = new Lines();
    const seen: string[] = [];
    const reading = (async () => {
      for await (const line of lines) seen.push(line);
    })();
    lines.end();
    await reading;
    expect(seen).toEqual([]);
  });

  it("drops a line pushed after it ended", async () => {
    const lines = new Lines();
    lines.end();
    lines.push("late");
    const seen: string[] = [];
    for await (const line of lines) seen.push(line);
    expect(seen).toEqual([]);
  });
});
