import assert from "node:assert/strict";
import { mkdirSync, readFileSync, writeFileSync } from "node:fs";
import { join } from "node:path";
import { after, describe, it } from "node:test";

import { runScript, sandbox } from "./testing.mjs";

import { MAX_WAIT_MS, publishCrates, publishNpm, runPublish } from "./publish.mjs";

const version = "0.1.0";
const tarball = "/tmp/pavia-client.tgz";
const absent = () => new Response(null, { status: 404 });
const present = () => Response.json({ vers: version });
const rateLimit = [
  "error: failed to publish a crate",
  "",
  "Caused by:",
  "  the remote server responded with an error (status 429 Too Many Requests):",
  "  You have published too many new crates in a short period of time.",
  "  Please try again after Mon, 14 Dec 2026 23:34:22 GMT",
].join("\n");
const duplicate = "npm error code E403\nnpm error 403 You cannot publish over the previously published versions: 0.1.0.";

function failure(stderr) {
  return Object.assign(new Error("publish failed"), { status: 1, stderr });
}

describe("runPublish", () => {
  for (const [tool, result, expected] of [
    ["cargo", { signal: "SIGKILL", error: Object.assign(new Error("expired"), { code: "ETIMEDOUT" }) }, /cargo.*timed out.*SIGKILL/],
    ["npm", { signal: "SIGTERM" }, /npm.*SIGTERM/],
    ["cargo", { signal: "SIGKILL", error: Object.assign(new Error("overflow"), { code: "ENOBUFS" }) }, /cargo.*ENOBUFS.*SIGKILL/],
  ]) {
    it(`reports ${result.error?.code ?? result.signal} from ${tool} without resuming the upload`, async () => {
      let reads = 0;
      const fetch = () => { reads++; return reads === 1 ? absent() : present(); };
      const run = (command, args) => runPublish(command, args, (_, __, options) => {
        assert.ok(options.timeout > 60_000);
        assert.ok(options.maxBuffer > 0);
        return { status: null, ...result };
      });
      const attempt = tool === "cargo" ? publishCrates({ names: ["a"], version, run, fetch })
        : publishNpm({ version, tarball, run, fetch });
      await assert.rejects(attempt, expected);
      assert.equal(reads, tool === "cargo" ? 1 : 0);
    });
  }
});

describe("publishCrates", () => {
  it("retries the missing remainder of a partially published cargo batch", async () => {
    const names = ["a", "b", "c"];
    let time = Date.parse("Mon, 14 Dec 2026 23:34:01 GMT");
    const waits = [];
    const calls = [];
    await publishCrates({ names, version, now: () => time, sleep: (ms) => { waits.push(ms); time += ms; },
      fetch: (url) => calls.length && url.endsWith(`/a/${version}`) ? present() : absent(),
      run: (tool, argv) => {
        calls.push([tool, ...argv]);
        if (calls.length === 1) throw failure(rateLimit);
      },
    });
    const command = ["cargo", "publish", "--no-verify", "--locked", "--allow-dirty"];
    assert.deepEqual(waits, [26_000]);
    assert.deepEqual(calls, [[...command, "-p", "a", "-p", "b", "-p", "c"], [...command, "-p", "b", "-p", "c"]]);
  });

  it("accepts a failed cargo upload when the reread lists every requested version", async () => {
    let uploaded = false;
    const rereads = [];
    await publishCrates({ names: ["a", "b"], version,
      fetch: (url, { headers, signal }) => {
        assert.ok(signal instanceof AbortSignal);
        assert.deepEqual(Object.keys(headers), ["user-agent"]);
        if (uploaded) rereads.push({ url, signal });
        return uploaded ? present() : absent();
      },
      run: () => { uploaded = true; throw failure("already exists"); },
    });
    assert.deepEqual(rereads.map(({ url }) => url), ["a", "b"].map((name) =>
      `https://crates.io/api/v1/crates/${name}/${version}`));
    assert.equal(rereads[0].signal, rereads[1].signal);
  });

  it("keeps both the cargo publish error and the registry reread error", async () => {
    let attempted = false;
    const error = failure("cargo upload failed");
    await assert.rejects(publishCrates({ names: ["a"], version,
      fetch: () => attempted ? new Response(null, { status: 500 }) : absent(),
      run: () => { attempted = true; throw error; },
    }), (caught) => caught === error && caught.cause.message.includes("500"));
  });

  it("skips a version that appears during the wait", async () => {
    let visible = false;
    let attempts = 0;
    await publishCrates({ names: ["a"], version, now: () => Date.parse("Mon, 14 Dec 2026 23:34:22 GMT"),
      fetch: () => visible ? present() : absent(), sleep: () => { visible = true; },
      run: () => { attempts++; throw failure(rateLimit); },
    });
    assert.equal(attempts, 1);
  });

  it("bounds the combined wait across crates and names the crate that exhausted it", async () => {
    let time = Date.parse("Mon, 14 Dec 2026 23:30:22 GMT");
    const attempts = [];
    const waits = [];
    await assert.rejects(publishCrates({ names: ["a", "b"], version, fetch: absent, now: () => time,
      sleep: (ms) => { waits.push(ms); time += ms; },
      run: (_, args) => {
        attempts.push(args.slice(4));
        if (attempts.length === 1) throw failure(rateLimit);
        throw failure(rateLimit.replace("23:34:22", "23:40:23"));
      },
    }), (error) => error.message.includes(`b: crates.io retry exceeds the total wait limit of ${MAX_WAIT_MS / 1000}s`));
    assert.deepEqual(attempts, [["-p", "a", "-p", "b"], ["-p", "a", "-p", "b"]]);
    assert.deepEqual(waits, [245_000]);
  });

  for (const message of [rateLimit.replace("429", "403"), rateLimit.replace("status ", ""), rateLimit.replace("Mon, 14 Dec 2026 23:34:22 GMT", "nonsense")]) {
    it(`surfaces ${message} without retrying`, async () => {
      const error = failure(message);
      await assert.rejects(publishCrates({ names: ["a"], version, fetch: absent,
        run: () => { throw error; }, sleep: () => assert.fail("unexpected wait"),
      }), (caught) => caught === error);
    });
  }
});

describe("publishNpm", () => {
  it("preserves provenance, access, tag and lifecycle options", async () => {
    const calls = [];
    await publishNpm({ version, tarball, run: (...args) => calls.push(args), fetch: () => assert.fail() });
    assert.deepEqual(calls, [["npm", ["publish", tarball, "--tag", "latest", "--access", "public", "--provenance", "--ignore-scripts"]]]);
  });

  it("accepts the overwrite E403 after the version document becomes visible", async () => {
    const urls = [];
    await publishNpm({ version, tarball, run: () => { throw failure(duplicate); },
      fetch: (url) => { urls.push(url); return Response.json({ version }); },
    });
    assert.deepEqual(urls, ["https://registry.npmjs.org/@pavia%2fclient/0.1.0"]);
  });

  it("accepts a failed npm authorization when the version is already present", async () => {
    await publishNpm({ version, tarball, run: () => { throw failure("npm error code E401"); },
      fetch: (_, { headers, signal }) => {
        assert.deepEqual(headers, {});
        assert.ok(signal instanceof AbortSignal);
        return present();
      },
    });
  });

  it("keeps the npm publish error when the version reread fails", async () => {
    const error = failure(duplicate);
    await assert.rejects(publishNpm({ version, tarball, run: () => { throw error; },
      fetch: () => new Response(null, { status: 500 }),
    }), (caught) => caught === error && caught.cause.message.includes("500"));
  });

  it("preserves the overwrite error if the version is missing", async () => {
    const error = failure(duplicate);
    await assert.rejects(publishNpm({ version, tarball, run: () => { throw error; }, fetch: absent }),
      (caught) => caught === error);
  });

  for (const message of ["npm error code E403\nnpm error access denied", duplicate.replace("E403", "E401")]) {
    it(`surfaces ${message} when the registry lacks the version`, async () => {
      const error = failure(message);
      await assert.rejects(publishNpm({ version, tarball, run: () => { throw error; }, fetch: absent }),
        (caught) => caught === error);
    });
  }
});

it("runs the registry commands from the reviewed release tools after checking the tag", () => {
  const workflow = readFileSync(new URL("../../.github/workflows/release.yml", import.meta.url), "utf8");
  const release = workflow.slice(workflow.indexOf("\n  release:\n"));
  const recheck = release.indexOf("node scripts/release/recheck.mjs");
  const verify = release.indexOf("node scripts/release/check-tag.mjs");
  const archive = release.indexOf('git archive --format=tar -o "$RUNNER_TEMP/publish-tools.tar" "$PLANNED_HEAD" scripts/release');
  const extract = release.indexOf('tar -xf "$RUNNER_TEMP/publish-tools.tar" -C "$RUNNER_TEMP/publish-tools"');
  const detach = release.indexOf('git switch --detach "$PLANNED_SHA"');
  assert.ok(recheck >= 0 && recheck < verify && verify < archive && archive < extract && extract < detach);
  const scripts = Array.from(release.slice(detach).matchAll(/\bnode\s+"?([^\s"]+)/g), (match) => match[1]);
  assert.ok(scripts.includes("scripts/release/stamp.mjs"));
  assert.ok(scripts.includes("$RUNNER_TEMP/publish-tools/scripts/release/missing.mjs"));
  for (const script of scripts) {
    if (script !== "scripts/release/stamp.mjs") assert.ok(script.startsWith("$RUNNER_TEMP/publish-tools/scripts/release/"), script);
  }
});

describe("publish.mjs", () => {
  const box = sandbox();
  after(box.cleanup);

  async function fixture(tool, body) {
    const fake = await box.registry();
    const dir = join(box.dir, tool + "-" + new URL(fake.url).port);
    mkdirSync(dir);
    writeFileSync(join(dir, tool), "#!/bin/sh\n" + body + "\n", { mode: 0o755 });
    const file = join(dir, "input");
    writeFileSync(file, "beta\nalpha\n");
    const env = { ...process.env, ...fake.env, PAVIA_CRATES_API: fake.url, PATH: dir + ":" + process.env.PATH };
    return { dir, file, options: { cwd: dir, env } };
  }

  it("exits 1 and names the missing crates when the requested wait exceeds the budget", async () => {
    const diagnostic = rateLimit.replace("Mon, 14 Dec 2026 23:34:22 GMT", new Date(Date.now() + 2 * MAX_WAIT_MS).toUTCString());
    const { file, options } = await fixture("cargo", `cat >&2 <<'END'\n${diagnostic}\nEND\nexit 1`);
    await assert.rejects(runScript("publish.mjs", ["crates", version, file], options), (error) =>
      error.code === 1 && /beta, alpha: crates.io retry exceeds/.test(error.stderr));
  });

  it("passes the listed crates to cargo in a single invocation", async () => {
    const { dir, file, options } = await fixture("cargo", 'echo "$*" >> calls');
    await runScript("publish.mjs", ["crates", version, file], options);
    assert.equal(readFileSync(join(dir, "calls"), "utf8"), "publish --no-verify --locked --allow-dirty -p beta -p alpha\n");
  });

  it("publishes the provided tarball with npm provenance", async () => {
    const { dir, file, options } = await fixture("npm", 'echo "$*" >> calls');
    await runScript("publish.mjs", ["npm", version, file], options);
    assert.equal(readFileSync(join(dir, "calls"), "utf8"), `publish ${file} --tag latest --access public --provenance --ignore-scripts\n`);
  });
});
