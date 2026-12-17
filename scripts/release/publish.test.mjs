import assert from "node:assert/strict";
import { EventEmitter } from "node:events";
import { mkdirSync, readFileSync, writeFileSync } from "node:fs";
import { join } from "node:path";
import { PassThrough } from "node:stream";
import { after, describe, it } from "node:test";

import { runScript, sandbox } from "./testing.mjs";

import { RegistryError } from "./missing.mjs";
import { MAX_WAIT_MS, TailBuffer, publishCrates, publishNpm, runPublish } from "./publish.mjs";

const cap = 8 * 1024 * 1024;
const pipeSize = 64 * 1024;
const longStreamSize = 20 * 1024 * 1024;

const version = "0.1.0";
const tarball = "/tmp/pavia-client.tgz";
const absent = () => new Response(null, { status: 404 });
const present = () => Response.json({ vers: version });
const published = (url, login = "santoro-mariano") =>
  url.endsWith("/owners") ? Response.json({ users: [{ login }] }) : present();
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

describe("TailBuffer", () => {
  const maxChunks = cap / 512;

  it("bounds the number of chunks and retained bytes after every one-byte push", () => {
    const tail = new TailBuffer(cap);
    const chunk = Buffer.alloc(1);
    assert.equal(tail.chunkCount, 0);
    let compacted = false;
    for (let i = 0; i < 1_000_000; i++) {
      const previous = tail.chunkCount;
      tail.push(chunk);
      assert.ok(tail.chunkCount <= maxChunks);
      assert.ok(tail.retained <= 2 * cap);
      if (tail.chunkCount < previous) compacted = true;
    }
    assert.equal(tail.retained, 1_000_000);
    assert.equal(tail.truncated, false);
    assert.equal(compacted, true);
  });

  it("compacts only after the chunk limit and keeps the real byte length", () => {
    const tail = new TailBuffer(8, 4);
    for (const letter of "abcd") tail.push(Buffer.from(letter));
    assert.equal(tail.chunkCount, 4);
    tail.push(Buffer.from("e"));
    assert.equal(tail.chunkCount, 1);
    assert.equal(tail.retained, 5);
    assert.equal(tail.toString(), "abcde");
    assert.equal(tail.truncated, false);
  });

  it("bounds retained bytes in the production stderr buffer", () => {
    const tail = TailBuffer.forStderr();
    const chunk = Buffer.alloc(pipeSize);
    for (let total = 0; total <= 16_777_216; total += chunk.length) {
      tail.push(chunk);
      assert.ok(tail.retained <= 16_777_216);
    }
    assert.equal(tail.retained, 8_388_608);
  });

  it("bounds retained bytes after every pipe chunk and compacts to the cap", () => {
    const tail = new TailBuffer(cap, maxChunks);
    const chunk = Buffer.alloc(pipeSize);
    let compacted = false;
    for (let total = 0; total < longStreamSize; total += chunk.length) {
      const previous = tail.retained;
      tail.push(chunk);
      assert.ok(tail.retained <= 2 * cap);
      if (tail.retained < previous) {
        assert.equal(tail.retained, cap);
        compacted = true;
      }
    }
    assert.equal(compacted, true);
  });

  it("retains a tail between half the cap and the cap", () => {
    const tail = new TailBuffer(3, maxChunks);
    tail.push(Buffer.from("ab"));
    assert.equal(tail.toString(), "ab");
    assert.equal(tail.truncated, false);
    assert.equal(tail.retained, 2);
  });

  it("keeps twice the cap and returns the last cap bytes", () => {
    const tail = new TailBuffer(3, maxChunks);
    tail.push(Buffer.from("abc"));
    tail.push(Buffer.from("def"));
    assert.equal(tail.retained, 6);
    assert.equal(tail.truncated, true);
    assert.equal(tail.toString(), "def");
  });

  it("reports the full tail at exactly the cap", () => {
    const tail = new TailBuffer(3, maxChunks);
    tail.push(Buffer.from("abc"));
    assert.equal(tail.retained, 3);
    assert.equal(tail.truncated, false);
    assert.equal(tail.toString(), "abc");
  });

  it("compacts a single oversized chunk to the cap", () => {
    const tail = new TailBuffer(cap, maxChunks);
    tail.push(Buffer.alloc(2 * cap + 37));
    assert.equal(tail.retained, cap);
  });

  for (const [label, chunks] of [["without input", []], ["after an empty chunk", [Buffer.alloc(0)]]]) {
    it(`is empty ${label}`, () => {
      const tail = new TailBuffer(3, maxChunks);
      for (const chunk of chunks) tail.push(chunk);
      assert.equal(tail.toString(), "");
      assert.equal(tail.truncated, false);
      assert.equal(tail.retained, 0);
    });
  }
});

describe("runPublish", () => {
  function fakeChild() {
    return Object.assign(new EventEmitter(), { stderr: new PassThrough() });
  }

  it("compacts the publish child's stderr at the production chunk limit", async (t) => {
    const factory = t.mock.method(TailBuffer, "forStderr");
    const push = t.mock.method(TailBuffer.prototype, "push");
    t.mock.method(process.stderr, "write", () => true);
    const child = fakeChild();
    const done = assert.rejects(runPublish("npm", [], () => child), /npm publish failed/);
    const chunk = Buffer.alloc(1);
    try {
      assert.equal(factory.mock.callCount(), 1);
      const tail = factory.mock.calls[0].result;
      for (let i = 0; i < 16_384; i++) {
        child.stderr.emit("data", chunk);
        assert.ok(tail.retained <= 16_777_216);
      }
      assert.equal(push.mock.calls[0].this, tail);
      assert.equal(tail.chunkCount, 16_384);
      child.stderr.emit("data", chunk);
      assert.equal(tail.chunkCount, 1);
      assert.ok(tail.retained <= 16_777_216);
    } finally {
      child.emit("close", 1, null);
      await done;
    }
  });

  it("sends SIGTERM at the timeout and SIGKILL after the grace", async (t) => {
    t.mock.timers.enable({ apis: ["setTimeout"] });
    const child = fakeChild();
    const signals = [];
    child.kill = (signal) => {
      signals.push(signal);
      if (signal === "SIGKILL") child.emit("close", null, signal);
    };
    const done = assert.rejects(runPublish("cargo", [], () => child), (error) => {
      assert.match(error.message, /cargo.*timed out.*SIGKILL/);
      assert.equal(error.timedOut, true);
      assert.equal(error.signal, "SIGKILL");
      assert.equal(error.status, null);
      return true;
    });
    t.mock.timers.tick(600_000 - 1);
    assert.deepEqual(signals, []);
    t.mock.timers.tick(1);
    assert.deepEqual(signals, ["SIGTERM"]);
    t.mock.timers.tick(5_000 - 1);
    assert.deepEqual(signals, ["SIGTERM"]);
    t.mock.timers.tick(1);
    await done;
    assert.deepEqual(signals, ["SIGTERM", "SIGKILL"]);
  });

  for (const status of [0, 1]) {
    it(`settles exit ${status} when a grandchild holds stderr open`, async (t) => {
      t.mock.timers.enable({ apis: ["setTimeout"] });
      t.mock.method(process.stderr, "write", () => true);
      const child = fakeChild();
      const result = runPublish("cargo", [], () => child);
      child.emit("exit", status, null);
      child.stderr.write("final output");
      t.mock.timers.tick(999);
      assert.equal(child.stderr.destroyed, false);
      t.mock.timers.tick(1);
      assert.equal(child.stderr.destroyed, true);
      if (status === 0) await result;
      else await assert.rejects(result, (error) =>
        error.status === 1 && error.stderr === "final output" && /stderr.*still open/.test(error.message));
    });
  }

  it("cancels the stderr drain timer when close follows exit", async (t) => {
    t.mock.timers.enable({ apis: ["setTimeout"] });
    const child = fakeChild();
    const result = runPublish("cargo", [], () => child);
    child.emit("exit", 1, null);
    child.emit("close", 1, null);
    await assert.rejects(result, (error) => {
      assert.equal(error.status, 1);
      assert.doesNotMatch(error.message, /stderr still open/);
      return true;
    });
    t.mock.timers.tick(1_000);
    assert.equal(child.stderr.destroyed, false);
  });

  for (const [label, sizes] of [
    ["when dropping a partial chunk", [cap / 2 + 37, cap / 2]],
    ["when dropping whole pipe chunks", Array(longStreamSize / pipeSize).fill(pipeSize)],
    ["with small chunks followed by a pipe chunk", [...Array(83_887).fill(100), pipeSize]],
    ["at the cap", Array(cap / pipeSize).fill(pipeSize)],
    ["at twice the cap", Array(2 * cap / pipeSize).fill(pipeSize)],
    ["with one chunk larger than twice the cap", [2 * cap + 37]],
    ["with empty chunks before, between and after data", [0, cap, 0, 37, 0]],
  ]) {
    it(`streams stderr and retains the exact tail ${label}`, async (t) => {
      const child = fakeChild();
      const write = t.mock.method(process.stderr, "write", () => true);
      const result = runPublish("npm", [], () => child);
      const input = Buffer.alloc(sizes.reduce((total, size) => total + size, 0));
      for (let i = 0; i < input.length; i++) {
        const mixed = Math.imul(i ^ (i >>> 16), 0x45d9f3b);
        input[i] = (mixed ^ (mixed >>> 16)) & 0x7f;
      }
      const chunks = [];
      let offset = 0;
      for (const size of sizes) {
        const chunk = input.subarray(offset, offset + size);
        chunks.push(chunk);
        child.stderr.emit("data", chunk);
        offset += size;
      }
      const calls = write.mock.calls;
      assert.equal(calls.length, chunks.length);
      for (const [i, call] of calls.entries()) assert.equal(call.arguments[0], chunks[i]);
      child.emit("close", 1, null);
      await assert.rejects(result, (error) => {
        assert.equal(error.message.includes(`(stderr truncated to the last ${cap} bytes)`), input.length > cap);
        assert.equal(error.status, 1);
        assert.equal(error.timedOut, false);
        assert.equal(Buffer.compare(Buffer.from(error.stderr), input.subarray(-cap)), 0);
        return true;
      });
    });
  }

  it("reports an external signal separately from a timeout", async () => {
    const child = fakeChild();
    const result = runPublish("npm", [], () => child);
    child.emit("close", null, "SIGTERM");
    await assert.rejects(result, (error) => !error.timedOut && error.signal === "SIGTERM" && /npm.*SIGTERM/.test(error.message));
  });
});

for (const [tool, publish] of [
  ["cargo", (options) => publishCrates({ names: ["a"], version, ...options })],
  ["npm", (options) => publishNpm({ version, tarball, ...options })],
]) {
  for (const [kind, fields] of [
    ["timeout", { timedOut: true, signal: "SIGKILL" }],
    ["signal", { signal: "SIGTERM" }],
    ["spawn failure", { cause: new Error("executable missing") }],
  ]) {
    for (const listed of [true, false]) {
      it(`${tool} confirms a ${kind} when the version is ${listed ? "listed" : "missing"}`, async () => {
        const error = Object.assign(new Error(kind), fields, { status: null, stderr: rateLimit });
        const calls = [];
        const attempt = publish({
          run: async () => { calls.push("publish"); throw error; },
          fetch: (url) => { calls.push("read"); return listed ? published(url) : absent(); },
          sleep: (ms) => calls.push(ms),
        });
        if (listed) await attempt;
        else await assert.rejects(attempt, (caught) => caught === error);
        assert.deepEqual(calls, tool === "cargo" && listed
          ? ["publish", "read", 1_000, "read"]
          : ["publish", "read"]);
      });
    }
  }
}

describe("publishCrates", () => {
  it("uploads the file list before a registry can refuse a read", async () => {
    const calls = [];
    await publishCrates({ names: ["b", "a"], version,
      fetch: () => { calls.push("read"); return new Response(null, { status: 403 }); },
      run: (tool, args) => calls.push([tool, ...args.slice(4)]),
    });
    assert.deepEqual(calls, [["cargo", "-p", "b", "-p", "a"]]);
  });

  it("retries the missing remainder of a partially published cargo batch", async () => {
    const names = ["a", "b", "c"];
    let time = Date.parse("Mon, 14 Dec 2026 23:34:01 GMT");
    const waits = [];
    const calls = [];
    await publishCrates({ names, version, now: () => time, sleep: (ms) => { waits.push(ms); time += ms; },
      fetch: (url) => url.includes("/crates/a/") ? published(url) : absent(),
      run: (tool, argv) => {
        calls.push([tool, ...argv]);
        if (calls.length === 1) throw failure(rateLimit);
      },
    });
    const command = ["cargo", "publish", "--no-verify", "--locked", "--allow-dirty"];
    assert.deepEqual(waits, [1_000, 1_000, 1_000, 23_000]);
    assert.deepEqual(calls, [[...command, "-p", "a", "-p", "b", "-p", "c"], [...command, "-p", "b", "-p", "c"]]);
  });

  it("rejects a listed version with an unexpected owner after a failed upload", async () => {
    const error = failure("already exists");
    await assert.rejects(publishCrates({ names: ["pavia-proto"], version,
      fetch: (url) => published(url, "other"),
      sleep: () => {},
      run: async () => { throw error; },
    }), (caught) => caught === error && /pavia-proto.*other/.test(caught.cause?.message));
  });

  it("keeps the publish error when a listed version has missing owners", async () => {
    const error = failure("already exists");
    await assert.rejects(publishCrates({ names: ["pavia-proto"], version,
      fetch: (url) => url.endsWith("/owners") ? absent() : present(),
      sleep: () => {},
      run: async () => { throw error; },
    }), (caught) => {
      assert.equal(caught, error);
      assert.equal(caught.message, "publish failed");
      assert.ok(caught.cause instanceof RegistryError);
      assert.equal(caught.cause.message, "the owners of pavia-proto are missing though its version is listed");
      return true;
    });
  });

  it("accepts a failed cargo upload when every version is listed and its owners are expected", async () => {
    const events = [];
    const rereads = [];
    await publishCrates({ names: ["a", "b"], version,
      fetch: (url, { headers, signal }) => {
        assert.ok(signal instanceof AbortSignal);
        assert.deepEqual(Object.keys(headers), ["user-agent"]);
        events.push("read");
        rereads.push({ url, signal });
        return published(url);
      },
      sleep: (ms) => events.push(ms),
      run: () => { events.push("publish"); throw failure("already exists"); },
    });
    const api = "https://crates.io/api/v1/crates";
    assert.deepEqual(rereads.map(({ url }) => url), [
      `${api}/a/${version}`, `${api}/b/${version}`, `${api}/a/owners`, `${api}/b/owners`,
    ]);
    assert.equal(rereads[0].signal, rereads[1].signal);
    assert.equal(rereads[2].signal, rereads[3].signal);
    assert.deepEqual(events, ["publish", "read", 1_000, "read", 1_000, "read", 1_000, "read"]);
  });

  it("keeps both the cargo publish error and the registry reread error", async () => {
    const original = new Error("executable missing");
    const error = new Error("cargo upload failed", { cause: original });
    await assert.rejects(publishCrates({ names: ["a"], version,
      fetch: () => new Response(null, { status: 500 }),
      run: () => { throw error; },
    }), (caught) => caught === error && caught.cause instanceof AggregateError &&
      caught.cause.errors[0] === original && /500/.test(caught.cause.errors[1].message));
  });

  it("accepts a duplicate when the version appears during the wait", async () => {
    let visible = false;
    let attempts = 0;
    await publishCrates({ names: ["a"], version, now: () => Date.parse("Mon, 14 Dec 2026 23:34:22 GMT"),
      fetch: (url) => visible ? published(url) : absent(), sleep: () => { visible = true; },
      run: () => { attempts++; throw failure(visible ? "already exists" : rateLimit); },
    });
    assert.equal(attempts, 2);
  });

  for (const [label, dates, expected] of [
    ["a full new-name refill", ["23:34:22"], [605_000]],
    ["a delay equal to the remaining budget", ["23:34:22", "23:35:17"], [605_000, 55_000]],
  ]) {
    it(`waits out ${label}`, async () => {
      let time = Date.parse("Mon, 14 Dec 2026 23:24:22 GMT");
      let runs = 0;
      const waits = [];
      await publishCrates({ names: ["a"], version, fetch: absent, now: () => time,
        sleep: (ms) => { waits.push(ms); time += ms; },
        run: () => {
          const date = dates[runs++];
          if (date) throw failure(rateLimit.replace("23:34:22", date));
        },
      });
      assert.deepEqual(waits, expected);
      assert.equal(runs, dates.length + 1);
    });
  }

  for (const [label, appeared, outstanding] of [
    ["names both missing crates", false, "a, b"],
    ["names only the crate still missing after the retry", true, "b"],
  ]) {
    it(`bounds the combined wait and ${label}`, async () => {
      let time = Date.parse("Mon, 14 Dec 2026 23:30:22 GMT");
      const attempts = [];
      const waits = [];
      await assert.rejects(publishCrates({ names: ["a", "b"], version, now: () => time,
        fetch: (url) => appeared && attempts.length === 2 && url.includes("/crates/a/") ? published(url) : absent(),
        sleep: (ms) => { waits.push(ms); time += ms; },
        run: (_, args) => {
          attempts.push(args.slice(4));
          if (attempts.length === 1) throw failure(rateLimit);
          throw failure(rateLimit.replace("23:34:22", "23:41:23"));
        },
      }), (error) => error.message.startsWith(`${outstanding}: crates.io retry exceeds the total wait limit of ${MAX_WAIT_MS / 1000}s`));
      assert.deepEqual(attempts, [["-p", "a", "-p", "b"], ["-p", "a", "-p", "b"]]);
      assert.deepEqual(waits, appeared ? [1_000, 244_000, 1_000, 1_000] : [1_000, 244_000, 1_000]);
    });
  }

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

  async function fixture(tool, body, errors) {
    const fake = await box.registry(errors);
    const dir = join(box.dir, tool + "-" + new URL(fake.url).port);
    mkdirSync(dir);
    writeFileSync(join(dir, tool), "#!/bin/sh\n" + body + "\n", { mode: 0o755 });
    const file = join(dir, "input");
    writeFileSync(file, "beta\nalpha\n");
    const env = { ...process.env, ...fake.env, PATH: dir + ":" + process.env.PATH };
    return { dir, file, options: { cwd: dir, env } };
  }

  for (const spawnFailure of [false, true]) {
    it(`prints the registry error after a cargo ${spawnFailure ? "spawn failure" : "nonzero exit"}`, async () => {
      const path = `/crates/beta/${version}`;
      const { dir, file, options } = await fixture("cargo", "exit 1", { [path]: 500 });
      if (spawnFailure) {
        options.env.PATH = dir;
        writeFileSync(join(dir, "cargo"), "#!/missing-pavia-interpreter\n");
      }
      await assert.rejects(runScript("publish.mjs", ["crates", version, file], options), (error) => {
        assert.equal(error.code, 1);
        assert.match(error.stderr, spawnFailure ? /cargo publish ENOENT/ : /cargo publish failed \(1\)/);
        assert.ok(error.stderr.includes(`${path} answered 500`), error.stderr);
        if (spawnFailure) assert.match(error.stderr, /spawn cargo ENOENT/);
        return true;
      });
    });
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
