import assert from "node:assert/strict";
import { execFileSync } from "node:child_process";
import { mkdirSync, mkdtempSync, readFileSync, readdirSync, rmSync, statSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { after, describe, it } from "node:test";

import { VERSION } from "./cli.mjs";
import { runScript } from "./testing.mjs";

const CARGO = "Cargo.toml";
const PACKAGE = "clients/typescript/packages/client/package.json";
const SESSION = "clients/typescript/packages/client/src/session.ts";

const TREE = {
  [CARGO]: `[workspace]
resolver = "3"
members = ["crates/*"]

[workspace.package]
version = "0.0.0"
edition = "2024"

[workspace.dependencies]
pavia-a = { path = "crates/pavia-a", version = "=0.0.0" }
pavia-b = { path = "crates/pavia-b", version = "=0.0.0" }
pavia-stub = { path = "crates/pavia-stub", version = "=0.0.0" }
serde = "1.0.228"
`,
  "crates/pavia-a/Cargo.toml": `[package]
name = "pavia-a"
version.workspace = true
edition.workspace = true
`,
  "crates/pavia-a/src/lib.rs": "",
  "crates/pavia-b/Cargo.toml": `[package]
name = "pavia-b"
version.workspace = true
edition.workspace = true

[dependencies]
pavia-a.workspace = true
`,
  "crates/pavia-b/src/lib.rs": "",
  "crates/pavia-stub/Cargo.toml": `[package]
name = "pavia-stub"
version.workspace = true
edition.workspace = true
publish = false
`,
  "crates/pavia-stub/src/lib.rs": "",
  [PACKAGE]: `{
  "name": "@pavia/client",
  "version": "0.0.0",
  "type": "module",
  "files": [
    "dist"
  ]
}
`,
  [SESSION]: `export const DEFAULT_HANDSHAKE_TIMEOUT = 10_000;

/** The \`client\` map sent in HELLO when the options set none. */
export const CLIENT_INFO: ClientInfo = { name: "pavia-ts", version: "0.0.0" };
`,
};

const roots = [];
after(() => {
  for (const root of roots) {
    rmSync(root, { recursive: true, force: true });
  }
});

function tree(overrides = {}) {
  const root = mkdtempSync(join(tmpdir(), "pavia-stamp-"));
  roots.push(root);
  for (const [path, text] of Object.entries({ ...TREE, ...overrides })) {
    if (text === null) {
      continue;
    }
    mkdirSync(join(root, path, ".."), { recursive: true });
    writeFileSync(join(root, path), text);
  }
  return root;
}

function snapshot(root, dir = root) {
  const files = {};
  for (const name of readdirSync(dir).sort()) {
    const path = join(dir, name);
    if (statSync(path).isDirectory()) {
      Object.assign(files, snapshot(root, path));
    } else {
      files[path.slice(root.length + 1)] = readFileSync(path, "utf8");
    }
  }
  return files;
}

const stamp = (root, ...args) => runScript("stamp.mjs", args, { cwd: root, env: process.env });

describe("stamp.mjs", () => {
  it("replaces the version in all four targets and nothing else", async () => {
    const root = tree();
    const { stdout } = await stamp(root, "1.2.3");
    const files = snapshot(root);
    assert.match(stdout, /1\.2\.3/);
    assert.equal(
      files[CARGO],
      TREE[CARGO]
        .replace('version = "0.0.0"\nedition', 'version = "1.2.3"\nedition')
        .replaceAll('version = "=0.0.0"', 'version = "=1.2.3"'),
    );
    assert.equal(files[PACKAGE], TREE[PACKAGE].replace('"version": "0.0.0"', '"version": "1.2.3"'));
    assert.equal(files[SESSION], TREE[SESSION].replace('version: "0.0.0"', 'version: "1.2.3"'));
    assert.equal(files["crates/pavia-a/Cargo.toml"], TREE["crates/pavia-a/Cargo.toml"]);
  });

  it("leaves a tree cargo still resolves, with the pins at the new version", async () => {
    const root = tree();
    await stamp(root, "0.1.0-rc.1");
    const metadata = JSON.parse(
      execFileSync("cargo", ["metadata", "--offline", "--format-version", "1"], { cwd: root, encoding: "utf8" }),
    );
    assert.deepEqual(
      metadata.packages.map((p) => [p.name, p.version]).sort(),
      [["pavia-a", "0.1.0-rc.1"], ["pavia-b", "0.1.0-rc.1"], ["pavia-stub", "0.1.0-rc.1"]],
    );
  });

  it("keeps the JSON indent and the final newline, or their absence", async () => {
    const wide = TREE[PACKAGE].replaceAll("  ", "    ");
    for (const text of [wide, wide.trimEnd(), TREE[PACKAGE].trimEnd()]) {
      const root = tree({ [PACKAGE]: text });
      await stamp(root, "2.0.0");
      assert.equal(readFileSync(join(root, PACKAGE), "utf8"), text.replace('"version": "0.0.0"', '"version": "2.0.0"'));
    }
  });

  for (const version of ["1.0", "v1.0.0", "1.0.0+meta", "", "1.0.0\n", "1.0.0 ", "1.0.0-", "1.0.0-a..b", "latest"]) {
    it(`refuses the version ${JSON.stringify(version)} and writes nothing`, async () => {
      const root = tree();
      const before = snapshot(root);
      await assert.rejects(stamp(root, version), (error) => {
        assert.equal(error.code, 2);
        assert.match(error.stderr, /not a version/);
        return true;
      });
      assert.deepEqual(snapshot(root), before);
    });
  }

  it("refuses without exactly one version argument", async () => {
    const root = tree();
    await assert.rejects(stamp(root), (error) => error.code === 2);
    await assert.rejects(stamp(root, "1.0.0", "2.0.0"), (error) => error.code === 2);
  });

  const cargo = (edit) => ({ [CARGO]: edit(TREE[CARGO]) });
  const refusals = [
    [
      "no workspace version",
      cargo((t) => t.replace('version = "0.0.0"\nedition', "edition")),
      /Cargo\.toml.*\[workspace\.package\] version/,
    ],
    [
      "two workspace versions",
      cargo((t) => t.replace('version = "0.0.0"\nedition', 'version = "0.0.0"\nversion = "0.0.0"\nedition')),
      /Cargo\.toml.*\[workspace\.package\] version/,
    ],
    [
      "a workspace version that is not 0.0.0",
      cargo((t) => t.replace('version = "0.0.0"\nedition', 'version = "0.1.0"\nedition')),
      /Cargo\.toml.*0\.1\.0/,
    ],
    ["no pin for a publishable crate", cargo((t) => t.replace(/^pavia-b = .*\n/m, "")), /Cargo\.toml.*pavia-b/],
    [
      "a pin that is not =0.0.0",
      cargo((t) => t.replace(/^(pavia-b = .*)=0\.0\.0/m, "$1=0.3.0")),
      /Cargo\.toml.*pavia-b.*=0\.3\.0/,
    ],
    [
      "a pin of an unpublished member that is not =0.0.0",
      cargo((t) => t.replace(/^(pavia-stub = .*)=0\.0\.0/m, "$1=0.3.0")),
      /Cargo\.toml.*pavia-stub/,
    ],
    ["no Cargo.toml", { [CARGO]: null }, /Cargo\.toml/],
    ["no package.json", { [PACKAGE]: null }, /package\.json/],
    [
      "no version in package.json",
      { [PACKAGE]: TREE[PACKAGE].replace('  "version": "0.0.0",\n', "") },
      /package\.json.*"version"/,
    ],
    [
      "a package.json version that is not 0.0.0",
      { [PACKAGE]: TREE[PACKAGE].replace("0.0.0", "0.4.0") },
      /package\.json.*0\.4\.0/,
    ],
    [
      "a second version field with the same value in package.json",
      { [PACKAGE]: TREE[PACKAGE].replace('"files"', '"nested": { "version": "0.0.0" },\n  "files"') },
      /package\.json.*"version"/,
    ],
    ["no CLIENT_INFO", { [SESSION]: "export const OTHER = 1;\n" }, /session\.ts.*CLIENT_INFO/],
    ["two CLIENT_INFO lines", { [SESSION]: TREE[SESSION] + TREE[SESSION] }, /session\.ts.*CLIENT_INFO/],
    [
      "a CLIENT_INFO version that is not 0.0.0",
      { [SESSION]: TREE[SESSION].replace("0.0.0", "0.5.0") },
      /session\.ts.*0\.5\.0/,
    ],
  ];
  for (const [name, overrides, message] of refusals) {
    it(`refuses ${name} and writes nothing`, async () => {
      const root = tree(overrides);
      const before = snapshot(root);
      await assert.rejects(stamp(root, "1.2.3"), (error) => {
        assert.equal(error.code, 1);
        assert.match(error.stderr, message);
        return true;
      });
      assert.deepEqual(snapshot(root), before);
    });
  }

  it("refuses a second stamp on a stamped tree", async () => {
    const root = tree();
    await stamp(root, "1.2.3");
    const before = snapshot(root);
    await assert.rejects(stamp(root, "1.2.4"), (error) => error.code === 1 && /1\.2\.3/.test(error.stderr));
    assert.deepEqual(snapshot(root), before);
  });
});

describe("VERSION", () => {
  it("accepts plain and pre-release versions only", () => {
    for (const ok of ["0.0.0", "1.2.3", "0.1.0-rc.1", "10.20.30-a-b.c.0"]) {
      assert.ok(VERSION.test(ok), ok);
    }
    for (const bad of ["1.0", "v1.0.0", "1.0.0+meta", "", "1.0.0\n", "1.0.0-"]) {
      assert.ok(!VERSION.test(bad), JSON.stringify(bad));
    }
  });
});
