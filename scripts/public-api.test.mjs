import assert from "node:assert/strict";
import { execFileSync, spawnSync } from "node:child_process";
import { mkdirSync, mkdtempSync, readFileSync, renameSync, rmSync, symlinkSync, writeFileSync } from "node:fs";
import { join, resolve } from "node:path";
import { test } from "node:test";

const check = resolve("scripts/check-public-api.sh");
const manifest = '[workspace]\n[package]\nname = "pavia-contract"\nversion = "0.0.0"\nedition = "2024"\n';
const source = `
mod sealed { pub trait Sealed {} }
mod inner {
    pub struct Token;
    #[derive(Clone, Copy, PartialEq, Eq)]
    pub struct Export;
    pub struct Internal;
}
pub use inner::Export as Visible;
pub trait OptionField: sealed::Sealed {}
pub trait MapKey: sealed::Sealed {
    #[doc(hidden)]
    fn bind(&self, token: crate::__private::Token);
}
#[doc(hidden)]
pub mod __private {
    pub use crate::inner::Token;
}
pub fn generic<T: Clone>(_: T) {}
`;

function workspace(t) {
  mkdirSync("target", { recursive: true });
  const cwd = mkdtempSync(resolve("target/public-api-"));
  t.after(() => rmSync(cwd, { recursive: true, force: true }));
  const write = (path, text) => writeFileSync(join(cwd, path), text);
  const env = { ...process.env };
  delete env.CI;
  delete env.GITHUB_ACTIONS;
  delete env.PAVIA_UPDATE_PUBLIC_API;
  execFileSync("git", ["init", "-q"], { cwd });
  for (const dir of ["src", "examples", "tests", "docs/design", "docs/public-api"]) mkdirSync(join(cwd, dir), { recursive: true });
  write(".gitignore", "target/\n");
  write("Cargo.toml", manifest);
  write("docs/design/public-api.md", "| [pavia-contract](../public-api/pavia-contract.txt) | Types |\n");
  write("src/lib.rs", source);
  write("tests/raw.rs", "use pavia_contract::__private::Token;");
  execFileSync("cargo", ["generate-lockfile", "--offline"], { cwd, env });
  const run = (overrides = {}) => {
    const result = spawnSync("bash", [check], { cwd, env: { ...env, ...overrides }, encoding: "utf8" });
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
  return { cwd, write, refuse, pass, listing: join(cwd, "docs/public-api/pavia-contract.txt") };
}

const update = { PAVIA_UPDATE_PUBLIC_API: "1" };

test("explicit rlib targets also need a listing", (t) => {
  const { write, refuse, pass } = workspace(t);
  write("Cargo.toml", manifest + '[lib]\ncrate-type = ["rlib"]\n');
  refuse(/missing.*pavia-contract/);
  pass(update);
  pass();
});

test("every library must have an index entry", (t) => {
  const { write, refuse } = workspace(t);
  write("docs/design/public-api.md", "");
  refuse(/index.*pavia-contract/, update);
});

test("binary-only packages must appear in the index without a library listing", (t) => {
  const { cwd, write, refuse, pass } = workspace(t);
  mkdirSync(join(cwd, "tool"));
  write("Cargo.toml", manifest.replace("[workspace]", '[workspace]\nmembers = ["tool"]'));
  write("tool/Cargo.toml", '[package]\nname = "tool"\nversion = "0.0.0"\nedition = "2024"\n[[bin]]\nname = "tool"\npath = "tool.rs"\n');
  write("tool/tool.rs", "fn main() {}");
  execFileSync("cargo", ["generate-lockfile", "--offline"], { cwd });
  refuse(/index.*tool/, update);
  write("docs/design/public-api.md", "| [pavia-contract](../public-api/pavia-contract.txt) | Types |\n| tool | Binary only |\n");
  pass(update);
  pass();
});

test("documentation examples cannot use the hidden module", (t) => {
  const { write, refuse } = workspace(t);
  write("docs/guide.md", "```rust\nuse pavia_contract::__private::Token;\n```\n");
  refuse(/forbidden.*__private/, update);
});

test("local updates refuse redirected listings", (t) => {
  const { cwd, refuse } = workspace(t);
  const dir = join(cwd, "docs/public-api");
  renameSync(dir, dir + "-other");
  symlinkSync("public-api-other", dir);
  refuse(/unexpected.*public-api/, update);
});

for (const [problem, change, reason] of [
  ["public seal", source.replace("mod sealed", "pub mod sealed"), /sealed.*MapKey/],
  ["aliased seal", source + "pub use sealed::Sealed as Marker;", /sealed.*MapKey/],
  ["receiver alone", source.replace(", token: crate::__private::Token", ""), /hidden.*bind/],
  ["hidden type in public API", source + "pub fn take(_: crate::__private::Token) {}", /__private.*public API/],
  ["adapter type outside adapter", source + "pub mod axum { pub struct Router; }", /axum in public API/],
  ["production import", source + "use crate::__private::Token;", /forbidden.*__private/],
]) {
  test("rejects " + problem, (t) => {
    const { write, refuse } = workspace(t);
    write("src/lib.rs", change);
    refuse(reason, update);
  });
}

test("only an explicit local update can replace the complete API", (t) => {
  const { write, pass, refuse, listing } = workspace(t);
  for (const value of ["", "true", "0", "01"]) refuse(/PAVIA_UPDATE_PUBLIC_API/, { PAVIA_UPDATE_PUBLIC_API: value });
  refuse(/CI/, { ...update, CI: "true" });
  refuse(/missing.*pavia-contract/);
  pass(update);
  const expected = readFileSync(listing, "utf8");
  assert.match(expected, /pavia_contract::Visible/);
  assert.doesNotMatch(expected, /__private|::Internal|::bind\b/);
  pass();
  write("src/lib.rs", source + '\n#[doc = "A new API."] pub fn added() {}');
  refuse(/added/);
  write("src/lib.rs", source.replace("T: Clone", "T: Copy"));
  refuse(/Copy/);
  assert.equal(readFileSync(listing, "utf8"), expected);
  write("src/lib.rs", source);
  for (const bad of ["", "damaged\n"]) {
    write("docs/public-api/pavia-contract.txt", bad);
    refuse(/pavia-contract/);
  }
  pass(update);
  write("docs/public-api/extra.txt", expected);
  refuse(/unexpected.*extra/);
});

test("hidden items, sealed traits and the server boundary fail closed", (t) => {
  const { write, pass, refuse, listing } = workspace(t);
  pass(update);
  const expected = readFileSync(listing, "utf8");
  for (const [change, reason] of [
    [source + "\n#[doc(hidden)] pub fn invisible() {}", /hidden.*invisible/],
    [source + "\n#[doc(hidden)] pub fn assert_fields_are_eq() {}", /hidden.*assert_fields_are_eq/],
    [source.replace("Token);", "Token) {}"), /hidden.*bind/],
    [source.replace("token: crate::__private::Token", "token: u8"), /hidden.*bind/],
    [source.replace("trait MapKey: sealed::Sealed", "trait MapKey"), /sealed.*MapKey/],
    [source.replace("#[doc(hidden)]\npub mod", "pub mod"), /__private/],
    [source.replace("pub use crate::inner::Token;", "pub use crate::inner::{Token, Internal};"), /unused.*Internal/],
  ]) {
    write("src/lib.rs", change);
    refuse(reason, update);
  }
  write("src/lib.rs", source);
  write("tests/raw.rs", "use pavia_contract::__private::{Token, Absent};");
  refuse(/missing.*Absent/, update);
  write("tests/raw.rs", "use pavia_contract::__private::Token;");
  for (const path of ["README.md", "examples/leak.rs", "src/lib.rs"]) {
    const content = path === "src/lib.rs" ? source + '\n#[doc = "use pavia_contract::__private::Token;"] pub fn leak() {}' : "use pavia_contract::__private::Token;";
    write(path, content);
    refuse(/forbidden.*__private/, update);
    write(path, path === "src/lib.rs" ? source : "");
  }
  assert.equal(readFileSync(listing, "utf8"), expected);
});
