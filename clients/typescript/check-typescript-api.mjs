import { execFileSync, spawnSync } from "node:child_process";
import console from "node:console";
import {
  copyFileSync, lstatSync, mkdirSync, mkdtempSync, readFileSync, readdirSync, renameSync, rmSync, writeFileSync,
} from "node:fs";
import { tmpdir } from "node:os";
import { dirname, join, resolve } from "node:path";
import process from "node:process";
import { fileURLToPath } from "node:url";
import ts from "typescript";
import { listings } from "./typescript-api.mjs";

const here = import.meta.dirname;
const client = join(here, "packages/client");
const reviewed = resolve(here, "../../docs/typescript-api");
const guide = "docs/design/public-api.md";

export function verifyVersions(native, api) {
  if (native !== "7.0.2" || api !== "6.0.3") {
    throw new Error("expected tsc 7.0.2 and TypeScript API 6.0.3, got tsc " + native + " and TypeScript API " + api);
  }
}

function options(args) {
  const print = args.at(-1) === "--print";
  if (print) args.pop();
  const built = args.length === 1 && args[0] === "--built";
  const packed = args.length === 2 && args[0] === "--packed" && args[1] && !args[1].startsWith("-");
  if (args.length && !built && !packed) {
    throw new Error("usage: node check-typescript-api.mjs [--built | --packed DIR] [--print]");
  }
  const update = process.env.PAVIA_UPDATE_PUBLIC_API;
  if (update !== undefined) {
    if (update !== "1") throw new Error("PAVIA_UPDATE_PUBLIC_API must be 1 or unset");
    if ("CI" in process.env || "GITHUB_ACTIONS" in process.env) throw new Error("CI cannot refresh API listings");
    if (print || built || packed) throw new Error("only the default local build can refresh API listings");
  }
  return { print, built, packed: packed && resolve(args[1]), update };
}

function build(work) {
  const args = [
    "pnpm", "--filter", "@pavia/client", "--fail-if-no-match", "run", "build", "--outDir", join(work, "dist"),
  ];
  const result = spawnSync("corepack", args, { cwd: here, stdio: ["ignore", 2, 2] });
  if (result.error) throw result.error;
  if (result.status !== 0) throw new Error("client build failed");
  copyFileSync(join(client, "package.json"), join(work, "package.json"));
  return work;
}

function existing(output, update) {
  const saved = new Set();
  const docs = dirname(reviewed);
  if (lstatSync(docs, { throwIfNoEntry: false })?.isSymbolicLink()) throw new Error("unexpected link to " + docs);
  const info = lstatSync(reviewed, { throwIfNoEntry: false });
  if (!info) return saved;
  if (!info.isDirectory()) throw new Error("expected a directory at " + reviewed);
  for (const name of readdirSync(reviewed)) {
    const path = join(reviewed, name);
    if (!lstatSync(path).isFile()) throw new Error("expected a regular file at " + path);
    saved.add(name);
  }
  for (const name of saved) {
    if (output.has(name)) continue;
    const key = "./" + name.slice(0, -4);
    if (!update || !/^[\w-]+\.txt$/.test(name) || !saved.has("files.txt") ||
      !readFileSync(join(reviewed, name), "utf8").startsWith(key + "\nruntime") ||
      !readFileSync(join(reviewed, "files.txt"), "utf8").includes("\n" + key + " {")) {
      throw new Error("unexpected listing " + name);
    }
    console.error("removing listing " + name);
  }
  return saved;
}

function compare(output, saved, work) {
  let changed = false;
  for (const [name, text] of output) {
    const file = join(reviewed, name);
    if (!saved.has(name) || !lstatSync(file).size) {
      console.error("missing or empty listing " + name);
      changed = true;
      continue;
    }
    const next = join(work, name);
    writeFileSync(next, text);
    const result = spawnSync("diff", ["-u", file, next], { stdio: "inherit" });
    if (result.error) throw result.error;
    if (result.status === 1) changed = true;
    else if (result.status !== 0) throw new Error("diff failed for " + name);
  }
  if (changed) throw new Error("TypeScript API listings changed");
}

export function refresh(output, rename = renameSync) {
  const parent = dirname(reviewed);
  mkdirSync(parent, { recursive: true });
  const stage = mkdtempSync(join(parent, ".typescript-api-"));
  const next = join(stage, "next");
  const old = join(stage, "previous");
  let installed = false;
  try {
    mkdirSync(next);
    for (const [name, text] of output) writeFileSync(join(next, name), text);
    const replace = lstatSync(reviewed, { throwIfNoEntry: false });
    if (replace) rename(reviewed, old);
    try {
      rename(next, reviewed);
      installed = true;
    } catch (error) {
      if (replace) rename(old, reviewed);
      throw error;
    }
  } finally {
    if (installed || !lstatSync(old, { throwIfNoEntry: false })) rmSync(stage, { recursive: true, force: true });
  }
}

function main() {
  const { print, built, packed, update } = options(process.argv.slice(2));
  const version = execFileSync(join(here, "node_modules/.bin/tsc"), ["--version"], { encoding: "utf8" });
  verifyVersions(version.trim().replace(/^Version /, ""), ts.version);
  const work = mkdtempSync(join(tmpdir(), "pavia-typescript-"));
  try {
    const output = listings(packed || (built ? client : build(work)), packed ? undefined : client);
    if (print) {
      for (const name of [...output.keys()].sort()) process.stdout.write("=== " + name + " ===\n" + output.get(name));
      return;
    }
    const saved = existing(output, update);
    if (update) refresh(output);
    else compare(output, saved, work);
    console.log("check-typescript-api: " + output.size + " listings " + (update ? "updated" : "match"));
  } finally {
    rmSync(work, { recursive: true, force: true });
  }
}

if (import.meta.main ?? (process.argv[1] === fileURLToPath(import.meta.url))) {
  try {
    main();
  } catch (error) {
    console.error("check-typescript-api: " + error.message + "\nSee " + guide);
    process.exitCode = 1;
  }
}
