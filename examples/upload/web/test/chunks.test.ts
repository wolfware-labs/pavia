import { expect, test } from "vitest";
import { chunks } from "../src/chunks.js";

test("splits a browser read at the item limit and preserves every byte", async () => {
  const data = Uint8Array.from({ length: 65_543 }, (_, i) => i % 251);
  let offset = 0;
  for await (const item of chunks(new Blob([data]))) {
    expect(item.byteLength).toBeGreaterThan(0);
    expect(item.byteLength).toBeLessThanOrEqual(32_768);
    expect(item).toEqual(data.slice(offset, offset + item.byteLength));
    offset += item.byteLength;
  }
  expect(offset).toBe(data.byteLength);
});

test("an empty file yields no items", async () => {
  for await (const item of chunks(new Blob([]))) {
    throw new Error(`unexpected item of ${item.byteLength} bytes`);
  }
});
