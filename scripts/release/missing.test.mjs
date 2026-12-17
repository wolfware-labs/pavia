import assert from "node:assert/strict";
import { after, before, describe, it } from "node:test";

import {
  RegistryError, NPM_PACKAGE, crateVersionsMissing, foreignOwners, indexPath, missingForTag, npmMissing, parseOwners, readCrateIndex,
} from "./missing.mjs";
import { runScript, sandbox } from "./testing.mjs";

const box = sandbox();
let env;

before(() => {
  ({ env } = box.identity("release"));
});

after(box.cleanup);

const line = (name, vers, yanked = false) => JSON.stringify({ name, vers, yanked, deps: [], cksum: "0" });

function answering(responses) {
  const calls = [];
  const fetch = async (url, options) => {
    calls.push({ url: String(url), options });
    const answer = responses[String(url)];
    if (answer instanceof Error) {
      throw answer;
    }
    return answer ? answer.clone() : new Response("", { status: 404 });
  };
  return { fetch, calls };
}

describe("indexPath", () => {
  it("follows the sparse index layout", () => {
    assert.equal(indexPath("a"), "1/a");
    assert.equal(indexPath("ab"), "2/ab");
    assert.equal(indexPath("abc"), "3/a/abc");
    assert.equal(indexPath("pavia-proto"), "pa/vi/pavia-proto");
    assert.equal(indexPath("Pavia-Proto"), "pa/vi/pavia-proto");
  });
});

describe("readCrateIndex", () => {
  const index = "https://index.example";

  it("lists the crates whose index lacks the version, in order", async () => {
    const { fetch, calls } = answering({
      [`${index}/pa/vi/pavia-proto`]: new Response(
        `${line("pavia-proto", "0.1.0")}\n${line("pavia-proto", "0.2.0")}\n`,
      ),
      [`${index}/pa/vi/pavia-codec`]: new Response(`${line("pavia-codec", "0.2.0")}\n`),
    });
    const names = ["pavia-proto", "pavia-codec", "pavia-server"];
    assert.deepEqual(await readCrateIndex({ names, version: "0.1.0", fetch, index }), {
      missing: ["pavia-codec", "pavia-server"],
      listed: new Set(["pavia-proto", "pavia-codec"]),
    });
    assert.deepEqual(
      calls.map((call) => call.url),
      names.map((name) => `${index}/${indexPath(name)}`),
    );
    for (const call of calls) {
      assert.ok(call.options.signal instanceof AbortSignal);
    }
  });

  for (const [label, vers, yanked, missing] of [
    ["lists a crate with the requested version", "0.1.0", false, []],
    ["counts a yanked version as present", "0.1.0", true, []],
    ["lists a crate with only an older yanked version", "0.0.9", true, ["pavia-proto"]],
  ]) {
    it(label, async () => {
      const { fetch } = answering({
        [`${index}/pa/vi/pavia-proto`]: new Response(`${line("pavia-proto", vers, yanked)}\n`),
      });
      assert.deepEqual(await readCrateIndex({ names: ["pavia-proto"], version: "0.1.0", fetch, index }), {
        missing,
        listed: new Set(["pavia-proto"]),
      });
    });
  }

  it("compares the whole version, not a prefix", async () => {
    const { fetch } = answering({
      [`${index}/pa/vi/pavia-proto`]: new Response(
        `${line("pavia-proto", "0.1.01")}\n${line("pavia-proto", "10.1.0")}\n`,
      ),
    });
    assert.deepEqual(await readCrateIndex({ names: ["pavia-proto"], version: "0.1.0", fetch, index }), {
      missing: ["pavia-proto"],
      listed: new Set(["pavia-proto"]),
    });
  });

  it("reads a line that holds the version as a text, not as the version", async () => {
    const trap = JSON.stringify({
      name: "pavia-proto",
      vers: "0.0.9",
      yanked: false,
      features: { x: ['"vers":"0.1.0"'] },
    });
    const { fetch } = answering({ [`${index}/pa/vi/pavia-proto`]: new Response(`${trap}\n`) });
    assert.deepEqual(await readCrateIndex({ names: ["pavia-proto"], version: "0.1.0", fetch, index }), {
      missing: ["pavia-proto"],
      listed: new Set(["pavia-proto"]),
    });
  });

  it("reports a 404 as missing and leaves the crate out of the listed set", async () => {
    const { fetch } = answering({});
    assert.deepEqual(await readCrateIndex({ names: ["pavia-proto"], version: "0.1.0", fetch, index }), {
      missing: ["pavia-proto"],
      listed: new Set(),
    });
  });

  for (const status of [429, 500, 502, 403]) {
    it(`throws on a ${status}`, async () => {
      const { fetch } = answering({ [`${index}/pa/vi/pavia-proto`]: new Response("", { status }) });
      await assert.rejects(
        readCrateIndex({ names: ["pavia-proto"], version: "0.1.0", fetch, index }),
        new RegExp(String(status)),
      );
    });
  }

  it("throws on a network error, keeping its cause", async () => {
    const cause = new Error("connection reset");
    const { fetch } = answering({ [`${index}/pa/vi/pavia-proto`]: cause });
    await assert.rejects(
      readCrateIndex({ names: ["pavia-proto"], version: "0.1.0", fetch, index }),
      (error) => error.cause === cause,
    );
  });

  it("throws on a line that is not JSON, and on a line with no version", async () => {
    for (const body of ["not json\n", `${JSON.stringify({ name: "pavia-proto" })}\n`]) {
      const { fetch } = answering({ [`${index}/pa/vi/pavia-proto`]: new Response(body) });
      await assert.rejects(readCrateIndex({ names: ["pavia-proto"], version: "0.1.0", fetch, index }));
    }
  });
});

describe("parseOwners", () => {
  it("reads one login per line", () => {
    assert.deepEqual(parseOwners("one\ntwo-2\n"), ["one", "two-2"]);
  });

  for (const text of ["", "\n", "one", "one\n\ntwo\n", "one two\n", "one\t\n", " one\n"]) {
    it(`rejects ${JSON.stringify(text)}`, () => {
      assert.throws(() => parseOwners(text), /owners\.txt/);
    });
  }
});

describe("foreignOwners", () => {
  const api = "https://api.example";
  const expected = ["one", "two"];
  const listed = new Set(["a"]);
  const url = `${api}/crates/a/owners`;
  const owners = (...logins) => Response.json({ users: logins.map((login) => ({ login })) });

  it("allows expected owners and a missing crate, spacing the API reads", async () => {
    const { fetch, calls } = answering({ [url]: owners("one", "two") });
    const gaps = [];
    const sleep = (ms) => gaps.push([calls.length, ms]);
    assert.deepEqual(await foreignOwners({ names: ["a", "b/c"], api, fetch, expected, listed, sleep }), []);
    assert.deepEqual(calls.map((call) => call.url), [url, `${api}/crates/b%2Fc/owners`]);
    assert.deepEqual(gaps, [[1, 1_000]]);
    for (const { options } of calls) {
      assert.deepEqual(options.headers, { "user-agent": "release-publisher/1.0" });
      assert.equal(options.redirect, "error");
      assert.ok(options.signal instanceof AbortSignal);
    }
  });

  it("rejects missing owners for a listed crate", async () => {
    const { fetch } = answering({});
    await assert.rejects(foreignOwners({ names: ["a"], api, fetch, expected, listed }),
      (error) => error instanceof RegistryError && error.message === "the owners of a are missing though the registry lists it");
  });

  it("allows missing owners for a crate absent from the index", async () => {
    const { fetch } = answering({});
    assert.deepEqual(await foreignOwners({ names: ["a"], api, fetch, expected, listed: new Set() }), []);
  });

  it("requires the set of listed crates before reading owners", async () => {
    const { fetch, calls } = answering({});
    await assert.rejects(foreignOwners({ names: ["a"], api, fetch, expected }), TypeError);
    for (const invalid of [null, false, ["a"], new Map()]) {
      await assert.rejects(foreignOwners({ names: ["a"], api, fetch, expected, listed: invalid }), TypeError);
    }
    assert.deepEqual(calls, []);
  });

  it("reports every unexpected login even when an expected owner is present", async () => {
    const { fetch } = answering({
      [url]: owners("other"),
      [`${api}/crates/b/owners`]: owners("one", "third", "fourth"),
    });
    const names = ["a", "b"];
    assert.deepEqual(await foreignOwners({ names, api, fetch, expected, listed: new Set(names), sleep: () => {} }), [
      { name: "a", logins: ["other"] },
      { name: "b", logins: ["third", "fourth"] },
    ]);
  });

  for (const status of [403, 429, 500]) {
    it(`refuses HTTP ${status}`, async () => {
      const { fetch } = answering({ [url]: new Response("", { status }) });
      await assert.rejects(foreignOwners({ names: ["a"], api, fetch, expected, listed }), RegistryError);
    });
  }

  it("refuses a network error", async () => {
    const cause = new Error("connection reset");
    const { fetch } = answering({ [url]: cause });
    await assert.rejects(foreignOwners({ names: ["a"], api, fetch, expected, listed }),
      (error) => error instanceof RegistryError && error.cause === cause);
  });

  it("keeps the network error when the response body is interrupted", async () => {
    const cause = new Error("connection closed");
    const { fetch } = answering({ [url]: new Response(new ReadableStream({
      start(controller) { controller.error(cause); },
    })) });
    await assert.rejects(foreignOwners({ names: ["a"], api, fetch, expected, listed }),
      (error) => error instanceof RegistryError && error.cause === cause);
  });

  for (const body of ["bad json", "null", "{}", '{"users":{}}', '{"users":[]}', '{"users":[null]}', '{"users":[{}]}']) {
    it(`refuses an invalid response: ${body}`, async () => {
      const { fetch } = answering({ [url]: new Response(body) });
      await assert.rejects(foreignOwners({ names: ["a"], api, fetch, expected, listed }), RegistryError);
    });
  }
});

describe("crateVersionsMissing", () => {
  const api = "https://api.example";
  const version = "0.1.0";
  const url = `${api}/crates/a/${version}`;

  it("keeps the crates.io request interval private", async () => {
    assert.equal("CRATES_READ_INTERVAL_MS" in await import("./missing.mjs"), false);
  });

  it("uses one deadline for the read budget and the gaps between requests", async (t) => {
    const signal = new AbortController().signal;
    const timeout = t.mock.method(AbortSignal, "timeout", () => signal);
    const reads = [];
    const gaps = [];
    await crateVersionsMissing({
      names: ["a", "b", "c"], version, api, timeoutMs: 50,
      fetch: (_, options) => { reads.push(options.signal); return new Response(null, { status: 404 }); },
      sleep: (ms, _, options) => gaps.push([ms, options.signal]),
    });
    assert.deepEqual(timeout.mock.calls.map((call) => call.arguments), [[2_050]]);
    assert.equal(reads.length, 3);
    for (const received of reads) assert.equal(received, signal);
    assert.deepEqual(gaps.map(([ms]) => ms), [1_000, 1_000]);
    for (const [, received] of gaps) assert.equal(received, signal);
  });

  for (const status of [200, 404, 500]) {
    it(`refuses redirects and handles API status ${status}`, async () => {
      const { fetch, calls } = answering({ [url]: new Response("", { status }) });
      const result = crateVersionsMissing({ names: ["a"], version, api, fetch });
      if (status === 500) await assert.rejects(result, /answered 500/);
      else assert.deepEqual(await result, status === 404 ? ["a"] : []);
      assert.deepEqual(calls.map((call) => call.url), [url]);
      assert.equal(calls[0].options.redirect, "error");
    });
  }
});

describe("npmMissing", () => {
  const registry = "https://registry.example";
  const url = `${registry}/@pavia%2fclient/0.1.0`;

  it("finds the version while the package document still returns 404", async () => {
    const { fetch, calls } = answering({ [url]: Response.json({ name: NPM_PACKAGE, version: "0.1.0" }) });
    assert.equal(await npmMissing({ version: "0.1.0", fetch, registry }), false);
    assert.deepEqual(calls.map((call) => call.url), [url]);
    assert.ok(calls[0].options.signal instanceof AbortSignal);
    assert.equal(calls[0].options.redirect, "error");
  });

  it("reads a missing version as 404 even when the package exists", async () => {
    const { fetch, calls } = answering({ [`${registry}/@pavia%2fclient`]: Response.json({ versions: {} }) });
    assert.equal(await npmMissing({ version: "0.1.0", fetch, registry }), true);
    assert.deepEqual(calls.map((call) => call.url), [url]);
  });

  for (const status of [429, 500, 401]) {
    it(`throws on a ${status}`, async () => {
      const { fetch } = answering({ [url]: new Response("", { status }) });
      await assert.rejects(npmMissing({ version: "0.1.0", fetch, registry }), new RegExp(String(status)));
    });
  }

  it("throws on a network error", async () => {
    const cause = new Error("reset");
    const { fetch } = answering({ [url]: cause });
    await assert.rejects(npmMissing({ version: "0.1.0", fetch, registry }), (error) => error.cause === cause);
  });
});

describe("missingForTag", () => {
  it("rejects missing owners for a crate listed at the tag", async () => {
    const repo = box.repository(env).tag("v0.1.0");
    const fake = await box.registry({ "/crates/pavia-proto/owners": 404 });
    fake.publish("0.1.0");
    await assert.rejects(
      missingForTag({ cwd: repo.cwd, env: { ...env, ...fake.env }, version: "0.1.0", ref: "v0.1.0" }),
      (error) => error instanceof RegistryError && error.message === "the owners of pavia-proto are missing though the registry lists it",
    );
  });

  it("rejects an unexpected owner even when the tag is fully published", async () => {
    const repo = box.repository(env).tag("v0.1.0");
    const fake = await box.registry({}, ["santoro-mariano", "other"]);
    fake.publish("0.1.0");
    fake.release("0.1.0");
    await assert.rejects(
      missingForTag({ cwd: repo.cwd, env: { ...env, ...fake.env }, version: "0.1.0", ref: "v0.1.0" }),
      (error) => error instanceof RegistryError && /pavia-proto.*other/.test(error.message),
    );
  });

  it("allows a crate absent from the index and reports npm and GitHub release separately", async () => {
    const repo = box.repository(env).tag("v0.1.0");
    const fake = await box.registry();
    const check = () => missingForTag({ cwd: repo.cwd, env: { ...env, ...fake.env }, version: "0.1.0", ref: "v0.1.0" });
    assert.deepEqual(await check(), { crates: ["pavia-proto"], npm: true, githubRelease: true });
    fake.publish("0.1.0");
    assert.deepEqual(await check(), { crates: [], npm: false, githubRelease: true });
    fake.release("0.1.0");
    assert.deepEqual(await check(), { crates: [], npm: false, githubRelease: false });
  });
});

describe("GitHub release lookup", () => {
  const version = "0.1.0";
  const tag = "v0.1.0";
  const github = { GITHUB_API_URL: "https://api.example", GITHUB_REPOSITORY: "example/project", GH_TOKEN: "fixture" };
  const url = `${github.GITHUB_API_URL}/repos/${github.GITHUB_REPOSITORY}/releases/tags/${tag}`;
  let repo;
  before(() => { repo = box.repository(env).tag(tag); });

  function check(fetch, settings = github) {
    return missingForTag({ cwd: repo.cwd, env: { ...env, ...settings }, version, ref: tag, fetch });
  }

  for (const status of [500, 429]) {
    it(`refuses GitHub status ${status}`, async () => {
      const { fetch } = answering({ [url]: new Response("", { status }) });
      await assert.rejects(check(fetch), (error) => error instanceof RegistryError && error.message.includes(status));
    });
  }

  it("refuses a GitHub redirect", async () => {
    const { fetch, calls } = answering({ [url]: new Response(null, { status: 302 }) });
    await assert.rejects(check(fetch), RegistryError);
    assert.equal(calls.find((call) => call.url === url).options.redirect, "error");
  });

  it("refuses a release with a different tag name", async () => {
    const { fetch } = answering({ [url]: Response.json({ tag_name: "v9.0.0" }) });
    await assert.rejects(check(fetch), (error) => error instanceof RegistryError && error.message.includes(tag));
  });

  for (const key of ["GITHUB_REPOSITORY", "GH_TOKEN"]) {
    it(`refuses a lookup without ${key}`, async () => {
      const { fetch, calls } = answering({});
      const settings = { ...github };
      delete settings[key];
      await assert.rejects(check(fetch, settings), (error) => {
        return error instanceof RegistryError && error.message.includes(key);
      });
      assert.equal(calls.some((call) => call.url.startsWith(github.GITHUB_API_URL)), false);
    });
  }
});

describe("missing.mjs", () => {
  async function cli(repo, fake, ...args) {
    const { stdout } = await runScript("missing.mjs", args, { cwd: repo.cwd, env: { ...env, ...fake.env } });
    return stdout;
  }

  it("allows a missing crate before publishing and prints it until listed", async () => {
    const repo = box.repository(env);
    const fake = await box.registry();
    assert.equal(await cli(repo, fake, "crates", "0.1.0"), "pavia-proto\n");
    fake.publish("0.1.0");
    assert.equal(await cli(repo, fake, "crates", "0.1.0"), "");
  });

  for (const [label, published] of [["the requested version", "0.1.0"], ["only an older version", "0.0.9"]]) {
    it(`rejects missing owners when the index lists ${label}`, async () => {
      const repo = box.repository(env);
      const fake = await box.registry({ "/crates/pavia-proto/owners": 404 });
      fake.publish(published);
      await assert.rejects(cli(repo, fake, "crates", "0.1.0"), (error) => {
        assert.equal(error.code, 1);
        assert.equal(error.stdout, "");
        assert.match(error.stderr, /the owners of pavia-proto are missing though the registry lists it/);
        return true;
      });
    });
  }

  it("prints no list for a crate with a foreign owner, even if the version exists", async () => {
    const repo = box.repository(env);
    const fake = await box.registry({}, ["other"]);
    fake.publish("0.1.0");
    repo.write("owners.txt", "other\n");
    await assert.rejects(cli(repo, fake, "crates", "0.1.0"), (error) => {
      assert.equal(error.code, 1);
      assert.equal(error.stdout, "");
      assert.match(error.stderr, /pavia-proto.*other/);
      return true;
    });
  });

  it("prints the npm package when the registry lacks the version", async () => {
    const repo = box.repository(env);
    const fake = await box.registry();
    assert.equal(await cli(repo, fake, "npm", "0.1.0"), "@pavia/client\n");
    fake.publish("0.1.0");
    assert.equal(await cli(repo, fake, "npm", "0.1.0"), "");
  });

  it("refuses a GitHub authorization error when checking the release", async () => {
    const repo = box.repository(env);
    const fake = await box.registry();
    await assert.rejects(
      runScript("missing.mjs", ["github", "0.1.0"], { cwd: repo.cwd, env: { ...env, ...fake.env, GH_TOKEN: "wrong" } }),
      (error) => error.code === 1 && error.stderr.includes("403"),
    );
  });

  it("lists a missing GitHub release and skips one that exists", async () => {
    const repo = box.repository(env);
    const fake = await box.registry();
    assert.equal(await cli(repo, fake, "github", "0.1.0"), "v0.1.0\n");
    fake.release("0.1.0");
    assert.equal(await cli(repo, fake, "github", "0.1.0"), "");
  });

  it("fails when a registry cannot be read", async () => {
    const repo = box.repository(env);
    await assert.rejects(
      runScript("missing.mjs", ["crates", "0.1.0"], {
        cwd: repo.cwd,
        env: { ...env, PAVIA_CRATES_INDEX: "http://127.0.0.1:9" },
      }),
      (error) => error.code === 1 && error.stdout === "",
    );
  });

  it("refuses a command or a version it does not know", async () => {
    const repo = box.repository(env);
    const fake = await box.registry();
    await assert.rejects(cli(repo, fake, "docker", "0.1.0"), (error) => error.code === 2);
    await assert.rejects(cli(repo, fake, "crates", "v0.1.0"), (error) => error.code === 2);
    await assert.rejects(cli(repo, fake, "crates"), (error) => error.code === 2);
  });
});
