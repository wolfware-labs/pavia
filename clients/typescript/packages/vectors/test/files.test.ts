import { describe, expect, it } from "vitest";
import { files } from "../src/files.js";

describe("files", () => {
  it("returns the json files of a vector kind sorted by name with their parsed documents", () => {
    const read = files("frames");
    expect(read.map(({ file }) => file)).toEqual(["calls.json", "handshake.json", "invalid.json", "typed.json"]);
    for (const { file, doc } of read) {
      expect(doc["group"]).toBe(file.replace(/\.json$/, ""));
      expect(Array.isArray(doc["cases"])).toBe(true);
    }
  });
});
