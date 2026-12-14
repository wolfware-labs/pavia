
import assert from "node:assert/strict";
import { execFileSync } from "node:child_process";
import { mkdirSync, writeFileSync } from "node:fs";
import { join } from "node:path";
import { after, before, describe, it } from "node:test";

import { SIGNERS, tagProblem } from "./check-tag.mjs";
import { sandbox } from "./testing.mjs";

const box = sandbox();
let release;
let stranger;
let signers;

before(() => {
  release = box.identity("release");
  stranger = box.identity("stranger");
  signers = join(box.dir, "release-signers");
  writeFileSync(signers, `${release.signer}\n`);
});

after(box.cleanup);

function released() {
  return box.repository(release.env).commit("feat: a").tag("v0.1.0").push();
}

const problem = (repo, tag, commit = repo.head(), branch = "origin/main") =>
  tagProblem({ cwd: repo.cwd, env: release.env, tag, commit, signers, branch });

describe("tagProblem", () => {
  it("accepts a signed tag at the commit, on main", () => {
    assert.equal(problem(released(), "v0.1.0"), null);
  });

  it("refuses a missing tag", () => {
    assert.match(problem(released(), "v9.9.9"), /does not exist/);
  });

  it("refuses a lightweight tag", () => {
    const repo = released();
    repo.git("update-ref", "refs/tags/v0.2.0", repo.head());
    assert.match(problem(repo, "v0.2.0"), /not an annotated tag/);
  });

  it("refuses an unsigned tag object", () => {
    const repo = released();
    repo.git("update-ref", "refs/tags/v0.2.0", writeTag(repo, "v0.2.0", repo.head()));
    assert.match(problem(repo, "v0.2.0"), /no signature from a key in/);
  });

  it("refuses a tag signed by a key the file does not list", () => {
    const repo = released();
    execFileSync("git", ["tag", "-s", "-m", "v0.2.0", "v0.2.0"], { cwd: repo.cwd, env: stranger.env });
    assert.match(problem(repo, "v0.2.0"), /no signature from a key in/);
  });

  it("refuses a signed tag object reused under another name", () => {
    const repo = released();
    repo.git("update-ref", "refs/tags/v0.9.0", repo.git("rev-parse", "refs/tags/v0.1.0").trim());
    assert.match(problem(repo, "v0.9.0"), /tag object named otherwise/);
  });

  it("refuses a renamed tag whose message names the new name", () => {
    const repo = box.repository(release.env).commit("feat: a").tag("v0.1.0", "v0.1.0\n\ntag v0.9.0\n").push();
    repo.git("update-ref", "refs/tags/v0.9.0", repo.git("rev-parse", "refs/tags/v0.1.0").trim());
    assert.match(problem(repo, "v0.9.0"), /tag object named otherwise/);
  });

  it("refuses a tag at another commit than the one built", () => {
    const repo = released();
    const tagged = repo.head();
    repo.commit("fix: b").push();
    assert.match(problem(repo, "v0.1.0", repo.head()), new RegExp(`points at ${tagged}`));
  });

  it("refuses a tag that is not on the branch", () => {
    const repo = released();
    repo.git("checkout", "-q", "-b", "side");
    repo.commit("feat: side").tag("v0.2.0");
    assert.match(problem(repo, "v0.2.0"), /is not on origin\/main/);
  });
});


describe("tagProblem arguments", () => {
  it("refuses a tag name that is not a release version", () => {
    const repo = released();
    for (const name of ["-x", "v1", "main", "v0.1.0-rc.1", "v0.1.0\n", "refs/tags/v0.1.0"]) {
      assert.match(problem(repo, name), /not a release tag name/, JSON.stringify(name));
    }
  });

  it("refuses a commit that is not a full id", () => {
    const repo = released();
    for (const commit of ["HEAD", repo.head().slice(0, 12), repo.head().toUpperCase(), "--all"]) {
      assert.match(problem(repo, "v0.1.0", commit), /not a full commit id/, commit);
    }
  });

  it("refuses a branch that could be read as an option", () => {
    const repo = released();
    assert.match(problem(repo, "v0.1.0", repo.head(), "--all"), /not a branch name/);
  });
});

describe("check-tag.mjs", () => {
  it("reads .github/release-signers from the repository by default", async () => {
    const repo = released();
    mkdirSync(join(repo.cwd, ".github"));
    writeFileSync(join(repo.cwd, SIGNERS), `${release.signer}\n`);
    assert.match(await repo.run("check-tag.mjs", "v0.1.0", repo.head()), /v0\.1\.0: signed/);
  });

  it("takes the branch and the signers file as options", async () => {
    const repo = released();
    const output = await repo.run("check-tag.mjs", "v0.1.0", repo.head(), "--signers", signers, "--branch", "main");
    assert.match(output, /v0\.1\.0: signed, on main/);
  });

  it("exits 1 naming the problem when the tag is refused", async () => {
    const repo = released();
    await assert.rejects(repo.run("check-tag.mjs", "v9.9.9", repo.head(), "--signers", signers), (error) => {
      assert.equal(error.code, 1);
      assert.match(error.stderr, /v9\.9\.9 does not exist/);
      return true;
    });
  });

  it("exits 2 without a tag and a commit", async () => {
    const repo = released();
    await assert.rejects(repo.run("check-tag.mjs", "v0.1.0"), (error) => error.code === 2);
  });
});

function writeTag(repo, name, commit) {
  const object = `object ${commit}\ntype commit\ntag ${name}\n` +
    "tagger release <release@example.com> 0 +0000\n\nunsigned\n";
  return execFileSync("git", ["hash-object", "-t", "tag", "-w", "--stdin"], {
    cwd: repo.cwd,
    env: release.env,
    input: object,
    encoding: "utf8",
  }).trim();
}

