import assert from "node:assert/strict";
import { copyFileSync, readFileSync } from "node:fs";
import { join } from "node:path";
import { after, before, describe, it } from "node:test";

import { isPrerelease, releaseRules } from "./next.mjs";
import { runScript, sandbox } from "./testing.mjs";

const CODEC = `[package]
name = "pavia-codec"
version = "0.0.0"
edition = "2024"
description = "A crate of the throwaway repository"
license = "MIT"
`;

const box = sandbox();
let env;
let signer;

before(() => {
  ({ env, signer } = box.identity("release"));
});

after(box.cleanup);

const repository = () =>
  box.repository(env).write(".github/release-signers", signer + "\n").commit("chore: add signer");

async function registry(...versions) {
  const fake = await box.registry();
  fake.publish(...versions);
  fake.release(...versions);
  return fake;
}

async function next(repo, fake, ...args) {
  const { stdout } = await runScript("next.mjs", args, { cwd: repo.cwd, env: { ...env, ...fake.env } });
  return JSON.parse(stdout);
}

const addCodec = (repo) =>
  repo
    .write("crates/pavia-codec/Cargo.toml", CODEC)
    .write("crates/pavia-codec/src/lib.rs", "");

const abandon = (repo, ...versions) =>
  repo.write("scripts/release/abandoned.txt", versions.map((v) => `${v}\n`).join(""));

describe("releaseRules and isPrerelease", () => {
  it("make a breaking change a minor release before 1.0 only", () => {
    assert.deepEqual(releaseRules("0.4.2"), [{ breaking: true, release: "minor" }]);
    assert.deepEqual(releaseRules("1.0.0"), []);
    assert.deepEqual(releaseRules("10.2.0"), []);
  });

  it("mark every version below 1.0.0 as a pre-release", () => {
    assert.equal(isPrerelease("0.0.1"), true);
    assert.equal(isPrerelease("0.9.9"), true);
    assert.equal(isPrerelease("1.0.0"), false);
  });
});

describe("next.mjs", { concurrency: true }, () => {
  it("removes the job token before loading and calling semantic-release", async () => {
    const repo = repository().tag("v0.1.0").commit("feat: add a flag").push();
    const fake = await registry("0.1.0");
    const module = "node_modules/semantic-release";
    repo.write(`${module}/package.json`, JSON.stringify({ type: "module", exports: "./index.js" }));
    repo.write(`${module}/index.js`, `
      import { writeFileSync } from "node:fs";
      const atImport = Object.hasOwn(process.env, "GH_TOKEN");
      export default function (options, { env }) {
        writeFileSync("observed.json", JSON.stringify({ atImport, atCall: Object.hasOwn(env, "GH_TOKEN") }));
        return false;
      }
    `);
    for (const name of ["next.mjs", "cli.mjs", "missing.mjs", "owners.txt", "check-tag.mjs", "crates.mjs", "stamp.mjs"]) {
      copyFileSync(new URL(name, import.meta.url), join(repo.cwd, name));
    }
    await runScript(join(repo.cwd, "next.mjs"), [], { cwd: repo.cwd, env: { ...env, ...fake.env } });
    assert.deepEqual(
      JSON.parse(readFileSync(join(repo.cwd, "observed.json"), "utf8")),
      { atImport: false, atCall: false },
    );
  });

  for (const kind of ["lightweight", "unlisted signer"]) {
    it(`requires an admin to delete a reachable ${kind} tag`, async () => {
      const repo = repository().tag("v0.0.0").commit("feat: add a flag");
      if (kind === "lightweight") {
        repo.git("update-ref", "refs/tags/v0.1.0", repo.head());
      } else {
        const other = box.identity("other-release");
        const key = join(other.env.HOME, "other-release-key.pub");
        repo.git("-c", `user.signingkey=${key}`, "tag", "-s", "-m", "v", "v0.1.0");
      }
      repo.push();
      await assert.rejects(next(repo, await registry()), (error) => {
        assert.match(error.stderr, /v0\.1\.0 was never a release/);
        assert.match(error.stderr, /repository admin must delete/);
        return true;
      });
    });
  }

  describe("after a signing key rotation", () => {
    let retired;
    before(() => { retired = box.identity("retired"); });

    function rotatedRepository() {
      const repo = box.repository(env).write(".github/release-signers", retired.signer + "\n");
      repo.commit("feat: add calls");
      const key = join(retired.env.HOME, "retired-key.pub");
      repo.git("-c", `user.signingkey=${key}`, "tag", "-s", "-m", "first release", "v0.1.0");
      return repo.write(".github/release-signers", signer + "\n")
        .commit("chore: rotate signer").commit("feat: add flag");
    }

    it("plans past a completed release signed by the retired key", async () => {
      const repo = rotatedRepository().push();
      const fake = await registry("0.1.0");
      const planned = await next(repo, fake);
      assert.equal(planned.version, "0.2.0");
      assert.equal(planned.resume, false);
      repo.tag("v0.2.0").push();
      const resumed = await next(repo, fake);
      assert.equal(resumed.version, "0.2.0");
      assert.equal(resumed.resume, true);
    });

    for (const [item, setting] of [
      ["crate", "PAVIA_CRATES_INDEX"],
      ["npm package", "PAVIA_NPM_REGISTRY"],
      ["GitHub release", "GITHUB_API_URL"],
    ]) {
      it(`refuses the retired signer while the ${item} is missing`, async () => {
        const repo = rotatedRepository().push();
        const fake = await registry("0.1.0");
        const empty = await registry();
        fake.env[setting] = empty.url;
        const refused = (error) => /v0\.1\.0 was never a release: .*no signature from a key in/.test(error.stderr);
        await assert.rejects(next(repo, fake), refused);
        repo.tag("v0.2.0").push();
        await assert.rejects(next(repo, fake), refused);
      });
    }
  });

  it("refuses a repository with no v* tag, naming the seed step", async () => {
    const repo = repository().commit("feat: a").push();
    await assert.rejects(next(repo, await registry()), /seed tag v0\.0\.0/);
  });

  for (const [from, message, version, previous, text] of [
    ["v0.0.0", "fix: repair the frame", "0.0.1", null, "repair the frame"],
    ["v0.0.0", "feat: add a flag", "0.1.0", null, "add a flag"],
    ["v0.0.0", "feat!: drop a flag", "0.1.0", null, "drop a flag"],
    ["v0.1.0", "fix: repair the frame", "0.1.1", "0.1.0", "repair the frame"],
    ["v0.1.0", "feat!: drop a flag", "0.2.0", "0.1.0", "drop a flag"],
    ["v0.1.0", "fix: repair the frame\n\nBREAKING CHANGE: the frame is new", "0.2.0", "0.1.0", "repair the frame"],
    ["v0.1.0", "feat(cli): add a flag (#12)", "0.2.0", "0.1.0", "add a flag"],
    ["v1.0.0", "feat: add a flag", "1.1.0", "1.0.0", "add a flag"],
    ["v1.0.0", "feat!: drop a flag", "2.0.0", "1.0.0", "drop a flag"],
  ]) {
    it(`makes ${JSON.stringify(message.split("\n")[0])} after ${from} ${version}`, async () => {
      const repo = repository().tag(from).commit(message).push();
      const release = await next(repo, await registry(from.slice(1)));
      assert.equal(release.version, version);
      assert.equal(release.prerelease, isPrerelease(version));
      assert.equal(release.resume, false);
      assert.equal(release.previous, previous);
      assert.equal(release.sha, repo.head());
      assert.ok(release.notes.includes(text), release.notes);
      assert.ok(release.notes.endsWith("\n"));
    });
  }

  it("is null when nothing since the last release is releasable", async () => {
    const repo = repository().tag("v0.3.0").commit("chore: a").commit("docs: b").commit("ci: c").push();
    assert.equal(await next(repo, await registry("0.3.0")), null);
  });

  it("resumes a tag when its registry packages exist but its GitHub release is missing", async () => {
    const repo = repository().tag("v0.0.0").commit("feat: add calls").tag("v0.1.0").push();
    const fake = await registry();
    fake.publish("0.1.0");
    const release = await next(repo, fake);
    assert.equal(release?.version, "0.1.0");
    assert.equal(release.resume, true);
    assert.equal(release.sha, repo.head());
    fake.release("0.1.0");
    assert.equal(await next(repo, fake), null);
  });

  it("is null with nothing since a published tag on HEAD", async () => {
    const repo = repository().commit("feat: a").tag("v0.1.0").push();
    assert.equal(await next(repo, await registry("0.1.0")), null);
  });

  it("computes a version on a feature branch named with --branch", async () => {
    const repo = repository().tag("v0.0.0").push();
    repo.git("checkout", "-q", "-b", "feature-x");
    repo.commit("feat: on the branch").push("feature-x");
    const release = await next(repo, await registry(), "--branch", "feature-x");
    assert.equal(release.version, "0.1.0");
    assert.equal(release.resume, false);
    assert.equal(release.sha, repo.head());
  });

  it("ignores tags that are not plain versions", async () => {
    const repo = repository().tag("v0.0.0").tag("vnext").tag("v0.9.0-rc.1").commit("feat: a").push();
    const release = await next(repo, await registry());
    assert.equal(release.version, "0.1.0");
    assert.equal(release.previous, null);
  });

  it("counts from the highest of two tags on one commit", async () => {
    const repo = repository().commit("feat: a").tag("v0.1.0").tag("v0.1.1").commit("fix: b").push();
    const release = await next(repo, await registry("0.1.0", "0.1.1"));
    assert.equal(release.version, "0.1.2");
    assert.equal(release.previous, "0.1.1");
  });

  it("resumes a tagged release the registries lack, at the tag's commit and with its notes", async () => {
    const repo = repository().tag("v0.0.0").commit("feat: a").push();
    const fake = await registry();
    const first = await next(repo, fake);
    const tagged = repo.head();
    repo.tag(`v${first.version}`, first.notes).commit("feat: b").push();
    assert.deepEqual(await next(repo, fake), {
      version: "0.1.0",
      notes: first.notes,
      prerelease: true,
      resume: true,
      sha: tagged,
      previous: null,
    });
  });

  it("starts the next release once the tagged one is published", async () => {
    const repo = repository().tag("v0.0.0").commit("feat: a").tag("v0.1.0").commit("feat: b").push();
    const release = await next(repo, await registry("0.1.0"));
    assert.equal(release.version, "0.2.0");
    assert.equal(release.resume, false);
    assert.equal(release.previous, "0.1.0");
  });

  it("judges a tagged release by the crates of the tagged commit, not of HEAD", async () => {
    const repo = repository().tag("v0.0.0").commit("feat: a").tag("v0.1.0");
    addCodec(repo).commit("feat: add the codec").push();
    const release = await next(repo, await registry("0.1.0"));
    assert.equal(release.version, "0.2.0");
    assert.equal(release.resume, false);
    assert.equal(release.previous, "0.1.0");
  });

  it("still counts a crate removed after an unpublished tag as missing", async () => {
    const repo = repository().tag("v0.0.0");
    addCodec(repo).commit("feat: add the codec").tag("v0.1.0");
    repo.git("rm", "-q", "-r", "crates/pavia-codec");
    repo.commit("feat: drop the codec").push();
    const release = await next(repo, await registry("0.1.0"));
    assert.equal(release.version, "0.1.0");
    assert.equal(release.resume, true);
  });

  it("gives the next release when the unpublished tag is listed in abandoned.txt", async () => {
    const repo = repository().tag("v0.0.0").commit("feat: a").tag("v0.1.0").commit("feat: b");
    abandon(repo, "0.1.0").commit("chore: abandon 0.1.0").push();
    const release = await next(repo, await registry());
    assert.equal(release.version, "0.2.0");
    assert.equal(release.resume, false);
    assert.equal(release.previous, null);
  });

  for (const [packagesPresent, releasePresent, missing] of [
    [true, false, "GitHub release v0.1.0"],
    [false, true, "pavia-proto, @pavia/client"],
    [false, false, "pavia-proto, @pavia/client, GitHub release v0.1.0"],
  ]) {
    it(`names the missing items and recovery steps when the previous tag lacks ${missing}`, async () => {
      const repo = repository().tag("v0.0.0").commit("feat: a").tag("v0.1.0").commit("feat: b").tag("v0.2.0").push();
      const fake = await registry();
      if (packagesPresent) fake.publish("0.1.0");
      if (releasePresent) fake.release("0.1.0");
      await assert.rejects(next(repo, fake), (error) => {
        assert.ok(error.stderr.includes(`v0.1.0 is missing ${missing}.`), error.stderr);
        assert.equal(error.stderr.includes("gh release create v0.1.0 --verify-tag"), !releasePresent);
        assert.equal(error.stderr.includes("publish the missing packages"), !packagesPresent);
        assert.match(error.stderr, /add 0\.1\.0 to scripts\/release\/abandoned\.txt/);
        return true;
      });
    });
  }

  it("resumes the newest tag when the one before it is abandoned", async () => {
    const repo = repository().tag("v0.0.0").commit("feat: a").tag("v0.1.0").commit("feat: b").tag("v0.2.0");
    abandon(repo, "0.1.0").commit("chore: abandon 0.1.0").push();
    const release = await next(repo, await registry());
    assert.equal(release.version, "0.2.0");
    assert.equal(release.resume, true);
    assert.equal(release.previous, null);
  });

  for (const [name, content, problem] of [
    ["a line that is not a version", "v0.1.0\n", /abandoned\.txt.*line 1/],
    ["a blank line", "0.1.0\n\n", /abandoned\.txt.*line 2/],
    ["a version with metadata", "0.1.0+build\n", /abandoned\.txt.*line 1/],
    ["a version with no tag", "0.7.0\n", /abandoned\.txt.*0\.7\.0.*no tag/],
  ]) {
    it(`fails on ${name} in abandoned.txt`, async () => {
      const repo = repository().tag("v0.0.0");
      repo.write("scripts/release/abandoned.txt", content).commit("feat: a").push();
      await assert.rejects(next(repo, await registry()), (error) => problem.test(error.stderr));
    });
  }

  it("fails when the registry cannot be read", async () => {
    const repo = repository().tag("v0.0.0").commit("feat: a").tag("v0.1.0").push();
    const fake = await registry();
    await assert.rejects(runScript("next.mjs", [], {
      cwd: repo.cwd,
      env: { ...env, PAVIA_CRATES_INDEX: "http://127.0.0.1:9", PAVIA_NPM_REGISTRY: fake.url },
    }));
  });

  it("creates no tag and pushes nothing", async () => {
    const repo = repository().tag("v0.0.0").commit("feat: a").push();
    const before = repo.git("ls-remote", "--tags", repo.origin);
    await next(repo, await registry());
    assert.equal(repo.git("tag", "--list"), "v0.0.0\n");
    assert.equal(repo.git("ls-remote", "--tags", repo.origin), before);
  });

  it("signs every commit and tag the tests make", () => {
    const repo = repository().tag("v0.0.0").commit("feat: a");
    const unsigned = repo
      .git("rev-list", "--all")
      .trim()
      .split("\n")
      .filter((sha) => !repo.git("cat-file", "commit", sha).includes("-----BEGIN SSH SIGNATURE-----"));
    assert.deepEqual(unsigned, []);
    assert.match(repo.git("cat-file", "tag", "v0.0.0"), /-----BEGIN SSH SIGNATURE-----/);
  });
});
