import { execFileSync, spawnSync } from "node:child_process";
import console from "node:console";
import {
  copyFileSync, lstatSync, mkdirSync, mkdtempSync, readFileSync, readdirSync, renameSync, rmSync, writeFileSync,
} from "node:fs";
import { createRequire } from "node:module";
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

function compilerEntry() {
  const manifest = createRequire(join(here, "package.json")).resolve("@typescript/native/package.json");
  const { bin } = JSON.parse(readFileSync(manifest, "utf8"));
  if (typeof bin?.tsc !== "string") throw new Error("@typescript/native has no bin.tsc entry in " + manifest);
  return resolve(dirname(manifest), bin.tsc);
}

function build(work, compiler) {
  const { scripts } = JSON.parse(readFileSync(join(client, "package.json"), "utf8"));
  if (scripts?.build !== "tsc -p tsconfig.json") throw new Error("unsupported client build script: " + scripts?.build);
  const args = [compiler, "-p", "tsconfig.json", "--outDir", join(work, "dist")];
  const result = spawnSync(process.execPath, args, { cwd: client, stdio: ["ignore", 2, 2] });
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

export const MAX_DIFF_CELLS = 4_000_000;
const DIFF_CONTEXT = 3;
const NO_NEWLINE = "\\ No newline at end of file";

function editScript(before, after, maxCells) {
  let head = 0;
  while (head < before.length && head < after.length && before[head] === after[head]) head++;
  let tail = 0;
  while (tail < before.length - head && tail < after.length - head &&
    before.at(-1 - tail) === after.at(-1 - tail)) tail++;
  const old = before.slice(head, before.length - tail);
  const next = after.slice(head, after.length - tail);
  const edits = before.slice(0, head).map((line) => [" ", line]);
  if ((old.length + 1) * (next.length + 1) > maxCells) {
    edits.push(...old.map((line) => ["-", line]), ...next.map((line) => ["+", line]));
  } else {
    const width = next.length + 1;
    const common = new Uint32Array((old.length + 1) * width);
    for (let i = old.length - 1; i >= 0; i--) {
      for (let j = next.length - 1; j >= 0; j--) {
        common[i * width + j] = old[i] === next[j]
          ? common[(i + 1) * width + j + 1] + 1
          : Math.max(common[(i + 1) * width + j], common[i * width + j + 1]);
      }
    }
    let i = 0;
    let j = 0;
    while (i < old.length || j < next.length) {
      if (i < old.length && j < next.length && old[i] === next[j]) {
        edits.push([" ", old[i]]);
        i++;
        j++;
      } else if (j === next.length || (i < old.length && common[(i + 1) * width + j] >= common[i * width + j + 1])) {
        edits.push(["-", old[i++]]);
      } else edits.push(["+", next[j++]]);
    }
  }
  edits.push(...before.slice(before.length - tail).map((line) => [" ", line]));
  return edits;
}

function splitLines(text) {
  return text.match(/[^\n]*\n|[^\n]+$/g) ?? [];
}

export function unifiedDiff(before, after, { from, to, maxCells = MAX_DIFF_CELLS }) {
  if (before === after) return "";
  const old = splitLines(before);
  const next = splitLines(after);
  const edits = editScript(old, next, maxCells);
  const changes = edits.flatMap(([kind], index) => kind === " " ? [] : [index]);
  const ranges = [];
  for (const index of changes) {
    const last = ranges.at(-1);
    if (last && index - last.end <= 2 * DIFF_CONTEXT + 1) last.end = index;
    else ranges.push({ start: index, end: index });
  }
  const lines = ["--- " + from, "+++ " + to];
  for (const range of ranges) {
    const start = Math.max(0, range.start - DIFF_CONTEXT);
    const hunk = edits.slice(start, range.end + DIFF_CONTEXT + 1);
    const skipped = edits.slice(0, start);
    const oldSkipped = skipped.filter(([kind]) => kind !== "+").length;
    const newSkipped = skipped.filter(([kind]) => kind !== "-").length;
    const oldCount = hunk.filter(([kind]) => kind !== "+").length;
    const newCount = hunk.filter(([kind]) => kind !== "-").length;
    const oldStart = oldCount ? oldSkipped + 1 : oldSkipped;
    const newStart = newCount ? newSkipped + 1 : newSkipped;
    lines.push(`@@ -${oldStart},${oldCount} +${newStart},${newCount} @@`);
    for (const [kind, line] of hunk) {
      lines.push(kind + line.replace(/\n$/, ""));
      if (!line.endsWith("\n")) lines.push(NO_NEWLINE);
    }
  }
  return lines.join("\n") + "\n";
}

function compare(output, saved) {
  let changed = false;
  for (const [name, text] of output) {
    const file = join(reviewed, name);
    if (!saved.has(name) || !lstatSync(file).size) {
      console.error("missing or empty listing " + name);
      changed = true;
      continue;
    }
    const diff = unifiedDiff(readFileSync(file, "utf8"), text, { from: "docs/typescript-api/" + name, to: "generated/" + name });
    if (diff) {
      console.error(diff);
      changed = true;
    }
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
  const compiler = compilerEntry();
  const version = execFileSync(process.execPath, [compiler, "--version"], { encoding: "utf8" });
  verifyVersions(version.trim().replace(/^Version /, ""), ts.version);
  const work = mkdtempSync(join(tmpdir(), "pavia-typescript-"));
  try {
    const output = listings(packed || (built ? client : build(work, compiler)), packed ? undefined : client);
    if (print) {
      for (const name of [...output.keys()].sort()) process.stdout.write("=== " + name + " ===\n" + output.get(name));
      return;
    }
    const saved = existing(output, update);
    if (update) refresh(output);
    else compare(output, saved);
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
