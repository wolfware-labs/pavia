import assert from "node:assert/strict";
import { execFileSync } from "node:child_process";
import { after, before, describe, it } from "node:test";

import { runScript, sandbox, writeTag } from "./testing.mjs";

const box = sandbox();
let signer;
let stranger;
const tag = "v0.1.0";
const ref = `refs/tags/${tag}`;

before(() => {
  signer = box.identity("release");
  stranger = box.identity("stranger");
});
after(box.cleanup);

async function planned({ resume = false, base = "0.0.0", abandoned = false } = {}) {
  const repo = box.repository(signer.env).write(".github/release-signers", signer.signer + "\n");
  repo.commit("chore: add signer").tag("v0.0.0");
  if (base !== "0.0.0") repo.commit("feat: prior release").tag(`v${base}`);
  if (abandoned) repo.write("scripts/release/abandoned.txt", base + "\n");
  repo.commit("feat: example");
  if (resume) repo.tag(tag);
  repo.push();
  const digest = (await repo.run("recheck.mjs", "--snapshot")).trim();
  assert.match(digest, /^[a-f0-9]{64}$/);
  const env = {
    ...signer.env,
    VERSION: "0.1.0",
    PLANNED_HEAD: repo.head(),
    PLANNED_SHA: repo.head(),
    PLANNED_TAGS: digest,
    PLANNED_RESUME: String(resume),
  };
  const check = async () => (await runScript("recheck.mjs", [], { cwd: repo.cwd, env })).stdout.trim();
  return { repo, env, check };
}

describe("recheck.mjs", () => {
  for (const resume of [false, true]) {
    it(`accepts an unchanged plan with resume=${resume}`, async () => {
      const { check } = await planned({ resume });
      assert.equal(await check(), `tagged=${resume}`);
    });
  }

  it("requires a fresh release to use the planned main head", async () => {
    const { repo, env, check } = await planned();
    env.PLANNED_SHA = repo.git("rev-parse", "HEAD^").trim();
    await assert.rejects(check(), /release commit/);
  });

  it("accepts a resumed release at its signed commit behind main", async () => {
    const { repo, env, check } = await planned({ resume: true });
    repo.commit("docs: add example").push();
    env.PLANNED_HEAD = repo.head();
    assert.equal(await check(), "tagged=true");
  });

  for (const [base, allowed, refused] of [
    ["0.0.0", ["0.0.1", "0.1.0"], ["1.0.0", "99.0.0"]],
    ["0.1.0", ["0.1.1", "0.2.0"], ["0.1.0", "0.0.9", "0.3.0", "1.0.0"]],
    ["1.2.3", ["1.2.4", "1.3.0", "2.0.0"], ["1.2.5", "2.0.1"]],
  ]) {
    it(`accepts only the next release steps from v${base}`, async () => {
      const { env, check } = await planned({ base });
      for (const version of allowed) {
        env.VERSION = version;
        assert.equal(await check(), "tagged=false");
      }
      for (const version of refused) {
        env.VERSION = version;
        await assert.rejects(check(), /next release step|different commit/, version);
      }
    });
  }

  it("counts an abandoned tag as an occupied version", async () => {
    const { env, check } = await planned({ base: "0.1.0", abandoned: true });
    env.VERSION = "0.2.0";
    assert.equal(await check(), "tagged=false");
    for (const version of ["0.1.0", "0.3.0"]) {
      env.VERSION = version;
      await assert.rejects(check(), /next release step|different commit/, version);
    }
  });

  it("refuses a change to main", async () => {
    const { repo, check, env } = await planned();
    repo.commit("docs: amend guide").push();
    await assert.rejects(check(), (error) => {
      return error.stderr.includes(env.PLANNED_HEAD) && error.stderr.includes(repo.head());
    });
  });

  for (const change of ["add", "remove", "move"]) {
    it(`refuses to ${change} another remote tag`, async () => {
      const { repo, check } = await planned();
      if (change === "add") repo.tag("v0.0.1").push();
      if (change === "remove") repo.git("push", "origin", ":refs/tags/v0.0.0");
      if (change === "move") repo.git("push", "--force", "origin", "HEAD:refs/tags/v0.0.0");
      await assert.rejects(check(), /tag digest/);
    });
  }

  it("refuses a planned resume whose remote tag was removed", async () => {
    const { repo, check } = await planned({ resume: true });
    repo.git("push", "origin", `:${ref}`);
    await assert.rejects(check(), /v0\.1\.0.*missing/);
  });

  it("refuses a changed preexisting target tag even at the planned commit", async () => {
    const { repo, check } = await planned({ resume: true });
    repo.git("tag", "-s", "-f", "-m", "different notes", tag);
    repo.git("push", "--force", "origin", ref);
    await assert.rejects(check(), /tag digest/);
  });

  it("accepts only the signed planned tag added after the original plan", async () => {
    const { repo, check } = await planned();
    repo.tag(tag).push();
    assert.equal(await check(), "tagged=true");
  });

  for (const kind of ["lightweight", "unsigned", "unlisted signer", "wrong commit", "second extra tag"]) {
    it(`refuses a post-tag retry with ${kind}`, async () => {
      const { repo, check } = await planned();
      if (kind === "lightweight") repo.git("update-ref", ref, repo.head());
      if (kind === "unsigned") repo.git("update-ref", ref, writeTag(repo, tag, repo.head()));
      if (kind === "unlisted signer") {
        execFileSync("git", ["tag", "-s", "-m", tag, tag], { cwd: repo.cwd, env: stranger.env });
      }
      if (kind === "wrong commit") repo.git("tag", "-s", "-m", tag, tag, "HEAD^");
      if (kind === "second extra tag") repo.tag(tag).tag("v0.0.1");
      repo.push();
      await assert.rejects(check(), /not an annotated tag|signature|points at|tag digest/);
    });
  }
});
