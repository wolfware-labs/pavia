import assert from "node:assert/strict";
import { Buffer } from "node:buffer";
import { spawnSync } from "node:child_process";
import {
  copyFileSync, cpSync, mkdirSync, mkdtempSync, readFileSync, readdirSync, renameSync, rmSync, symlinkSync,
  writeFileSync,
} from "node:fs";
import { tmpdir } from "node:os";
import { basename, dirname, join, posix, win32 } from "node:path";
import process from "node:process";
import test from "node:test";
import { pathToFileURL } from "node:url";
import { LIB_DIR, listings, listingsFrom, nativeFs } from "./typescript-api.mjs";

const compiler = join(import.meta.dirname, "node_modules/@typescript/native/bin/tsc");

function link(target, path) {
  symlinkSync(target, path, "junction");
}

function outside(t, name, text) {
  const dir = mkdtempSync(join(tmpdir(), "pavia-outside-"));
  t.after(() => rmSync(dir, { recursive: true, force: true }));
  const file = join(dir, name);
  writeFileSync(file, text);
  return file;
}

function overlongNameCode(platform) {
  return platform === "win32" ? "ENOENT" : "ENAMETOOLONG";
}

function missing(path) {
  return Object.assign(new Error("ENOENT: no such file or directory, " + path), { code: "ENOENT" });
}

function memoryFs(entries, base, { reverse = false } = {}) {
  const kinds = (file, directory, link) => ({
    isFile: () => file,
    isDirectory: () => directory,
    isSymbolicLink: () => link,
  });
  function children(path) {
    const names = new Map();
    for (const key of entries.keys()) {
      if (!key.startsWith(path + "/")) continue;
      const [name, ...rest] = key.slice(path.length + 1).split("/");
      names.set(name, names.get(name) || rest.length > 0);
    }
    return names;
  }
  return {
    lstat(path) {
      if (path === "/lib" || path.startsWith("/lib/")) return base.lstat(path);
      const found = entries.get(path);
      if (found?.file !== undefined) return { ...kinds(true, false, false), size: Buffer.byteLength(found.file) };
      if (found) return { ...kinds(false, false, true), size: found.link.length };
      if (children(path).size) return { ...kinds(false, true, false), size: 0 };
      throw missing(path);
    },
    readdir(path) {
      if (path === "/lib" || path.startsWith("/lib/")) return base.readdir(path);
      const names = children(path);
      if (!names.size) throw missing(path);
      const sorted = [...names.keys()].sort();
      return (reverse ? sorted.reverse() : sorted).map((name) => {
        const found = entries.get(path + "/" + name);
        const type = names.get(name) ? kinds(false, true, false) : kinds(found.file !== undefined, false, found.link !== undefined);
        return { name, ...type };
      });
    },
    read(path) {
      if (path === "/lib" || path.startsWith("/lib/")) return base.read(path);
      const found = entries.get(path);
      if (found?.file === undefined) throw missing(path);
      return found.file;
    },
  };
}

function fixture() {
  const entries = new Map();
  const manifest = {
    name: "@pavia/client",
    type: "module",
    main: "./dist/index.js",
    types: "./dist/index.d.ts",
    exports: {},
  };
  function write(file, value) {
    entries.set(posix.join("/pkg", file), { file: value });
  }
  function entry(key, types, runtime = "export {};") {
    const name = key === "." ? "index" : key.slice(2) + "/index";
    const targets = {
      "@pavia/source": `./src/${name}.ts`,
      types: `./dist/${name}.d.ts`,
      default: `./dist/${name}.js`,
    };
    manifest.exports[key] = targets;
    write(targets.types, types);
    write(targets.default, runtime);
    write(targets["@pavia/source"], types);
    return targets;
  }
  function render({ reverse, ...options } = {}) {
    write("package.json", JSON.stringify(manifest));
    return listingsFrom(memoryFs(entries, nativeFs({ "/lib": LIB_DIR }), { reverse }), options);
  }
  function materialize(t) {
    const root = mkdtempSync(join(tmpdir(), "pavia-api-"));
    t.after(() => rmSync(root, { recursive: true, force: true }));
    write("package.json", JSON.stringify(manifest));
    for (const [path, found] of entries) {
      if (found.file === undefined) continue;
      const file = join(root, path.slice("/pkg/".length));
      mkdirSync(dirname(file), { recursive: true });
      writeFileSync(file, found.file);
    }
    return root;
  }
  return {
    entries, manifest, write, entry, render, materialize,
    remove: (file) => entries.delete(posix.join("/pkg", file)),
    link: (file, target = "/elsewhere") => entries.set(posix.join("/pkg", file), { link: target }),
  };
}

test("a type-only signature change appears in the root listing", () => {
  const { entry, render } = fixture();
  entry(".", "export interface Options { readonly timeout?: number }");
  const before = render();
  assert.match(before.get("index.txt"), /readonly timeout\?: number/);
  entry(".", "export interface Options { readonly timeout?: string }");
  const after = render();
  assert.match(after.get("index.txt"), /readonly timeout\?: string/);
  assert.equal(before.get("files.txt"), after.get("files.txt"));
});

test("switching a same-spelled return type across entries breaks a caller and changes its binding", (t) => {
  const { entry, write, render, materialize } = fixture();
  for (const module of ["a", "b"]) {
    write("dist/" + module + ".d.ts", "export declare class State { private brand; readonly value: number }");
  }
  entry("./generated", 'export type {State as Left} from "../a.js"; export type {State as Right} from "../b.js";');
  entry("./wire", "export type Frame = Uint8Array;");
  write("caller.ts", [
    'import { read } from "./dist/index.js";',
    'import type { Left } from "./dist/generated/index.js";',
    "const value: Left = read();",
  ].join("\n"));
  function check(module) {
    const types = 'import {State} from "./' + module + '.js"; export declare function read(): State;';
    entry(".", types, "export function read() {}");
    const args = [compiler, "--ignoreConfig", "--strict", "--noEmit", "--target", "ES2022", "caller.ts"];
    const result = spawnSync(process.execPath, args, { cwd: materialize(t), encoding: "utf8" });
    return { result, listings: render() };
  }
  const a = check("a");
  const b = check("b");
  assert.equal(a.result.status, 0, a.result.stdout);
  assert.notEqual(b.result.status, 0);
  assert.match(b.result.stdout, /TS2322/);
  assert.match(a.listings.get("index.txt"), /read\(\): .*Left/);
  assert.match(b.listings.get("index.txt"), /read\(\): .*Right/);
  for (const name of ["generated.txt", "wire.txt"]) assert.equal(a.listings.get(name), b.listings.get(name));
});

test("the first public entry names a shared declaration regardless of package and export order", () => {
  const { entry, render, write } = fixture();
  write("dist/shared.d.ts", "export interface Item { id: number }");
  entry("./generated", 'export type { Item as Output } from "../shared.js";');
  entry(".", [
    "interface Detail { value: string }",
    "export interface Zebra { detail: Detail }",
    'export type { Item } from "./shared.js";',
  ].join("\n"));
  const result = render();
  const index = result.get("index.txt");
  assert.match(index, /^type Item\ntype Zebra$/m);
  assert.match(index, /interface Detail\$1[\s\S]*interface Item[\s\S]*interface Zebra/);
  assert.match(result.get("generated.txt"), /^type Output = index\.Item$/m);
});

test("a private helper never takes the name of a public declaration", () => {
  const { entry, render } = fixture();
  entry(".", [
    "export {};",
    "type Foo = { a: string };",
    "export type Foo$1 = { b: number };",
    "export type User = { f: Foo };",
  ].join("\n"));
  const index = render().get("index.txt");
  assert.match(index, /^export type Foo\$1 = \{\s*b: number;\s*\};$/m);
  const helper = index.match(/^type (Foo\$\d+) = \{\s*a: string;\s*\};$/m)?.[1];
  assert.ok(helper, index);
  assert.notEqual(helper, "Foo$1");
  assert.match(index, new RegExp("f: " + helper.replace("$", "\\$")));
});

test("toNative maps virtual paths onto the mounts of each platform", async () => {
  const { toNative } = await import("./typescript-api.mjs");
  const drive = { "/pkg": "C:\\pkg", "/ws": "C:\\ws" };
  assert.equal(toNative("/pkg/dist/a.d.ts", drive, win32), "C:\\pkg\\dist\\a.d.ts");
  const unc = { "/pkg": "\\\\server\\share\\pkg" };
  assert.equal(toNative("/pkg/dist/a.d.ts", unc, win32), "\\\\server\\share\\pkg\\dist\\a.d.ts");
  assert.equal(toNative("/pkg", unc, win32), "\\\\server\\share\\pkg");
  const plain = { "/pkg": "/home/me/pkg", "/pkg/deep": "/other" };
  assert.equal(toNative("/pkg/dist/a.d.ts", plain, posix), "/home/me/pkg/dist/a.d.ts");
  assert.equal(toNative("/pkg/deep/a.d.ts", plain, posix), "/other/a.d.ts");
});

test("toNative refuses a path that is not a clean path under a mount", async () => {
  const { toNative } = await import("./typescript-api.mjs");
  const mounts = { "/pkg": "/home/me/pkg" };
  for (const path of ["/other/a", "/pkgx/a", "/pkg/../a", "/pkg/./a", "/pkg//a", "/pkg/a\\b", "pkg/a", "/pkg/"]) {
    assert.throws(() => toNative(path, mounts, posix), (error) => error.message.includes(path), path);
  }
});

test("two package files that differ only in case are refused", () => {
  const { entry, render, write } = fixture();
  write("dist/item.d.ts", "export interface Lower { a: string }");
  write("dist/item.js", "export {};");
  write("dist/Item.d.ts", "export interface Upper { b: string }");
  write("dist/Item.js", "export {};");
  entry(".", 'export type { Lower } from "./item.js"; export type { Upper } from "./Item.js";');
  assert.throws(render, /differs from .*only in casing/);
});

test("a symlink to a regular file in place of a declaration file is refused", {
  skip: process.platform === "win32",
}, (t) => {
  const { entry, materialize } = fixture();
  const targets = entry(".", "export {};");
  const root = materialize(t);
  const declaration = join(root, targets.types);
  rmSync(declaration);
  symlinkSync(outside(t, "outside.d.ts", "export {};"), declaration, "file");
  assert.throws(() => listings(root), /regular file/);
});

test("the inventory names files with slashes only", () => {
  const { entry, render, write } = fixture();
  write("dist/nested/shared.d.ts", "export interface Item { id: number }");
  entry(".", 'export type { Item } from "./nested/shared.js";');
  const inventory = render().get("files.txt");
  assert.match(inventory, /^dist\/nested\/shared\.d\.ts \.$/m);
  assert.equal(inventory.includes("\\"), false);
});

test("qualifies the other entry's State when both entries declare State", () => {
  const { entry, render } = fixture();
  entry("./generated", "export interface State { generated: number }");
  entry(".", [
    'import type { State as Other } from "./generated/index.js";',
    "export interface State { local: number; next: Other }",
  ].join("\n"));
  assert.match(render().get("index.txt"), /next: generated\.State/);
});

test("preserves standard library namespaces in public signatures", () => {
  const { entry, render } = fixture();
  const signature = "export declare function format(locale: Intl.Locale): string;";
  entry(".", signature, "export function format(locale) { return locale.toString(); }");
  assert.ok(render().get("index.txt").includes(signature));
});

test("rejects a namespace import in a public type with its file name", () => {
  const { entry, render, write } = fixture();
  write("dist/frames.d.ts", "export interface Meta { version: number }");
  entry(".", 'import * as ns from "./frames.js"; export interface Frame { meta: ns.Meta }');
  assert.throws(render, /unsupported namespace import.*index\.d\.ts/);
});

test("rejects module declarations exported or referenced by a public type", () => {
  const { entry, render } = fixture();
  const namespace = "declare namespace Frames { interface Meta { version: number } }";
  entry(".", "export " + namespace);
  assert.throws(render, /unsupported module.*index\.d\.ts/);
  entry(".", namespace + " export interface Frame { meta: Frames.Meta }");
  assert.throws(render, /unsupported module.*index\.d\.ts/);
});

test("keeps roles across aliases and stars and detects runtime drift without running code", () => {
  const { write, entry, render } = fixture();
  write("dist/state.d.ts", "export declare class State {}");
  write("dist/state.js", "throw Error(); export class State {}");
  write("dist/names.d.ts", 'export type { State as Data } from "./state.js";');
  entry(".", 'export { Data as Alias } from "./names.js"; export type * from "./state.js";');
  const types = render().get("index.txt");
  assert.match(types, /type Alias/);
  assert.match(types, /type State/);
  entry(".", 'export * from "./state.js";', 'export * from "./state.js";');
  const both = render().get("index.txt");
  assert.match(both, /type\+value State/);
  assert.match(both, /runtime State/);
  write("dist/index.js", "export const extra = 1;");
  assert.throws(render, /runtime.*State.*extra|runtime.*extra.*State/);
});

test("follows cycles and private helper types and preserves merged names, generics and overload order", () => {
  const { entry, render } = fixture();
  function contract(leaf, reverse) {
    const calls = [
      'export declare function call<T extends string>(x: T): "text";',
      'export declare function call(x: unknown): "fallback";',
    ];
    entry("./wire", [
      "interface Inner { next?: Item; leaf: " + leaf + " }",
      "export interface Item { readonly node: Inner }",
      "export interface Item { readonly id: number }",
      "export declare const Kind: { readonly A: 1 };",
      "export type Kind = (typeof Kind)[keyof typeof Kind];",
      ...(reverse ? calls.reverse() : calls),
    ].join("\n"), "export const Kind = {}; export function call() {}");
    return render().get("wire.txt");
  }
  entry(".", "export {};");
  const before = contract("string", false);
  assert.match(before, /leaf: string/);
  assert.match(before, /readonly id: number/);
  assert.match(before, /type\+value Kind/);
  assert.match(before, /keyof typeof Kind/);
  assert.match(before, /call<T extends string>\(x: T\): "text"/);
  assert.notEqual(before, contract("number", false));
  assert.notEqual(before, contract("string", true));
});

test("ignores private details and unrelated declarations but preserves branding and protected members", () => {
  const { entry, render, write } = fixture();
  function contract(member, value = "string") {
    entry(".", "export declare class Box { " + member + " protected get(): " + value + " }",
      "export class Box { get() { return '" + value + "' } }");
    write("dist/internal.d.ts", "export type Hidden = " + value + ";");
    return render();
  }
  const first = contract("private data;");
  assert.doesNotMatch(first.get("index.txt"), /data|Hidden/);
  assert.match(first.get("files.txt"), /internal.d.ts.*internal/);
  const renamed = contract("private renamed; private another;");
  write("dist/index.js", "export class Box { get() { return 'new'; } }");
  write("dist/internal.d.ts", "export type Hidden = number;");
  assert.deepEqual(first, renamed);
  assert.deepEqual(first, render());
  assert.notEqual(first.get("index.txt"), contract("").get("index.txt"));
  assert.notEqual(first.get("index.txt"), contract("private data;", "number").get("index.txt"));
});

test("a type move changes only files.txt and keeps the entry barrel reachable", () => {
  const { entry, render, write } = fixture();
  const shape = "export interface Item { value: number }";
  entry(".", 'export type { Item } from "./barrel.js";');
  entry("./generated", 'export type { Item as Output } from "../barrel.js";');
  entry("./wire", "export type Flag = boolean;");
  write("dist/barrel.d.ts", shape);
  const before = render();
  write("dist/moved.d.ts", shape);
  write("dist/barrel.d.ts", 'export * from "./moved.js";');
  const after = render();
  for (const name of ["index.txt", "generated.txt", "wire.txt"]) assert.equal(before.get(name), after.get(name));
  assert.notEqual(before.get("files.txt"), after.get("files.txt"));
  for (const file of ["barrel", "moved"]) {
    assert.match(after.get("files.txt"), new RegExp(file + "\\.d\\.ts.*generated"));
  }
});

test("rejects unresolved references and unsupported exports without losing a name", () => {
  const { entry, render } = fixture();
  entry(".", 'export type { X } from "./missing.js";');
  assert.throws(render, /missing/);
  entry(".", "export interface Bad { key: Unknown }");
  assert.throws(render, /Unknown/);
  entry(".", "export default class Widget {}", "export default class Widget {}");
  assert.throws(render, /unsupported.*default/);
});

test("tracks ordered conditions, moved targets and added and removed subpaths", () => {
  const { entry, manifest, render, write } = fixture();
  const targets = entry(".", "export {};");
  const first = render();
  const { types, default: js, ...source } = targets;
  manifest.exports["."] = { ...source, default: js, types };
  const reordered = render();
  assert.notEqual(first.get("files.txt"), reordered.get("files.txt"));
  write("dist/other.js", "export {};");
  manifest.exports["."].default = "./dist/other.js";
  const moved = render();
  assert.notEqual(reordered.get("files.txt"), moved.get("files.txt"));
  entry("./extra", "export type Kind = string;");
  assert.match(render().get("extra.txt"), /Kind/);
  delete manifest.exports["./extra"];
  assert.equal(render().has("extra.txt"), false);
});

test("rejects a fourth export condition", () => {
  const { entry, render } = fixture();
  const targets = entry(".", "export {};");
  targets.import = targets.default;
  assert.throws(render, /unsupported conditions for \./);
});

test("rejects a missing main even when the root export resolves", () => {
  const { entry, manifest, render } = fixture();
  entry(".", "export {};");
  manifest.main = "./dist/missing.js";
  assert.throws(render, /missing target \.\/dist\/missing\.js/);
});

test("rejects unsupported, ambiguous and missing targets and links outside the package", () => {
  const { entry, manifest, render, remove, link } = fixture();
  const targets = entry(".", "export {};");
  for (const key of ["./*", "./index", "./files"]) {
    manifest.exports[key] = targets;
    assert.throws(render, /unsupported|collision/);
    delete manifest.exports[key];
  }
  for (const target of [{ import: targets.types }, [targets.types], "../other.d.ts", "./dist/missing.d.ts"]) {
    manifest.exports["."] = { ...targets, types: target };
    assert.throws(render, /target|missing|unsupported/);
  }
  manifest.exports["."] = targets;
  remove(targets.types);
  link(targets.types);
  assert.throws(render, /regular file/);
});

const spellings = (stem, suffix) => [
  "/" + stem + suffix, "//" + stem + suffix, "x/" + stem + suffix, "./dist/../" + stem + suffix,
  "./dist//index" + suffix, "dist/index" + suffix,
];

test("refuses an export target that is not a clean package-relative path", () => {
  const { entry, manifest, render } = fixture();
  const targets = entry(".", "export {};");
  for (const [condition, suffix] of [["types", ".d.ts"], ["default", ".js"]]) {
    for (const spelling of spellings("dist/index", suffix)) {
      manifest.exports["."] = { ...targets, [condition]: spelling };
      assert.throws(render, { message: `missing or unsupported . target: ${spelling}` }, spelling);
    }
  }
});

test("refuses a main or types field that is not a clean package-relative path", () => {
  const { entry, manifest, render } = fixture();
  entry(".", "export {};");
  const valid = { main: manifest.main, types: manifest.types };
  for (const [field, suffix] of [["main", ".js"], ["types", ".d.ts"]]) {
    for (const spelling of spellings("dist/index", suffix)) {
      manifest[field] = spelling;
      assert.throws(render, { message: "missing target " + spelling }, field + " " + spelling);
    }
    manifest[field] = valid[field];
  }
  assert.ok(render().has("index.txt"));
});

test("refuses a target with a backslash even when a file of that name exists", () => {
  const { entry, manifest, render, write } = fixture();
  const targets = entry(".", "export {};");
  write("dist/a\\b.d.ts", "export {};");
  write("dist/a\\b.js", "export {};");
  for (const [condition, suffix] of [["types", ".d.ts"], ["default", ".js"]]) {
    const spelling = "./dist/a\\b" + suffix;
    manifest.exports["."] = { ...targets, [condition]: spelling };
    assert.throws(render, { message: `missing or unsupported . target: ${spelling}` }, spelling);
  }
  manifest.exports["."] = targets;
  const valid = { main: manifest.main, types: manifest.types };
  for (const [field, suffix] of [["main", ".js"], ["types", ".d.ts"]]) {
    manifest[field] = "./dist/a\\b" + suffix;
    assert.throws(render, { message: "missing target " + manifest[field] }, field);
    manifest[field] = valid[field];
  }
});

test("refuses a workspace source with an empty segment", () => {
  const { entries, entry, manifest, render } = fixture();
  const targets = entry(".", "export {};");
  entries.set("/ws/src/index.ts", { file: "export {};" });
  assert.ok(render({ workspace: true }).has("index.txt"));
  manifest.exports["."] = { ...targets, "@pavia/source": "./src//index.ts" };
  assert.throws(() => render({ workspace: true }), { message: "unsupported conditions for ." });
});

test("merged global interface members keep the same order whatever the directory order", () => {
  const { entry, render, write } = fixture();
  write("dist/a.d.ts", "interface Shared { a: string }");
  write("dist/b.d.ts", "interface Shared { b: number }");
  entry(".", "export type Box = Shared;");
  const sorted = render();
  assert.deepEqual(render({ reverse: true }), sorted);
  assert.match(sorted.get("index.txt"), /a: string;[\s\S]*b: number;/);
});

test("overloads from separate script files keep the same order whatever the directory order", () => {
  const { entry, render, write } = fixture();
  write("dist/a.d.ts", "declare function pick(x: string): string;");
  write("dist/b.d.ts", "declare function pick(x: number): number;");
  entry(".", "export type Picker = typeof pick;");
  const sorted = render();
  assert.deepEqual(render({ reverse: true }), sorted);
  assert.match(sorted.get("index.txt"), /string\): string[\s\S]*number\): number/);
});

test("refuses an export key with an upper-case letter that could collide on another file system", () => {
  const { entry, render } = fixture();
  entry(".", "export {};");
  entry("./Index", "export type A = string;");
  assert.throws(render, { message: "unsupported entry ./Index" });
});

test("refuses an export key that differs from another only in case", () => {
  const { entry, render } = fixture();
  entry(".", "export {};");
  entry("./wire", "export type A = string;");
  entry("./Wire", "export type B = string;");
  assert.throws(render, { message: "unsupported entry ./Wire" });
});

test("a link and the file limit report the same error whatever the directory order", () => {
  const { entry, render, write, link } = fixture();
  entry(".", "export {};");
  link("dist/a-link.d.ts");
  for (let i = 0; i < 260; i++) write("dist/f" + i + ".map", "");
  const message = "expected a regular file: /pkg/dist/a-link.d.ts";
  assert.throws(render, { message });
  assert.throws(() => render({ reverse: true }), { message });
});

test("accepts a nested target under dist", () => {
  const { entry, render } = fixture();
  entry(".", "export {};");
  entry("./generated", "export type Kind = string;");
  const files = render().get("files.txt");
  assert.match(files, /^dist\/generated\/index\.d\.ts \.\/generated$/m);
});

test("bounds file count and total input before reading files", async () => {
  const { MAX_BYTES, MAX_FILES } = await import("./typescript-api.mjs");
  assert.equal(MAX_FILES, 256);
  assert.equal(MAX_BYTES, 8 * 1024 * 1024);
  const { entries, entry, write, render, remove, manifest } = fixture();
  const declaration = "export {};";
  entry(".", declaration);
  const remaining = MAX_BYTES - JSON.stringify(manifest).length - 2 * declaration.length;
  const padding = MAX_FILES - 1 - [...entries.keys()].filter((path) => path.startsWith("/pkg/dist/")).length;
  for (let i = 0; i < padding - 1; i++) write("dist/" + i + ".map", "");
  write("dist/last.map", " ".repeat(remaining));
  assert.ok(render().has("index.txt"));
  write("dist/extra.map", "");
  assert.throws(render, { message: `package exceeds ${MAX_FILES} files` });
  remove("dist/extra.map");
  write("dist/0.map", "x");
  assert.throws(render, { message: `package exceeds ${MAX_BYTES / (1024 * 1024)} MiB` });
});

test("an explicit alias keeps the type-only edge of a star re-export", () => {
  const { entry, write, render } = fixture();
  write("dist/item.d.ts", "export declare class Item {}");
  write("dist/barrel.d.ts", 'export type * from "./item.js";');
  entry(".", 'export { Item as Public } from "./barrel.js";');
  assert.match(render().get("index.txt"), /type Public/);
});

test("an unresolved runtime re-export cannot satisfy the name check", () => {
  const { entry, write, render } = fixture();
  entry(".", "export declare const live: number;", 'export { live } from "./other.js";');
  assert.throws(render, /other.js/);
  write("dist/other.js", "export const unrelated = 3;");
  assert.throws(render, /live/);
});

test("a shared variable statement does not expose an unrelated sibling", () => {
  const { entry, render } = fixture();
  entry(".", "declare const live: number, secret: string; export { live };", "export const live = 2;");
  const text = render().get("index.txt");
  assert.match(text, /const live: number/);
  assert.doesNotMatch(text, /secret/);
});

function project(t, { stubCompiler = false, stubBin = "./bin/tsc.js" } = {}) {
  const { entry, manifest, materialize } = fixture();
  entry(".", "export interface Message { body: string }");
  manifest.scripts = { build: "tsc -p tsconfig.json" };
  const root = materialize(t);
  function write(file, value) {
    mkdirSync(dirname(join(root, file)), { recursive: true });
    writeFileSync(join(root, file), value);
  }
  const ts = join(root, "clients/typescript");
  const client = join(ts, "packages/client");
  const saved = join(root, "docs/typescript-api");
  mkdirSync(client, { recursive: true });
  for (const name of ["dist", "src", "package.json"]) {
    cpSync(join(root, name), join(client, name), { recursive: true });
  }
  for (const name of ["tsconfig.base.json", "packages/client/tsconfig.json",
    "typescript-api.mjs", "check-typescript-api.mjs"]) {
    copyFileSync(join(import.meta.dirname, name), join(ts, name));
  }
  mkdirSync(join(ts, "node_modules/@typescript"), { recursive: true });
  if (stubCompiler) {
    const bin = stubBin ? { tsc: stubBin } : undefined;
    write("clients/typescript/node_modules/@typescript/native/package.json", JSON.stringify({
      name: "@typescript/native", exports: { "./package.json": "./package.json" }, bin,
    }));
    write("clients/typescript/node_modules/@typescript/native/bin/tsc.js", 'console.log("Version 7.0.1");\n');
  } else link(join(import.meta.dirname, "node_modules/@typescript/native"), join(ts, "node_modules/@typescript/native"));
  link(join(import.meta.dirname, "node_modules/typescript"), join(ts, "node_modules/typescript"));
  const update = { PAVIA_UPDATE_PUBLIC_API: "1" };
  function run(args = [], overrides = {}) {
    const env = { ...process.env };
    for (const key of ["PAVIA_UPDATE_PUBLIC_API", "CI", "GITHUB_ACTIONS"]) delete env[key];
    const result = spawnSync(process.execPath, ["check-typescript-api.mjs", ...args], {
      cwd: ts, env: { ...env, ...overrides }, encoding: "utf8",
    });
    assert.ifError(result.error);
    return { status: result.status, text: result.stdout + result.stderr };
  }
  function pass(args, env) {
    const { status, text } = run(args, env);
    assert.equal(status, 0, text);
    return text;
  }
  function fail(args, pattern, env) {
    const { status, text } = run(args, env);
    assert.equal(status, 1, text);
    assert.match(text, pattern);
    return text;
  }
  return { root, client, saved, write, pass, fail, update };
}

test("the CLI still checks arguments when import.meta.main is unavailable", (t) => {
  const { root, fail } = project(t);
  const cli = join(root, "clients/typescript/check-typescript-api.mjs");
  writeFileSync(cli, "delete import.meta.main;\n" + readFileSync(cli, "utf8"));
  fail(["--unknown"], /usage: node check-typescript-api/);
});

test("the CLI refuses a client build script it does not run itself", (t) => {
  const { client, fail } = project(t);
  const path = join(client, "package.json");
  const manifest = JSON.parse(readFileSync(path, "utf8"));
  manifest.scripts.build = "tsc -p tsconfig.json --noEmit";
  writeFileSync(path, JSON.stringify(manifest));
  fail([], /unsupported client build script: tsc -p tsconfig\.json --noEmit/);
});

test("the CLI names a compiler package that has no tsc entry", (t) => {
  const { fail } = project(t, { stubCompiler: true, stubBin: null });
  fail(["--built", "--print"], /@typescript\/native.*bin\.tsc/);
});

test("the CLI checks both compiler versions before rendering", (t) => {
  const { fail } = project(t, { stubCompiler: true });
  fail(["--built", "--print"], /expected tsc 7\.0\.2 and TypeScript API 6\.0\.3, got tsc 7\.0\.1/);
});

for (const rollbackFails of [false, true]) {
  const outcome = rollbackFails ? "keeps the backup after a failed rollback" : "restores the reviewed files";
  test("a failed listing install " + outcome, async (t) => {
    const { root, saved } = project(t);
    const cli = join(root, "clients/typescript/check-typescript-api.mjs");
    const { refresh } = await import(pathToFileURL(cli).href);
    mkdirSync(saved, { recursive: true });
    writeFileSync(join(saved, "index.txt"), "reviewed");
    function rename(from, to) {
      if (basename(from) === "next") throw new Error("install failed");
      if (rollbackFails && basename(from) === "previous") throw new Error("rollback failed");
      renameSync(from, to);
    }
    const output = new Map([["index.txt", "replacement"]]);
    assert.throws(() => refresh(output, rename), rollbackFails ? /rollback failed/ : /install failed/);
    const docs = dirname(saved);
    const folders = readdirSync(docs);
    assert.equal(folders.length, 1);
    if (rollbackFails) assert.match(folders[0], /^\.typescript-api-/);
    else assert.equal(folders[0], "typescript-api");
    const original = rollbackFails ? join(docs, folders[0], "previous") : saved;
    assert.equal(readFileSync(join(original, "index.txt"), "utf8"), "reviewed");
  });
}

test("the overlong-name error code is the platform's own", () => {
  assert.equal(overlongNameCode("linux"), "ENAMETOOLONG");
  assert.equal(overlongNameCode("darwin"), "ENAMETOOLONG");
  assert.equal(overlongNameCode("win32"), "ENOENT");
});

test("a failed listing write leaves no staging directory or changes to reviewed files", (t) => {
  const { client, saved, pass, fail, update } = project(t);
  pass([], update);
  const docs = dirname(saved);
  const before = readdirSync(docs);
  const reviewed = () => readdirSync(saved).map((name) => [name, readFileSync(join(saved, name), "utf8")]);
  const original = reviewed();
  const path = join(client, "package.json");
  const manifest = JSON.parse(readFileSync(path, "utf8"));
  manifest.exports["./" + "x".repeat(256)] = manifest.exports["."];
  writeFileSync(path, JSON.stringify(manifest));
  fail([], new RegExp(overlongNameCode(process.platform) + ".*next[\\\\/]x{256}\\.txt"), update);
  assert.deepEqual(readdirSync(docs), before);
  assert.deepEqual(reviewed(), original);
});

test("clean refresh ignores stale dist, compares clean builds and preserves the baseline on failure", (t) => {
  const { client, saved, pass, fail, update } = project(t);
  const source = join(client, "src/stale.ts");
  const inventory = join(saved, "files.txt");
  writeFileSync(source, "export type Old = string;");
  pass([], update);
  assert.match(readFileSync(inventory, "utf8"), /stale.d.ts/);
  rmSync(source);
  writeFileSync(join(client, "dist/stale.d.ts"), "export type Old = string;");
  assert.match(fail([], /files.txt/), /-dist\/stale.d.ts/);
  pass([], update);
  pass();
  const before = readFileSync(inventory, "utf8");
  assert.doesNotMatch(before, /stale.d.ts/);
  writeFileSync(join(client, "src/index.ts"), "export type Broken = Missing;");
  fail([], /build failed/, update);
  assert.equal(readFileSync(inventory, "utf8"), before);
});

test("compares the complete reviewed set, rejects links and validates workspace sources separately", (t) => {
  const { saved, root, client, pass, fail, update } = project(t);
  const index = join(saved, "index.txt");
  const built = ["--built"];
  fail(built, /missing.*index.txt/);
  pass([], update);
  pass(built);
  const before = readFileSync(index);
  writeFileSync(index, "");
  fail(built, /empty.*index.txt/);
  writeFileSync(index, before);
  const extra = join(saved, "extra.txt");
  writeFileSync(extra, "unrelated\n");
  fail(built, /unexpected.*extra.txt/);
  fail([], /unexpected.*extra.txt/, update);
  rmSync(extra);
  rmSync(index);
  mkdirSync(join(root, "link-target"));
  link(join(root, "link-target"), index);
  fail([], /index.txt/, update);
  rmSync(index, { recursive: true });
  writeFileSync(index, before);
  rmSync(join(client, "src/index.ts"));
  fail(built, /src[\\/]index.ts/);
  pass(["--packed", root]);
  rmSync(join(root, "dist/index.js"));
  fail(["--packed", root], /index.js/);
});

test("refresh refuses a reviewed listing that is a link to a regular file", {
  skip: process.platform === "win32",
}, (t) => {
  const { saved, fail, pass, update } = project(t);
  const index = join(saved, "index.txt");
  pass([], update);
  const before = readFileSync(index);
  rmSync(index);
  symlinkSync(outside(t, "index.txt", before), index, "file");
  fail([], /index.txt/, update);
});

test("only a default local build can refresh", (t) => {
  const { root, pass, fail, update } = project(t);
  for (const key of ["CI", "GITHUB_ACTIONS"]) fail([], /CI/, { ...update, [key]: "" });
  for (const args of [["--built"], ["--packed", root], ["--print"]]) fail(args, /refresh/, update);
  for (const args of [["--packed"], ["--built", "--packed", root], ["--unknown"]]) fail(args, /usage/);
  fail([], /must be 1/, { PAVIA_UPDATE_PUBLIC_API: "0" });
  const text = pass(["--packed", root, "--print"]);
  assert.match(text, /=== files.txt ===[\s\S]*=== index.txt ===/);
  assert.equal(text, pass(["--built", "--print"]));
});

test("names both pinned compilers on a version mismatch", async () => {
  const { verifyVersions } = await import("./check-typescript-api.mjs");
  for (const versions of [["7.0.1", "6.0.3"], ["7.0.2", "6.0.2"]]) {
    assert.throws(() => verifyVersions(...versions), /tsc 7\.0\.2.*TypeScript API 6\.0\.3/);
  }
});

test("a packed type-only change fails with a readable diff while the JS import still works", async (t) => {
  const { root, client, write, pass, fail, update } = project(t);
  const message = "export interface Message { body: string }";
  writeFileSync(join(client, "src/index.ts"), message + "\nexport const size = 2;");
  pass([], update);
  const declaration = message + "\nexport declare const size = 2;";
  write("dist/index.d.ts", declaration);
  write("dist/index.js", "export const size = 2;");
  pass(["--packed", root]);
  write("dist/index.d.ts", declaration.replace("body: string", "body: number"));
  const runtime = await import(pathToFileURL(join(root, "dist/index.js")).href);
  assert.equal(runtime.size, 2);
  const diff = fail(["--packed", root], /index\.txt/);
  assert.match(diff, /- +body: string;/);
  assert.match(diff, /\+ +body: number;/);
  assert.match(diff, /docs\/design\/public-api\.md/);
});

test("refresh refuses to write through a linked docs directory", (t) => {
  const { root, fail, update } = project(t);
  mkdirSync(join(root, "elsewhere"));
  link(join(root, "elsewhere"), join(root, "docs"));
  fail([], /unexpected link.*docs/, update);
  assert.deepEqual(readdirSync(join(root, "elsewhere")), []);
});

const numbered = (count) => Array.from({ length: count }, (_, i) => "line" + (i + 1)).join("\n") + "\n";
const replaceLine = (text, number, value) => text.replace("line" + number + "\n", value + "\n");

test("a unified diff of equal texts is empty", async () => {
  const { unifiedDiff } = await import("./check-typescript-api.mjs");
  assert.equal(unifiedDiff("a\nb\n", "a\nb\n", { from: "x", to: "y" }), "");
  assert.equal(unifiedDiff("", "", { from: "x", to: "y" }), "");
});

test("a unified diff shows one changed line with three lines of context", async () => {
  const { unifiedDiff } = await import("./check-typescript-api.mjs");
  const before = numbered(20);
  assert.equal(unifiedDiff(before, replaceLine(before, 10, "changed"), { from: "old", to: "new" }), [
    "--- old", "+++ new", "@@ -7,7 +7,7 @@",
    " line7", " line8", " line9", "-line10", "+changed", " line11", " line12", " line13", "",
  ].join("\n"));
});

test("a unified diff shows an insertion at the start and a deletion at the end", async () => {
  const { unifiedDiff } = await import("./check-typescript-api.mjs");
  assert.equal(unifiedDiff("a\nb\nc\n", "z\na\nb\nc\n", { from: "old", to: "new" }), [
    "--- old", "+++ new", "@@ -1,3 +1,4 @@", "+z", " a", " b", " c", "",
  ].join("\n"));
  assert.equal(unifiedDiff("a\nb\nc\nd\n", "a\nb\nc\n", { from: "old", to: "new" }), [
    "--- old", "+++ new", "@@ -1,4 +1,3 @@", " a", " b", " c", "-d", "",
  ].join("\n"));
});

test("a unified diff keeps distant changes in separate hunks and joins near ones", async () => {
  const { unifiedDiff } = await import("./check-typescript-api.mjs");
  const before = numbered(30);
  const far = replaceLine(replaceLine(before, 2, "first"), 28, "second");
  const hunks = unifiedDiff(before, far, { from: "old", to: "new" }).split("\n").filter((line) => line.startsWith("@@"));
  assert.deepEqual(hunks, ["@@ -1,5 +1,5 @@", "@@ -25,6 +25,6 @@"]);
  const near = replaceLine(replaceLine(before, 5, "first"), 10, "second");
  const joined = unifiedDiff(before, near, { from: "old", to: "new" }).split("\n").filter((line) => line.startsWith("@@"));
  assert.deepEqual(joined, ["@@ -2,12 +2,12 @@"]);
});

test("a unified diff of a middle over the cell limit lists every old line, then every new line", async () => {
  const { unifiedDiff, MAX_DIFF_CELLS } = await import("./check-typescript-api.mjs");
  assert.equal(MAX_DIFF_CELLS, 4_000_000);
  const swap = ["a\nb\nc\nd\n", "a\nc\nb\nd\n", { from: "old", to: "new" }];
  assert.equal(unifiedDiff(...swap), [
    "--- old", "+++ new", "@@ -1,4 +1,4 @@", " a", "-b", " c", "+b", " d", "",
  ].join("\n"));
  assert.equal(unifiedDiff(swap[0], swap[1], { ...swap[2], maxCells: 4 }), [
    "--- old", "+++ new", "@@ -1,4 +1,4 @@", " a", "-b", "-c", "+c", "+b", " d", "",
  ].join("\n"));
});

test("a unified diff gives the same output on every call", async () => {
  const { unifiedDiff } = await import("./check-typescript-api.mjs");
  const before = numbered(40);
  const after = replaceLine(replaceLine(before, 3, "x"), 30, "y");
  const first = unifiedDiff(before, after, { from: "old", to: "new" });
  assert.notEqual(first, "");
  assert.equal(unifiedDiff(before, after, { from: "old", to: "new" }), first);
});

const NO_NEWLINE = "\\ No newline at end of file";

test("a unified diff marks the old side that lacks its final newline", async () => {
  const { unifiedDiff } = await import("./check-typescript-api.mjs");
  assert.equal(unifiedDiff("a\nb", "a\nb\n", { from: "old", to: "new" }), [
    "--- old", "+++ new", "@@ -1,2 +1,2 @@", " a", "-b", NO_NEWLINE, "+b", "",
  ].join("\n"));
});

test("a unified diff marks the new side that lacks its final newline", async () => {
  const { unifiedDiff } = await import("./check-typescript-api.mjs");
  assert.equal(unifiedDiff("a\nb\n", "a\nb", { from: "old", to: "new" }), [
    "--- old", "+++ new", "@@ -1,2 +1,2 @@", " a", "-b", "+b", NO_NEWLINE, "",
  ].join("\n"));
});

test("a unified diff marks both sides when neither ends with a newline", async () => {
  const { unifiedDiff } = await import("./check-typescript-api.mjs");
  assert.equal(unifiedDiff("a\nb", "a\nc", { from: "old", to: "new" }), [
    "--- old", "+++ new", "@@ -1,2 +1,2 @@", " a", "-b", NO_NEWLINE, "+c", NO_NEWLINE, "",
  ].join("\n"));
});

test("a unified diff marks an unchanged last line that lacks its newline", async () => {
  const { unifiedDiff } = await import("./check-typescript-api.mjs");
  assert.equal(unifiedDiff("a\nb", "z\na\nb", { from: "old", to: "new" }), [
    "--- old", "+++ new", "@@ -1,2 +1,3 @@", "+z", " a", " b", NO_NEWLINE, "",
  ].join("\n"));
});

test("a unified diff keeps a carriage return at the end of a line", async () => {
  const { unifiedDiff } = await import("./check-typescript-api.mjs");
  assert.equal(unifiedDiff("a\r\nb\n", "a\nb\n", { from: "old", to: "new" }), [
    "--- old", "+++ new", "@@ -1,2 +1,2 @@", "-a\r", "+a", " b", "",
  ].join("\n"));
});
