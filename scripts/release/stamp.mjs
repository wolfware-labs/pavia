import { execFileSync } from "node:child_process";
import { readFileSync, writeFileSync } from "node:fs";

import { commandLine, usageError } from "./cli.mjs";

export const VERSION = /^\d+\.\d+\.\d+(-[0-9A-Za-z-]+(\.[0-9A-Za-z-]+)*)?$/;

const PLACEHOLDER = "0.0.0";
const PIN_PLACEHOLDER = `=${PLACEHOLDER}`;
const METADATA_MAX_BYTES = 64 * 1024 * 1024;

export const CARGO = "Cargo.toml";
export const PACKAGE = "clients/typescript/packages/client/package.json";
export const SESSION = "clients/typescript/packages/client/src/session.ts";

export class StampError extends Error {
  name = "StampError";
}

function read(path) {
  try {
    return readFileSync(path, "utf8");
  } catch (error) {
    if (error.code === "ENOENT") {
      throw new StampError(`${path} is missing`);
    }
    throw error;
  }
}

function expectPlaceholder(path, what, found, placeholder = PLACEHOLDER) {
  if (found !== placeholder) {
    throw new StampError(`${path}: ${what} is ${found}, not ${placeholder}; a stamped tree is not stamped again`);
  }
}

function sectionRange(lines, header) {
  const starts = lines.flatMap((line, index) => (line.trim() === header ? [index] : []));
  if (starts.length !== 1) {
    throw new StampError(`${CARGO}: expected one ${header} section, found ${starts.length}`);
  }
  const start = starts[0] + 1;
  const length = lines.slice(start).findIndex((line) => line.startsWith("["));
  return [start, length === -1 ? lines.length : start + length];
}

export function workspaceMembers(cwd) {
  let output;
  try {
    output = execFileSync("cargo", ["metadata", "--no-deps", "--format-version", "1"], {
      cwd,
      encoding: "utf8",
      maxBuffer: METADATA_MAX_BYTES,
      stdio: ["ignore", "pipe", "pipe"],
    });
  } catch (error) {
    throw new StampError(`cargo metadata failed:\n${error.stderr ?? error.message}`, { cause: error });
  }
  return JSON.parse(output).packages.map((p) => ({ name: p.name, publishable: p.publish === null || p.publish.length > 0 }));
}

export function stampCargo(text, version, listMembers) {
  const lines = text.split("\n");

  const [packageStart, packageEnd] = sectionRange(lines, "[workspace.package]");
  const versionLines = [];
  for (let index = packageStart; index < packageEnd; index += 1) {
    const match = /^(version\s*=\s*")([^"]*)(".*)$/.exec(lines[index]);
    if (match) {
      versionLines.push({ index, match });
    }
  }
  if (versionLines.length !== 1) {
    throw new StampError(`${CARGO}: expected one [workspace.package] version, found ${versionLines.length}`);
  }
  const [{ index: versionIndex, match: versionMatch }] = versionLines;
  expectPlaceholder(CARGO, "the [workspace.package] version", versionMatch[2]);

  const members = listMembers();
  const [depsStart, depsEnd] = sectionRange(lines, "[workspace.dependencies]");
  const names = new Set(members.map((member) => member.name));
  const pins = new Map();
  for (let index = depsStart; index < depsEnd; index += 1) {
    const match = /^([A-Za-z0-9_-]+)(\s*=\s*\{[^\n]*?(?<![-\w])version\s*=\s*")([^"]*)(")/.exec(lines[index]);
    if (match && names.has(match[1])) {
      pins.set(match[1], { index, match });
    }
  }
  for (const member of members.filter((m) => m.publishable)) {
    if (!pins.has(member.name)) {
      throw new StampError(`${CARGO}: no pin of ${member.name} with a version in [workspace.dependencies]`);
    }
  }
  for (const [name, { match }] of pins) {
    expectPlaceholder(CARGO, `the pin of ${name}`, match[3], PIN_PLACEHOLDER);
  }

  lines[versionIndex] = `${versionMatch[1]}${version}${versionMatch[3]}`;
  for (const { index, match } of pins.values()) {
    lines[index] = lines[index].replace(match[0], `${match[1]}${match[2]}=${version}${match[4]}`);
  }
  return lines.join("\n");
}

export function stampPackage(text, version) {
  const found = [...text.matchAll(/"version"\s*:\s*"([^"]*)"/g)];
  if (found.length !== 1) {
    throw new StampError(`${PACKAGE}: expected one "version" field, found ${found.length}`);
  }
  expectPlaceholder(PACKAGE, 'the "version" field', found[0][1]);
  if (JSON.parse(text).version !== PLACEHOLDER) {
    throw new StampError(`${PACKAGE}: the "version" field is not at the top level`);
  }
  return text.replace(/("version"\s*:\s*")[^"]*(")/, `$1${version}$2`);
}

export function stampSession(text, version) {
  const pattern = /(CLIENT_INFO[^\n=]*=\s*\{\s*name:\s*"pavia-ts",\s*version:\s*")([^"]*)(")/g;
  const found = [...text.matchAll(pattern)];
  if (found.length !== 1) {
    throw new StampError(`${SESSION}: expected one CLIENT_INFO with a version, found ${found.length}`);
  }
  expectPlaceholder(SESSION, "the version of CLIENT_INFO", found[0][2]);
  return text.replace(pattern, `$1${version}$3`);
}

export function stamp(cwd, version) {
  const changes = [
    [CARGO, (text) => stampCargo(text, version, () => workspaceMembers(cwd))],
    [PACKAGE, (text) => stampPackage(text, version)],
    [SESSION, (text) => stampSession(text, version)],
  ].map(([path, edit]) => [path, edit(read(`${cwd}/${path}`))]);
  for (const [path, text] of changes) {
    writeFileSync(`${cwd}/${path}`, text);
  }
  return changes.map(([path]) => path);
}

if (import.meta.main) {
  const usage = "stamp.mjs <version>";
  const { positionals } = commandLine(usage, {}, 1);
  const [version] = positionals;
  if (!VERSION.test(version)) {
    usageError(usage, `${JSON.stringify(version)} is not a version`);
  }
  try {
    const paths = stamp(process.cwd(), version);
    console.log(`stamped ${version}: ${paths.join(", ")}`);
  } catch (error) {
    if (!(error instanceof StampError)) {
      throw error;
    }
    console.error(`stamp: ${error.message}`);
    process.exit(1);
  }
}
