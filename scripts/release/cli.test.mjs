import assert from "node:assert/strict";
import { describe, it } from "node:test";

import { runScript } from "./testing.mjs";

describe("the release scripts' command line", () => {
  for (const [script, ...args] of [
    ["next.mjs", "--bogus"],
    ["next.mjs", "extra"],
    ["next.mjs", "--branch", "-x"],
    ["next.mjs", "--branch", ""],
    ["next.mjs", "--branch", "has space"],
    ["check-tag.mjs", "v0.1.0"],
    ["check-tag.mjs", "v0.1.0", "abc", "--bogus"],
    ["check-tag.mjs", "v0.1.0", "abc", "extra"],
    ["stamp.mjs"],
    ["stamp.mjs", "1.0.0", "2.0.0"],
    ["stamp.mjs", "1.0"],
    ["missing.mjs", "crates"],
    ["missing.mjs", "docker", "0.1.0"],
    ["missing.mjs", "crates", "v0.1.0"],
  ]) {
    it(`exits 2 for ${script} ${JSON.stringify(args)}`, async () => {
      await assert.rejects(runScript(script, args), (error) => {
        assert.equal(error.code, 2);
        assert.match(error.stderr, new RegExp(`usage: ${script}`));
        return true;
      });
    });
  }
});
