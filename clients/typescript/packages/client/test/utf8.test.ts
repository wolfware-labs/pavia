import { describe, expect, it } from "vitest";
import { utf8Length } from "../src/utf8.js";

describe("utf8Length", () => {
  it("counts what TextEncoder writes, a lone surrogate as U+FFFD", () => {
    const encoder = new TextEncoder();
    const texts = ["", "trace", "é", "€", "😀", "a\u{10FFFF}b", "\ud800", "x\udc00", "\ud800\ud800", "\udc00\ud800"];
    for (const text of texts) {
      expect(utf8Length(text), JSON.stringify(text)).toBe(encoder.encode(text).length);
    }
  });

  it("counts a range as the slice it names, a pair cut at either end as lone surrogates", () => {
    const encoder = new TextEncoder();
    const text = "aé😀€😀b";
    for (let start = 0; start <= text.length; start++) {
      for (let end = start; end <= text.length; end++) {
        const label = `${start}..${end}`;
        expect(utf8Length(text, start, end), label).toBe(encoder.encode(text.slice(start, end)).length);
      }
    }
  });
});
