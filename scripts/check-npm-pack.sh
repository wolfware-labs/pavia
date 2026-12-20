#!/usr/bin/env bash
set -euo pipefail

usage() {
  cat >&2 <<'EOF'
usage: scripts/check-npm-pack.sh <tarball> <version>

Check the packed client metadata, files, types and runtime imports.
EOF
}

fail() {
  echo "check-npm-pack: $*" >&2
  exit 1
}

case "${1:-}" in
  -h | --help) usage; exit 0 ;;
esac
[ "$#" -eq 2 ] || { usage; exit 2; }

[ -n "$2" ] || { usage; exit 2; }
tarball=$1
[ -f "$tarball" ] || fail "$tarball is not a tarball"
work=$(mktemp -d)
trap 'rm -rf "$work"' EXIT
tar -tzf "$tarball" >"$work/files" || fail "cannot list $tarball"
tar -xOzf "$tarball" package/package.json >"$work/package.json" || fail "cannot read packed package.json"
if grep -Fxq 'package/dist/session.js' "$work/files"; then
  tar -xOzf "$tarball" package/dist/session.js >"$work/session.js" || fail "cannot read packed dist/session.js"
fi

node --input-type=module - "$work" "$2" <<'JS'
import { readFileSync } from "node:fs";
import { join } from "node:path";

const [, , work, version] = process.argv;
const read = (name) => readFileSync(join(work, name), "utf8");
const manifest = JSON.parse(read("package.json"));
const files = new Set(read("files").trimEnd().split("\n").map((name) => name.replace(/^package\//, "")));

function problem(message) {
  console.error(`check-npm-pack: ${message}`);
  process.exitCode = 1;
}

for (const field of ["homepage", "author"]) {
  if (typeof manifest[field] !== "string" || !manifest[field].trim()) problem(`${field} must be set`);
}
if (manifest.private) problem("package is private");
if (manifest.publishConfig?.access !== "public") problem("publishConfig.access must be public");
if (manifest.publishConfig?.provenance !== true) problem("publishConfig.provenance must be true");
if (manifest.version !== version) problem(`package version is ${manifest.version}, expected ${version}`);

for (const path of files) {
  if (path.startsWith("src/") || path.startsWith("test/")) problem(`unexpected packed file ${path}`);
}
for (const path of ["LICENSE-MIT", "LICENSE-APACHE", "NOTICE", "dist/session.js"]) {
  if (!files.has(path)) problem(`missing packed file ${path}`);
}

const entries = [".", "./generated", "./wire"];
for (const key of Object.keys(manifest.exports ?? {})) {
  if (!entries.includes(key)) problem(`unexpected exports[${key}]`);
}
for (const key of entries) {
  const index = key.slice(1) + "/index";
  const types = `./dist${index}.d.ts`;
  const runtime = `./dist${index}.js`;
  const expected = { "@pavia/source": `./src${index}.ts`, types, default: runtime };
  if (JSON.stringify(manifest.exports?.[key]) !== JSON.stringify(expected)) {
    problem(`exports[${key}] must be ${JSON.stringify(expected)}`);
  }
  for (const target of [types, runtime]) {
    if (!files.has(target.slice(2))) problem(`missing packed file ${target.slice(2)}`);
  }
}

if (files.has("dist/session.js")) {
  const session = read("session.js");
  const object = /^export const CLIENT_INFO\s*=\s*\{([^{}]*)\}/m.exec(session);
  const builtVersion = /(?:^|,)\s*version\s*:\s*"([^"]*)"/.exec(object?.[1] ?? "")?.[1];
  if (builtVersion !== version) problem(`dist/session.js CLIENT_INFO must have version ${version}`);
}
JS

tsc=$(realpath "$(dirname "$0")/../clients/typescript")/node_modules/.bin/tsc
[ -x "$tsc" ] || fail "$tsc is missing: run pnpm install in clients/typescript"
tarball=$(realpath "$tarball")
mkdir "$work/consumer"
cd "$work/consumer"
printf '%s\n' '{"private":true}' >package.json
npm install --offline --ignore-scripts --no-audit --no-fund "$tarball" || fail "cannot install $tarball"
cat >consumer.mts <<'TS'
import { connect, type ConnectOptions } from "@pavia/client";
import { Handlers, type CallSignature } from "@pavia/client/generated";
import { decodeFrame, type Frame } from "@pavia/client/wire";

export type ClientTypes = [ConnectOptions, CallSignature, Frame];
for (const [name, value] of Object.entries({ connect, Handlers, decodeFrame })) {
  if (typeof value !== "function") throw new Error(`missing ${name}`);
}
TS
"$tsc" --strict --module NodeNext --target ES2022 consumer.mts || fail "packed client does not typecheck"
node consumer.mjs || fail "cannot import the packed client"
cat >consumer.cjs <<'JS'
require("@pavia/client");
require("@pavia/client/generated");
require("@pavia/client/wire");
JS
node consumer.cjs || fail "cannot require the packed client"
echo "check-npm-pack: ok"
