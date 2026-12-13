import { describe, expect, it } from "vitest";
import { describeFrame } from "../src/frame-log.js";

describe("describeFrame", () => {
  it("reads as who sent what on which stream", () => {
    expect(describeFrame({ direction: "sent", at: 0, stream: 0, type: "HELLO", bytes: 41 }))
      .toBe("sent HELLO #0, 41 bytes");
  });

  it("adds the method of a CALL or NOTIFY", () => {
    expect(describeFrame({ direction: "sent", at: 0, stream: 2, type: "CALL", bytes: 17, method: "greeting/hello" }))
      .toBe("sent CALL #2 greeting/hello, 17 bytes");
  });

  it("says byte for one byte", () => {
    expect(describeFrame({ direction: "received", at: 0, stream: 2, type: "END", bytes: 1 }))
      .toBe("received END #2, 1 byte");
  });

  it("shows a message that did not split without a stream", () => {
    expect(describeFrame({ direction: "received", at: 0, stream: undefined, type: "undecodable", bytes: 3 })).toBe(
      "received undecodable, 3 bytes",
    );
  });
});
