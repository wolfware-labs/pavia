import assert from "node:assert/strict";
import { execFileSync, spawnSync } from "node:child_process";
import {
  copyFileSync, existsSync, mkdirSync, mkdtempSync, readFileSync, renameSync, rmSync, symlinkSync, writeFileSync,
} from "node:fs";
import { join, resolve } from "node:path";
import { test } from "node:test";

const index = "| [pavia-contract](../public-api/pavia-contract.txt) | Types |\n";
const manifest = '[workspace]\n[package]\nname = "pavia-contract"\nversion = "0.0.0"\nedition = "2024"\n';
const source = `
mod sealed { pub trait Sealed {} }
mod inner {
    pub struct Token;
    #[derive(Clone, Copy, PartialEq, Eq)]
    pub struct Export;
    pub struct Internal;
    const _: Internal = Internal;
}
pub use inner::Export as Visible;
pub trait OptionField: sealed::Sealed {}
mod tables {
    use crate::sealed;
    #[doc(hidden)]
    pub trait FieldTable: sealed::Sealed {}
    #[doc(hidden)]
    pub trait VariantTable: sealed::Sealed {}
}
pub trait MapKey: sealed::Sealed {
    #[doc(hidden)]
    fn bind(&self, token: inner::Token);
}
#[doc(hidden)]
pub mod __private {
    pub use crate::inner::Token;
    pub use crate::tables::{FieldTable, VariantTable};
}
pub fn generic<T: Clone>(_: T) {}
`;

const fixture = "crates/pavia-macros/tests/fixture";

function workspace(t, { peer = false, expansion = true, server = false } = {}) {
  const pkg = server ? "pavia-server" : "pavia-contract";
  mkdirSync("target", { recursive: true });
  const cwd = mkdtempSync(resolve("target/public-api-"));
  t.after(() => rmSync(cwd, { recursive: true, force: true }));
  const write = (path, text) => writeFileSync(join(cwd, path), text);
  const env = { ...process.env };
  delete env.CARGO_TARGET_DIR;
  env.RUSTFLAGS = "-D warnings";
  delete env.CI;
  delete env.GITHUB_ACTIONS;
  delete env.PAVIA_UPDATE_PUBLIC_API;
  execFileSync("git", ["init", "-q"], { cwd });
  for (const dir of ["scripts", "src", "examples", "tests", "docs/design", "docs/public-api"]) {
    mkdirSync(join(cwd, dir), { recursive: true });
  }
  for (const file of ["check-public-api.sh", "publishable.jq", "public-api.mjs"]) {
    copyFileSync(join("scripts", file), join(cwd, "scripts", file));
  }
  const check = join(cwd, "scripts/check-public-api.sh");
  write(".gitignore", "target/\n");
  const members = [];
  let page = index.replaceAll("pavia-contract", pkg);
  if (expansion) {
    members.push(fixture);
    mkdirSync(join(cwd, fixture + "/src"), { recursive: true });
    write(fixture + "/Cargo.toml", [
      '[package]', 'name = "fixture"', 'version = "0.0.0"', 'edition = "2024"', 'publish = false',
      '[dependencies]', `renamed = { package = "${pkg}", path = "../../../.." }`,
      peer ? 'peer = { path = "../../../../peer" }' : "",
    ].join("\n"));
    write(fixture + "/src/lib.rs", 'include!("../expanded.in");');
    write(fixture + "/expanded.in", "pub fn expanded() {}");
  }
  if (peer) {
    members.push("peer");
    mkdirSync(join(cwd, "peer/src"), { recursive: true });
    mkdirSync(join(cwd, "peer/tests"), { recursive: true });
    write("peer/Cargo.toml", [
      '[package]', 'name = "peer"', 'version = "0.0.0"', 'edition = "2024"',
      '[dependencies]', 'renamed = { package = "pavia-contract", path = ".." }',
    ].join("\n"));
    write("peer/src/lib.rs", "pub struct Peer;");
    page += "| [peer](../public-api/peer.txt) | Peer |\n";
  }
  const root = manifest.replace("pavia-contract", pkg)
    .replace("[workspace]", "[workspace]\nmembers = " + JSON.stringify(members));
  write("Cargo.toml", root);
  write("docs/design/public-api.md", page);
  write("src/lib.rs", server ? serverSource : source);
  write("tests/raw.rs", server ? "" : "use pavia_contract::__private::Token;");
  if (!server) write("tests/tables.rs", "use pavia_contract::__private::{FieldTable, VariantTable};");
  execFileSync("cargo", ["generate-lockfile", "--offline"], { cwd, env });
  const run = (overrides = {}, dir = ".", args = []) => {
    const options = { cwd: join(cwd, dir), env: { ...env, ...overrides }, encoding: "utf8" };
    const result = spawnSync("bash", [check, ...args], options);
    assert.ifError(result.error);
    return { code: result.status, output: result.stdout + result.stderr };
  };
  const refuse = (pattern, overrides) => {
    const result = run(overrides);
    assert.notEqual(result.code, 0, result.output);
    assert.match(result.output, pattern);
  };
  const pass = (overrides) => {
    const result = run(overrides);
    assert.equal(result.code, 0, result.output);
  };
  return { cwd, write, run, refuse, pass, root, listing: join(cwd, "docs/public-api", pkg + ".txt") };
}

const update = { PAVIA_UPDATE_PUBLIC_API: "1" };

function rejectPass(cwd, args, reason) {
  const result = spawnSync(process.execPath, ["scripts/public-api.mjs", ...args], { cwd, encoding: "utf8" });
  assert.ifError(result.error);
  assert.equal(result.status, 1, result.stdout + result.stderr);
  assert.match(result.stderr, reason);
}

test("rejects an unknown pass", (t) => {
  const { cwd, write } = workspace(t);
  write("crates.json", "[]");
  rejectPass(cwd, ["bogus", cwd], /^unknown public API pass bogus$/m);
});

for (const [problem, version, name, reason] of [
  ["rustdoc format", 60, "example", /^unexpected rustdoc format for example$/m],
  ["rustdoc root", 61, "other", /^unexpected rustdoc root for example$/m],
]) {
  test("rejects the wrong " + problem, (t) => {
    const { cwd, write } = workspace(t);
    write("crates.json", JSON.stringify([{ package: "example", name: "example", host: true }]));
    mkdirSync(join(cwd, "doc"));
    write("doc/example.json", JSON.stringify({ format_version: version, root: 0, index: { 0: { name } } }));
    rejectPass(cwd, ["public", cwd, "target", cwd], reason);
  });
}

test("check runs from a workspace subfolder", (t) => {
  const { pass, run } = workspace(t);
  pass(update);
  const result = run({}, "src");
  assert.equal(result.code, 0, result.output);
});

test("check honors the Cargo target directory", (t) => {
  const { cwd, pass } = workspace(t);
  const target = mkdtempSync(resolve("target/alternate-"));
  t.after(() => rmSync(target, { recursive: true, force: true }));
  pass({ ...update, CARGO_TARGET_DIR: target });
  assert.ok(existsSync(join(target, "x86_64-unknown-linux-gnu/doc/pavia_contract.json")));
  assert.ok(!existsSync(join(cwd, "target")));
});

test("check reports every stale listing", (t) => {
  const { write, pass, run } = workspace(t, { peer: true });
  pass(update);
  for (const name of ["pavia-contract", "peer"]) write("docs/public-api/" + name + ".txt", "stale\n");
  const result = run();
  assert.equal(result.code, 1, result.output);
  assert.match(result.output, /--- docs\/public-api\/pavia-contract\.txt/);
  assert.match(result.output, /--- docs\/public-api\/peer\.txt/);
});

test("check prints usage with -h", (t) => {
  const { run } = workspace(t);
  const result = run({}, ".", ["-h"]);
  assert.equal(result.code, 0, result.output);
  assert.match(result.output, /usage: scripts\/check-public-api\.sh/);
});

test("explicit rlib targets also need a listing", (t) => {
  const { write, refuse, pass, root } = workspace(t);
  write("Cargo.toml", root + '[lib]\ncrate-type = ["rlib"]\n');
  refuse(/check-public-api: missing or empty public API listing docs\/public-api\/pavia-contract\.txt/);
  pass(update);
  pass();
});

test("every library must have an index entry", (t) => {
  const { write, refuse } = workspace(t);
  write("docs/design/public-api.md", "");
  refuse(/missing index entry for pavia-contract/, update);
});

test("binary-only packages must appear in the index without a library listing", (t) => {
  const { cwd, write, refuse, pass } = workspace(t);
  mkdirSync(join(cwd, "tool"));
  write("Cargo.toml", manifest.replace("[workspace]", '[workspace]\nmembers = ["tool", "' + fixture + '"]'));
  write("tool/Cargo.toml", [
    "[package]", 'name = "tool"', 'version = "0.0.0"', 'edition = "2024"', "[[bin]]", 'name = "tool"', 'path = "tool.rs"',
  ].join("\n"));
  write("tool/tool.rs", "fn main() {}");
  execFileSync("cargo", ["generate-lockfile", "--offline"], { cwd });
  refuse(/missing index entry for tool/, update);
  write("docs/design/public-api.md", index + "| tool | Binary only |\n");
  pass(update);
  pass();
});

test("documentation examples cannot use the hidden module", (t) => {
  const { write, refuse } = workspace(t);
  write("docs/guide.md", "```rust\nuse pavia_contract::__private::Token;\n```\n");
  refuse(/docs\/guide\.md: forbidden __private in documentation/, update);
});

test("local updates refuse redirected listings", (t) => {
  const { cwd, refuse } = workspace(t);
  const dir = join(cwd, "docs/public-api");
  renameSync(dir, dir + "-other");
  symlinkSync("public-api-other", dir);
  refuse(/check-public-api: unexpected link to docs\/public-api/, update);
});

const bothExports = source.replace("pub use crate::inner::Token;", "pub use crate::inner::{Token, Internal};");
const bothUses = "use pavia_contract::__private::{Token, Internal};";
const pathSource = bothExports.replace("token: inner::Token", "token: inner::Internal");

test("a hidden type with another public path can appear in a signature", (t) => {
  const { write, pass } = workspace(t);
  write("tests/raw.rs", bothUses);
  write("src/lib.rs", pathSource + "pub use inner::Token; pub fn take(_: inner::Token) {}");
  pass(update);
  pass();
});

const hiddenTrait = source.replace("pub struct Token;", "pub struct Token; pub trait Hidden {}")
  .replace("pub use crate::inner::Token;", "pub use crate::inner::{Token, Hidden};");

for (const [position, declaration] of [
  ["generic bound", "pub fn bounded<T: inner::Hidden>(_: T) {}"],
  ["where clause", "pub fn bounded<T>(_: T) where T: inner::Hidden {}"],
  ["trait object", "pub fn dynamic(_: &dyn inner::Hidden) {}"],
  ["opaque return", "impl inner::Hidden for () {} pub fn opaque() -> impl inner::Hidden {}"],
  ["supertrait", "pub trait Open: inner::Hidden {}"],
  ["trait impl", "pub struct Public; impl inner::Hidden for Public {}"],
]) {
  test("rejects a hub-only trait: " + position, (t) => {
    const { write, refuse } = workspace(t);
    write("src/lib.rs", hiddenTrait + declaration);
    write("tests/raw.rs", "use pavia_contract::__private::{Token, Hidden};");
    refuse(/pavia-contract: public \w+ needs pavia_contract::inner::Hidden, which has no public path/, update);
  });
}

test("the public path check reads the id beside each rustdoc path", async (t) => {
  for (const [name, type] of [
    ["take", "inner::Token"],
    ["nested", "Option<Vec<inner::Token>>"],
    ["boxed", "Box<dyn AsRef<inner::Token>>"],
  ]) {
    await t.test(name, (t) => {
      const { cwd, write, refuse, pass } = workspace(t);
      write("tests/raw.rs", bothUses);
      const code = pathSource + `pub fn ${name}(_: ${type}) {}`;
      write("src/lib.rs", code);
      refuse(new RegExp(`pavia-contract: public ${name} needs pavia_contract::inner::Token, which has no public path`), update);
      if (name === "take") {
        const file = join(cwd, "target/x86_64-unknown-linux-gnu/doc/pavia_contract.json");
        const doc = JSON.parse(readFileSync(file, "utf8"));
        assert.equal(doc.format_version, 61);
        const local = (name) => Object.values(doc.index).find((item) => item.crate_id === 0 && item.name === name);
        const path = local("take").inner.function.sig.inputs[0][1].resolved_path;
        assert.equal(typeof path.path, "string");
        assert.equal(path.id, local("Token").id);
      }
      write("src/lib.rs", code + " pub use inner::Token;");
      pass(update);
    });
  }
});

for (const [problem, change, reason] of [
  ["a visible hub", source.replace("#[doc(hidden)]\npub mod", "pub mod"),
    /pavia-contract: __private must be a hidden module/],
  ["a glob hub export", source.replace("pub use crate::inner::Token;", "pub use crate::inner::*;"),
    /pavia-contract: __private requires named re-exports/],
  ["a hidden item", source + "\n#[doc(hidden)] pub fn invisible() {}", /pavia-contract: forbidden hidden item invisible/],
  ["a hidden Eq lookalike", source + "\n#[doc(hidden)] pub fn assert_fields_are_eq() {}",
    /pavia-contract: forbidden hidden item assert_fields_are_eq/],
  ["a hidden body", source.replace("Token);", "Token) { let _ = token; }"), /pavia-contract: forbidden hidden item bind/],
  ["a hidden primitive", source.replace("token: inner::Token", "token: u8"), /pavia-contract: forbidden hidden item bind/],
  ["missing seal", source.replace("trait MapKey: sealed::Sealed", "trait MapKey"),
    /pavia-contract: expected sealed trait MapKey/],
  ["public seal", source.replace("mod sealed", "pub mod sealed"), /pavia-contract: expected sealed trait MapKey/],
  ["aliased seal", source + "pub use sealed::Sealed as Marker;", /pavia-contract: expected sealed trait MapKey/],
  ["receiver alone", source.replace(", token: inner::Token", ""), /pavia-contract: forbidden hidden item bind/],
  ["hidden type in public API", source + "pub fn take(_: crate::__private::Token) {}",
    /src\/lib.rs: forbidden direct __private use/],
  ["adapter type outside adapter", source + "pub mod axum { pub struct Router; }", /pavia-contract: axum in public API:/],
  ["production import", source + "use crate::__private::Token;", /src\/lib\.rs: forbidden direct __private use/],
]) {
  test("rejects " + problem, (t) => {
    const { write, refuse } = workspace(t);
    write("src/lib.rs", change);
    refuse(reason, update);
  });
}

test("accepts the hidden hub tables", (t) => {
  const { pass } = workspace(t);
  pass(update);
  pass();
});

for (const name of ["FieldTable", "VariantTable"]) {
  test("requires the sealed hub table " + name, (t) => {
    const { write, refuse } = workspace(t);
    const reason = "pavia-contract: expected sealed trait " + name;
    write("src/lib.rs", source + "pub use tables::" + name + ";");
    refuse(new RegExp(reason + " only in __private"), update);
    write("src/lib.rs", source.replace("trait " + name + ": sealed::Sealed", "trait " + name));
    refuse(new RegExp(reason + "$", "m"), update);
  });
}

test("keeps hub tables on public types out of the listing", (t) => {
  const { write, pass, listing } = workspace(t);
  write("src/lib.rs", source + "pub struct Row; impl sealed::Sealed for Row {} impl tables::FieldTable for Row {}");
  pass(update);
  pass();
  const api = readFileSync(listing, "utf8");
  assert.match(api, /pub struct pavia_contract::Row/);
  assert.doesNotMatch(api, /FieldTable|VariantTable/);
});

test("expansion skips a test-only member", (t) => {
  const { cwd, write, pass, root } = workspace(t);
  const tests = "crates/pavia-macros/tests/test-only";
  mkdirSync(join(cwd, tests));
  write("Cargo.toml", root.replace(JSON.stringify([fixture]), JSON.stringify([fixture, tests])));
  write(tests + "/Cargo.toml", [
    '[package]', 'name = "test-only"', 'version = "0.0.0"', 'edition = "2024"', 'publish = false',
    '[[test]]', 'name = "lookup"', 'path = "lookup.rs"',
  ].join("\n"));
  write(tests + "/lookup.rs", "#[test] fn lookup() {}");
  execFileSync("cargo", ["generate-lockfile", "--offline"], { cwd });
  pass(update);
});

test("rejects a production reference to a function value", (t) => {
  const { write, refuse } = workspace(t);
  const api = source.replace("pub struct Internal;", "pub struct Internal; pub fn register_typed() {}")
    .replace("pub use crate::inner::Token;", "pub use crate::inner::{Token, register_typed};");
  write("tests/raw.rs", "use pavia_contract::__private::{Token, register_typed};");
  write("src/lib.rs", api + "fn value() { let _ = crate::__private::register_typed; }");
  refuse(/src\/lib.rs: forbidden direct __private use/, update);
});

test("rejects a qualified hidden type in production", (t) => {
  const { write, refuse } = workspace(t);
  write("src/lib.rs", source + "impl inner::Token { fn new() {} } fn invoke() { crate::__private::Token::new(); }");
  refuse(/src\/lib.rs: forbidden direct __private use/, update);
});

test("rejects another crate's hub in a test", (t) => {
  const { write, refuse } = workspace(t, { peer: true });
  write("peer/tests/raw.rs", "use renamed::__private::Token;");
  refuse(/peer\/tests\/raw.rs: peer cannot use pavia-contract's __private/, update);
});

test("rejects an owner behind a nested path", (t) => {
  const { write, refuse } = workspace(t);
  write("tests/raw.rs", "use nested::pavia_contract::__private::Token;");
  refuse(/tests\/raw.rs: qualify the __private module/, update);
});

function codecFixture(t, {
  file = "src/lib.rs",
  version = "=0.0.0",
  peer = false,
  dependency = 'pavia-contract = { path = "..", version = "' + version + '" }',
  devDependency,
  useLine = "use pavia_contract::__private::Token; const _: Token = Token;",
} = {}) {
  const result = workspace(t, { peer });
  const { cwd, root, write } = result;
  const members = peer ? [fixture, "peer"] : [fixture];
  write("Cargo.toml", root.replace(JSON.stringify(members), JSON.stringify([...members, "codec"])));
  const page = "docs/design/public-api.md";
  write(page, readFileSync(join(cwd, page), "utf8") + "| [pavia-codec](../public-api/pavia-codec.txt) | Codec |\n");
  for (const dir of ["src", "tests", "benches", "fuzz"]) mkdirSync(join(cwd, "codec", dir), { recursive: true });
  write("codec/Cargo.toml", [
    '[package]', 'name = "pavia-codec"', 'version = "0.0.0"', 'edition = "2024"', '[dependencies]',
    dependency,
    peer ? 'peer = { path = "../peer", version = "=0.0.0" }' : "",
    ...(devDependency ? ["[dev-dependencies]", devDependency] : []),
  ].join("\n"));
  write("codec/src/lib.rs", "pub struct Codec;");
  if (peer) {
    write("peer/src/lib.rs", "mod inner { pub struct Other; }\n" +
      "#[doc(hidden)]\npub mod __private { pub use crate::inner::Other; }");
    write("codec/" + file, "use peer::__private::Other; const _: Other = Other;");
  } else {
    write("tests/raw.rs", "");
    write("codec/" + file, useLine);
  }
  execFileSync("cargo", ["generate-lockfile", "--offline"], { cwd });
  return result;
}

test("accepts a lockstep sibling's use of the contract hub", (t) => {
  codecFixture(t).pass(update);
});

test("accepts a lockstep integration test", (t) => {
  codecFixture(t, { file: "tests/use.rs" }).pass(update);
});

test("accepts a lockstep sibling with a renamed exact dependency", (t) => {
  codecFixture(t, {
    dependency: 'contract = { package = "pavia-contract", path = "..", version = "=0.0.0" }',
    useLine: "use contract::__private::Token; const _: Token = Token;",
  }).pass(update);
});

function pinError(file) {
  const message = "pavia-codec needs an exact version requirement on pavia-contract to use its __private";
  return new RegExp("^" + RegExp.escape("codec/" + file + ": " + message) + "$", "m");
}

for (const version of ["=0.0", ">=0.0.0", "^0.0.0", "0.0.0"]) {
  test("refuses a lockstep sibling without an exact pin " + version, (t) => {
    const { refuse } = codecFixture(t, { version });
    refuse(pinError("src/lib.rs"), update);
  });
}

test("refuses a lockstep sibling with a path-only dependency", (t) => {
  codecFixture(t, { dependency: 'pavia-contract = { path = ".." }' }).refuse(pinError("src/lib.rs"), update);
});

for (const file of ["src/lib.rs", "tests/use.rs"]) {
  test("refuses a loose lockstep dev dependency beside an exact pin in " + file, (t) => {
    codecFixture(t, {
      file,
      devDependency: 'pavia-contract = { path = "..", version = "=0.0" }',
    }).refuse(pinError(file), update);
  });
}

for (const [file, reason] of [
  ["benches/x.rs", /codec\/benches\/x\.rs: pavia-codec cannot use pavia-contract's __private/],
  ["fuzz/x.rs", /codec\/fuzz\/x\.rs: forbidden direct __private use/],
]) {
  test("refuses a lockstep use outside the codec's library and tests in " + file, (t) => {
    codecFixture(t, { file }).refuse(reason, update);
  });
}

test("refuses a lockstep sibling's use of another hub", (t) => {
  codecFixture(t, { peer: true }).refuse(/codec\/src\/lib\.rs: forbidden direct __private use/, update);
});

test("refuses a lockstep use by a crate the rule does not name", (t) => {
  const { cwd, write, refuse } = workspace(t, { peer: true });
  const path = "peer/Cargo.toml";
  write(path, readFileSync(join(cwd, path), "utf8").replace('path = ".."', 'path = "..", version = "=0.0.0"'));
  write("peer/src/lib.rs", "use renamed::__private::Token; const _: Token = Token;");
  refuse(/peer\/src\/lib\.rs: forbidden direct __private use/, update);
});

function contractFacade(t, dependency, pkg = "pavia-server") {
  const result = workspace(t);
  const { cwd, root, write } = result;
  mkdirSync(join(cwd, "facade/src"), { recursive: true });
  write("Cargo.toml", root.replace(JSON.stringify([fixture]), JSON.stringify([fixture, "facade"])));
  write("facade/Cargo.toml", [
    '[package]', `name = "${pkg}"`, 'version = "0.0.0"', 'edition = "2024"', 'publish = false',
    '[dependencies]', 'pavia-contract = { path = ".." }',
  ].join("\n"));
  write("facade/src/lib.rs", "pub use pavia_contract as contract;");
  write("src/lib.rs", source.replaceAll("Token", "Record"));
  write("tests/raw.rs", "");
  const manifest = fixture + "/Cargo.toml";
  write(manifest, readFileSync(join(cwd, manifest), "utf8") + "\n" + dependency + "\n");
  execFileSync("cargo", ["generate-lockfile", "--offline"], { cwd });
  return result;
}

for (const [name, dependency] of [
  ["pavia_server", 'pavia-server = { path = "../../../../facade" }'],
  ["endpoint", 'endpoint = { package = "pavia-server", path = "../../../../facade" }'],
]) {
  test("charges an expansion through " + name + "::contract to pavia-contract", (t) => {
    const { write, pass } = contractFacade(t, dependency);
    write(fixture + "/expanded.in", `pub use ::${name}::contract::__private::Record;`);
    pass(update);
  });
}

test("rejects a different package renamed to pavia_server", (t) => {
  const { write, refuse } = contractFacade(t,
    'pavia_server = { package = "different", path = "../../../../facade" }', "different");
  write(fixture + "/expanded.in", "pub use ::pavia_server::contract::__private::Record;");
  refuse(/fixture expansion: qualify the __private module/, update);
});

for (const [path, reason] of [
  ["pavia_server::other", /qualify the __private module/],
  ["contract", /unknown or ambiguous __private owner contract/],
  ["nested::pavia_server::contract", /qualify the __private module/],
]) {
  test("rejects a hidden import through " + path, (t) => {
    const { write, refuse } = workspace(t);
    write("tests/raw.rs", `use ${path}::__private::X;`);
    refuse(reason, update);
  });
}

test("charges an expansion to its renamed dependency", (t) => {
  const { write, pass, refuse } = workspace(t);
  write("tests/raw.rs", "");
  write(fixture + "/expanded.in", "pub fn token() -> ::renamed::__private::Token { ::renamed::__private::Token }");
  pass(update);
  write(fixture + "/expanded.in", "pub fn other() {}");
  refuse(/pavia-contract: unused __private export Token/, update);
});

test("checks each hub's exports independently", (t) => {
  const { write, pass, refuse } = workspace(t, { peer: true });
  const hub = "mod inner { pub struct Other; pub struct Internal; const _: Internal = Internal; }\n" +
    "#[doc(hidden)]\npub mod __private {";
  const used = hub + " pub use crate::inner::Other; }";
  write("peer/src/lib.rs", used);
  write("peer/tests/raw.rs", "use peer::__private::Other as Local;");
  pass(update);
  write("peer/src/lib.rs", hub + " pub use crate::inner::{Other, Internal}; }");
  refuse(/peer: unused __private export Internal/, update);
  write("peer/src/lib.rs", used);
  write("src/lib.rs", bothExports);
  refuse(/pavia-contract: unused __private export Internal/, update);
});

test("only an explicit local update can replace the complete API", (t) => {
  const { write, pass, refuse, listing } = workspace(t);
  for (const value of ["", "true", "0", "01"]) {
    refuse(/check-public-api: PAVIA_UPDATE_PUBLIC_API must be 1 or unset/, { PAVIA_UPDATE_PUBLIC_API: value });
  }
  refuse(/check-public-api: CI only compares the public API/, { ...update, CI: "true" });
  refuse(/check-public-api: CI only compares the public API/, { ...update, GITHUB_ACTIONS: "true" });
  refuse(/check-public-api: missing or empty public API listing docs\/public-api\/pavia-contract\.txt/);
  pass(update);
  const expected = readFileSync(listing, "utf8");
  assert.match(expected, /pavia_contract::Visible/);
  assert.doesNotMatch(expected, /__private|::Internal|::bind\b/);
  pass();
  write("src/lib.rs", source + '\n#[doc = "A new API."] pub fn added() {}');
  refuse(/\+pub fn pavia_contract::added/);
  write("src/lib.rs", source.replace("T: Clone", "T: Copy"));
  refuse(/\+pub fn pavia_contract::generic.*Copy/);
  assert.equal(readFileSync(listing, "utf8"), expected);
  write("src/lib.rs", source);
  write("docs/public-api/pavia-contract.txt", "");
  refuse(/check-public-api: missing or empty public API listing docs\/public-api\/pavia-contract\.txt/);
  write("docs/public-api/pavia-contract.txt", "damaged\n");
  refuse(/check-public-api: public API listings differ/);
  pass(update);
  write("docs/public-api/extra.txt", expected);
  refuse(/check-public-api: unexpected public API file docs\/public-api\/extra\.txt/);
});

for (const [problem, path, text, reason] of [
  ["an example", "examples/leak.rs", "type T = pavia_contract::__private::Token;",
    /examples\/leak\.rs: forbidden __private in an example/],
  ["a README", "README.md", "__private", /README\.md: forbidden __private in documentation/],
  ["a Rust doc comment", "tests/raw.rs", "/// pavia_contract::__private::Token\nfn example() {}",
    /tests\/raw\.rs: forbidden __private in Rust docs/],
  ["a Rust doc attribute", "src/lib.rs", source + '\n#[doc = "__private"] pub fn leak() {}',
    /src\/lib\.rs: forbidden __private in Rust docs/],
  ["a bare hub", "tests/raw.rs", "use pavia_contract::__private;",
    /tests\/raw\.rs: name each __private import explicitly/],
  ["a glob import", "tests/raw.rs", "use pavia_contract::__private::*;",
    /tests\/raw\.rs: forbidden __private glob import/],
  ["an empty import", "tests/raw.rs", "use pavia_contract::__private::{};",
    /tests\/raw\.rs: empty __private import/],
  ["a malformed import", "tests/raw.rs", "use pavia_contract::__private::{Token::new};",
    /tests\/raw\.rs: invalid __private import name/],
  ["an unknown owner", "tests/raw.rs", "use absent::__private::Token;",
    /tests\/raw\.rs: unknown or ambiguous __private owner absent/],
  ["a missing export", "tests/raw.rs", "use pavia_contract::__private::{Token, Absent};",
    /pavia-contract: missing __private export Absent/],
]) {
  test("rejects " + problem, (t) => {
    const { write, refuse } = workspace(t);
    write(path, text);
    refuse(reason, update);
  });
}

const tokenUse = "use pavia_contract::__private::Token;\n";
const unusedInternal = /pavia-contract: unused __private export Internal/;
const unterminated = /tests\/raw\.rs: unterminated Rust comment or literal/;
const rustDocs = /src\/lib\.rs: forbidden __private in Rust docs/;

for (const [name, raw, lib, reason, expansion] of [
  ["line comment", tokenUse + "// use pavia_contract::__private::Internal;", bothExports, unusedInternal],
  ["block comment", tokenUse + "/* use pavia_contract::__private::Internal; */", bothExports, unusedInternal],
  ["nested block comment", tokenUse +
    "/* a /* use pavia_contract::__private::Internal; */ b use pavia_contract::__private::Internal; */",
    bothExports, unusedInternal],
  ["raw string", tokenUse + 'const RAW: &str = r#"say "hi; use pavia_contract::__private::Internal;"#;',
    bothExports, unusedInternal],
  ["string in a test", tokenUse + 'const NOTE: &str = "__private";'],
  ["string in production", tokenUse, source + 'pub fn note() -> &\'static str { "pavia_contract::__private::Token" }'],
  ["string in an expansion", "", source, /pavia-contract: unused __private export Token/,
    'pub fn note() -> &\'static str { "::renamed::__private::Token" }'],
  ["lifetimes", "struct Holder<'a>(&'a str);\n" + bothUses + "\nstruct Other<'b>(&'b str);", bothExports],
  ["lifetimes across a use", "type First = &'static str;\n" + bothUses + "\ntype Other = &'static str;", bothExports],
  ["quote in a char", "const Q: char = '\"';\n" + bothUses + '\nconst S: &str = "end";', bothExports],
  ["escaped quote in a char", "const Q: char = '\\\"';\n" + bothUses + '\nconst S: &str = "end";', bothExports],
  ["escaped apostrophe in a char", "const Q: char = '\\'';\n" + bothUses, bothExports],
  ["escaped backslash in a char", "const Q: char = '\\\\';\n" + bothUses, bothExports],
  ["astral char", "const Q: char = '🦀';\n" + bothUses, bothExports],
  ["single-line block doc", tokenUse, source + "/** see __private */ pub fn leak() {}", rustDocs],
  ["four slashes", tokenUse, source + "//// __private\npub fn plain() {}"],
  ["unterminated", tokenUse + "/* open", source, unterminated],
  ["unterminated string", tokenUse + 'const S: &str = "open', source, unterminated],
  ["unterminated raw string", tokenUse + 'const S: &str = r##"open"#;', source, unterminated],
  ["comments in a group", "use pavia_contract::__private::{Token, /* ignored */ // names\n Internal};", bothExports],
  ["conditional doc", tokenUse, source + '#[cfg_attr(docsrs, doc = "see __private")] pub fn leak() {}', rustDocs],
  ["raw doc", tokenUse, source + '#[doc = r#"__private"#] pub fn leak() {}', rustDocs],
  ["inner block doc", tokenUse, "/*! __private */" + source, rustDocs],
  ["ordinary block", tokenUse, source + "/**/ /*** __private */ pub fn plain() {}"],
  ["escaped quotes", tokenUse + 'const NOTE: &str = "\\"__private\\"";'],
  ["byte and C strings", tokenUse + 'const B: &[u8] = br##""__private"#"##;\nconst C: &core::ffi::CStr = cr"__private";'],
  ["raw identifier and byte char", "const r#type: u8 = b'\"';\n" + bothUses, bothExports],
]) {
  test("reads Rust code, not comments or literals: " + name, (t) => {
    const { write, pass, refuse } = workspace(t);
    write("tests/raw.rs", raw);
    if (lib) write("src/lib.rs", lib);
    if (expansion) write(fixture + "/expanded.in", expansion);
    if (reason) refuse(reason, update);
    else pass(update);
  });
}

test("rejects hidden names in rendered rustdoc", (t) => {
  const { write, refuse } = workspace(t);
  write("description.txt", "The name __private");
  write("src/lib.rs", source + '\n#[doc = include_str!("../description.txt")] pub fn leak() {}');
  refuse(/pavia-contract: forbidden __private in documentation/, update);
});

test("rejects missing expansions for a hub", (t) => {
  const { refuse } = workspace(t, { expansion: false });
  refuse(/pavia-contract: missing macro expansions/, update);
});

const adapters = ["Settle", "Context", "Failure", "Input", "Output"];
const required = "#[doc(hidden)] fn into_batch(self) -> crate::adapter::Batch;";
const serverSource = `
pub mod pavia_proto {}
pub mod pavia_contract {}
pub mod pavia_codec {}
pub use pavia_proto as proto;
pub use pavia_contract as contract;
pub use pavia_codec as codec;

mod adapter {
    mod sealed { pub trait Sealed<T = ()> {} }
    pub struct Batch;
    pub trait Settle<S, E>: sealed::Sealed<(S, E)> {}
    pub trait Context: sealed::Sealed {}
    pub trait Failure: sealed::Sealed {}
    pub trait Input: sealed::Sealed {}
    pub trait Output: sealed::Sealed {}
}
pub mod service {
    pub trait Service { ${required} }
    mod proxy {
        mod sealed {
            pub trait Notify<S> { fn send_notification(&self) -> S; }
            pub trait Call { fn send_call(&self); }
        }
        pub trait NotifyTarget: sealed::Notify<Self::Sent> + Sync { type Sent; }
        pub trait CallTarget: NotifyTarget + sealed::Call {}
    }
    pub use proxy::{CallTarget, NotifyTarget};
}
#[doc(hidden)]
pub mod __private {
    pub use crate::service::Service;
    pub use crate::adapter::{Batch, Settle, Context, Failure, Input, Output};
}
pub mod websocket {
    mod sealed { pub trait Sealed {} }
    pub trait Accept: sealed::Sealed {}
}
`;

function serverFixture(t) {
  const result = workspace(t, { server: true });
  result.write(fixture + "/expanded.in", "pub use ::renamed::__private::Batch;");
  result.write("tests/raw.rs", `use pavia_server::__private::{Service, ${adapters.join(", ")}};`);
  return result;
}

test("accepts a macro-implemented service and sealed hub adapters", (t) => {
  const { write, pass, listing } = serverFixture(t);
  write("src/lib.rs", serverSource.replace(required, required + " fn provided(&self) {}"));
  pass(update);
  pass();
  const api = readFileSync(listing, "utf8");
  assert.match(api, /pub trait pavia_server::service::Service/);
  assert.doesNotMatch(api, /__private|into_batch|Batch|adapter::/);
});

test("keeps websocket::Accept public with a private seal", (t) => {
  const { write, pass, listing } = serverFixture(t);
  write("src/lib.rs", serverSource);
  pass(update);
  pass();
  assert.match(readFileSync(listing, "utf8"), /pub trait pavia_server::websocket::Accept/);
});

for (const [problem, change] of [
  ["missing bound", serverSource.replace("mod sealed { pub trait Sealed {} }", "").replace("Accept: sealed::Sealed", "Accept")],
  ["exposed seal", serverSource.replace("mod sealed { pub trait Sealed {}", "pub mod sealed { pub trait Sealed {}")],
  ["another module's seal", serverSource.replace("mod sealed { pub trait Sealed {} }", "use crate::sealed;") +
    "mod sealed { pub trait Sealed {} }"],
  ["private module", serverSource.replace("pub mod websocket", "mod websocket") + "pub use websocket::Accept;"],
  ["hidden trait", serverSource.replace("pub trait Accept", "#[doc(hidden)] pub trait Accept")],
  ["hidden module", serverSource.replace("pub mod websocket", "#[doc(hidden)] pub mod websocket")],
  ["root namesake", serverSource.replace("pub mod websocket", "pub mod other") +
    "mod sealed { pub trait Sealed {} } pub trait Accept: sealed::Sealed {}"],
]) {
  test("rejects websocket::Accept with " + problem, (t) => {
    const { write, refuse } = serverFixture(t);
    write("src/lib.rs", change);
    refuse(/pavia-server: expected sealed trait websocket::Accept/, update);
  });
}

test("keeps the public proxy targets and their private bounds", (t) => {
  const { pass, listing } = serverFixture(t);
  pass(update);
  pass();
  const api = readFileSync(listing, "utf8");
  assert.match(api, /pub trait pavia_server::service::NotifyTarget/);
  assert.match(api, /pub trait pavia_server::service::CallTarget/);
  assert.doesNotMatch(api, /send_notification|send_call/);
});

for (const [name, problem, change] of [
  ["NotifyTarget", "missing bound", serverSource.replace("sealed::Notify<Self::Sent> + ", "")
    .replace("pub trait Notify<S> { fn send_notification(&self) -> S; }", "")],
  ["CallTarget", "missing bound", serverSource.replace(" + sealed::Call", "")
    .replace("pub trait Call { fn send_call(&self); }", "")],
  ["NotifyTarget", "wrong result", serverSource.replace("Notify<Self::Sent>", "Notify<()>")],
  ["CallTarget", "wrong bound", serverSource.replace("trait Call ", "trait Other ").replace("sealed::Call", "sealed::Other")],
  ["CallTarget", "empty marker", serverSource.replace("fn send_call(&self);", "")],
  ["CallTarget", "default method body", serverSource.replace("fn send_call(&self);", "fn send_call(&self) {}")],
  ["CallTarget", "generic seal argument", serverSource.replace("trait Call {", "trait Call<T> {")
    .replace("sealed::Call {}", "sealed::Call<()> {}")],
  ["NotifyTarget", "another trait's Sent", serverSource.replace("mod proxy {",
    "pub trait Other { type Sent; } mod proxy { use super::Other;")
    .replace("sealed::Notify<Self::Sent>", "Other + sealed::Notify<<Self as Other>::Sent>")],
  ["NotifyTarget", "wrong module", serverSource.replace("mod proxy {", "mod other {").replace("use proxy::", "use other::")],
  ["NotifyTarget", "exposed seal", serverSource.replace("mod proxy {", "mod proxy { pub use sealed::Notify;")
    .replace("proxy::{CallTarget", "proxy::{Notify, CallTarget")],
  ["CallTarget", "exposed seal", serverSource.replace("mod proxy {", "mod proxy { pub use sealed::Call;")
    .replace("proxy::{CallTarget", "proxy::{Call as Marker, CallTarget")],
]) {
  test("rejects proxy target " + name + " with " + problem, (t) => {
    const { write, refuse } = serverFixture(t);
    write("src/lib.rs", change);
    refuse(new RegExp("pavia-server: expected sealed trait service::" + name), update);
  });
}

const implemented = serverSource.replace("mod adapter {", `
pub struct HandlerContext;
pub struct Accepts<T>(pub T);

mod adapter {
    impl sealed::Sealed for crate::HandlerContext {}
    impl Context for crate::HandlerContext {
        fn from_context() -> Self { Self }
    }
    impl<T> sealed::Sealed for crate::Accepts<T> {}
    impl<T> Input for crate::Accepts<T> {
        type Item = T;
    }`)
  .replace("trait Context: sealed::Sealed {}", "trait Context: sealed::Sealed { fn from_context() -> Self; }")
  .replace("trait Input: sealed::Sealed {}", "trait Input: sealed::Sealed { type Item; }");

const hiddenAdapters = adapters.reduce((code, name) =>
  code.replace("pub trait " + name, "#[doc(hidden)] pub trait " + name), implemented);

test("requires hidden adapters when public types implement them", (t) => {
  const { write, refuse } = serverFixture(t);
  write("src/lib.rs", implemented);
  refuse(/pavia-server: public \d+ needs pavia_server::adapter::(Context|Input), which has no public path/, update);
});

for (const [problem, change, reason] of [
  ["hidden public impl", serverSource + `
    pub struct Visible;
    #[doc(hidden)] impl Default for Visible { fn default() -> Self { Self } }`,
    /pavia-server: forbidden hidden item \d+/],
  ["hidden hub impl", implemented.replace("impl Context for", "#[doc(hidden)] impl Context for"),
    /pavia-server: forbidden hidden item \d+/],
  ["hidden unregistered trait", serverSource + "pub mod other { #[doc(hidden)] pub trait Context {} }",
    /pavia-server: forbidden hidden item Context/],
  ["public path to a hidden adapter", hiddenAdapters + "pub use adapter::Context as PublicContext;",
    /pavia-server: expected sealed trait Context/],
]) {
  test("rejects a " + problem, (t) => {
    const { write, refuse } = serverFixture(t);
    write("src/lib.rs", change);
    refuse(reason, update);
  });
}

test("keeps hub adapters on public types out of the listing", (t) => {
  const { write, pass, listing } = serverFixture(t);
  write("src/lib.rs", hiddenAdapters);
  pass(update);
  pass();
  const api = readFileSync(listing, "utf8");
  assert.match(api, /pub struct pavia_server::HandlerContext/);
  assert.match(api, /pub struct pavia_server::Accepts<T>/);
  assert.doesNotMatch(api, /adapter::|from_context|Accepts<T>::Item/);
});

const serviceRule = /pavia-server: expected macro-implemented trait service::Service/;
const hiddenBatch = /pavia-server: forbidden hidden item into_batch/;
const extra = (item) => serverSource.replace(required, required + " " + item);

for (const [problem, change, reason] of [
  ["visible required method", extra("fn visible(&self);"), serviceRule],
  ["required type", extra("type Item;"), serviceRule],
  ["required constant", extra("const VALUE: bool;"), serviceRule],
  ["no required method", serverSource.replace(required, "fn provided(&self) {}"), serviceRule],
  ["hidden default", serverSource.replace(required,
    "#[doc(hidden)] fn into_batch(&self) -> crate::adapter::Batch { crate::adapter::Batch }"), hiddenBatch],
  ["public return", extra("#[doc(hidden)] fn leak(self) -> crate::pavia_proto::Public;")
    .replace("mod pavia_proto {}", "mod pavia_proto { pub struct Public; }"), /forbidden hidden item leak/],
  ["public hub type", extra("#[doc(hidden)] fn leak(self) -> crate::HandlerError;")
    .replace("mod adapter {", "pub struct HandlerError; mod adapter {")
    .replace("pub mod __private {", "pub mod __private { pub use crate::HandlerError;"), /forbidden hidden item leak/],
  ["lifetime argument", serverSource.replace("struct Batch;", "struct Batch<'a>(pub &'a str);")
    .replace("-> crate::adapter::Batch;", "-> crate::adapter::Batch<'static>;"), hiddenBatch],
  ["lifetime parameter", serverSource.replace("into_batch(", "into_batch<'a>("), hiddenBatch],
  ["type parameter", serverSource.replace("into_batch(", "into_batch<T>("), hiddenBatch],
  ["where clause", serverSource.replace(required, required.replace(";", " where Self: Sized;")), hiddenBatch],
  ["explicit reference lifetime", serverSource.replace("into_batch(self)", "into_batch(&'static self)"), hiddenBatch],
  ["missing export", serverSource.replace("pub use crate::service::Service;", ""), serviceRule],
  ["renamed export", serverSource.replace("service::Service;", "service::Service as Other;"), serviceRule],
  ["different trait", serverSource.replace("mod adapter {", "mod adapter { pub trait Service {}")
    .replace("service::Service;", "adapter::Service;"), serviceRule],
  ["hidden-only trait", serverSource.replace("pub mod service", "mod service") +
    "pub use service::{CallTarget, NotifyTarget};", serviceRule],
  ["unrelated hidden item", serverSource + "#[doc(hidden)] pub fn other() {}", /forbidden hidden item other/],
  ["exposed seal", serverSource.replace("mod sealed", "pub mod sealed")
    .replace("mod adapter", "pub mod adapter"), /expected sealed trait Settle/],
  ["aliased seal", serverSource.replace("mod sealed", "pub mod sealed") +
    "pub use adapter::sealed::Sealed as Marker;", /expected sealed trait Settle/],
  ["root namesake", serverSource.replace("pub trait Context: sealed::Sealed {}", "pub trait Context {}") +
    "mod sealed { pub trait Sealed {} } pub trait Context: sealed::Sealed {}", /expected sealed trait Context/],
  ["missing codec", serverSource.replace("pub use pavia_codec as codec;", ""), /missing server re-export codec/],
]) {
  test("rejects a service fixture with " + problem, (t) => {
    const { write, refuse } = serverFixture(t);
    write("src/lib.rs", change);
    refuse(reason, update);
  });
}

for (const name of adapters) {
  test("requires the sealed hub adapter " + name, (t) => {
    const { write, refuse } = serverFixture(t);
    const reason = new RegExp("pavia-server: expected sealed trait " + name);
    write("src/lib.rs", serverSource.replace(", " + name, "") + `pub use adapter::${name};`);
    refuse(reason, update);
    const bound = name === "Settle" ? "Settle<S, E>: sealed::Sealed<(S, E)>" : name + ": sealed::Sealed";
    write("src/lib.rs", serverSource.replace(bound, bound.split(":")[0]));
    refuse(reason, update);
  });
}

test("rejects a sealed method using only a publicly aliased hub type", (t) => {
  const { write, refuse } = workspace(t);
  write("src/lib.rs", source + "pub use inner::Token as VisibleToken;");
  refuse(/pavia-contract: forbidden hidden item bind/, update);
});
