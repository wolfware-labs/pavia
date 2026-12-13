import { describe, expect, it } from "vitest";
import { capLines, describeFrame, MAX_LOG_LINES } from "../src/frame-log.js";

describe("describeFrame", () => {
  it("reads as who sent what on which stream", () => {
    expect(describeFrame({ direction: "sent", stream: 0, type: "HELLO", bytes: 41 })).toBe("sent HELLO #0, 41 bytes");
  });

  it("adds the method of a CALL or NOTIFY", () => {
    expect(describeFrame({ direction: "sent", stream: 2, type: "CALL", bytes: 17, method: "greeting/hello" })).toBe(
      "sent CALL #2 greeting/hello, 17 bytes",
    );
  });

  it("says byte for one byte", () => {
    expect(describeFrame({ direction: "received", stream: 2, type: "END", bytes: 1 })).toBe("received END #2, 1 byte");
  });

  it("shows a message that did not split without a stream", () => {
    expect(describeFrame({ direction: "received", stream: undefined, type: "undecodable", bytes: 3 })).toBe(
      "received undecodable, 3 bytes",
    );
  });
});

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
    expect([MAX_LOG_LINES, kept.length, kept[0], kept.at(-1)]).toEqual([200, 200, "50", "249"]);
  });
});
