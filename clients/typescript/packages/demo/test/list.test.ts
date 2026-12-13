import { describe, expect, it } from "vitest";
import { capLines, MAX_LINES } from "../src/list.js";

describe("capLines", () => {
  it("keeps the newest lines and drops the oldest", () => {
    expect(capLines(["a", "b", "c"], 2)).toEqual(["b", "c"]);
    expect(capLines(["a", "b"], 2)).toEqual(["a", "b"]);
  });

  it("keeps the newest items of any type", () => {
    const items = [{ direction: "sent" }, { direction: "received" }, { direction: "sent" }];
    expect(capLines(items, 2)).toEqual([{ direction: "received" }, { direction: "sent" }]);
  });

  it("caps at 200 lines by default", () => {
    const lines = Array.from({ length: 250 }, (_, index) => String(index));
    const kept = capLines(lines);
    expect([MAX_LINES, kept.length, kept[0], kept.at(-1)]).toEqual([200, 200, "50", "249"]);
  });
});
