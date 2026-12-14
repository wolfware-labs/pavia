import assert from "node:assert/strict";
import { writeFileSync } from "node:fs";
import { join } from "node:path";
import { after, before, it } from "node:test";

import { SIGNERS, verifyTagArgs } from "./check-tag.mjs";
import { sandbox } from "./testing.mjs";

const box = sandbox();
let identity;
let other;
before(() => {
  identity = box.identity("release");
  other = box.identity("other");
});
after(box.cleanup);

for (const allowed of [true, false]) {
  it(allowed ? "pushes the verified signed tag" : "refuses an unlisted signing key before pushing", async () => {
    const repo = box.repository(identity.env).write(SIGNERS, (allowed ? identity : other).signer + "\n");
    repo.commit("feat: add calls").push();
    const key = join(box.dir, "release-key");
    const notes = join(repo.cwd, "notes.md");
    const body = "# Release notes\n\nFix a call.\n";
    writeFileSync(notes, body);
    const run = repo.run("tag.mjs", key, "0.1.0", repo.head(), notes);
    if (allowed) {
      await run;
      repo.git(...verifyTagArgs(SIGNERS, "v0.1.0"));
      assert.ok(repo.git("cat-file", "tag", "v0.1.0").includes(body));
      const remote = repo.git("ls-remote", "origin", "refs/tags/v0.1.0^{}");
      assert.equal(remote.trim().split("\t")[0], repo.head());
    } else {
      await assert.rejects(run, /verify-tag/);
      assert.equal(repo.git("ls-remote", "origin", "refs/tags/v0.1.0"), "");
    }
  });
}
