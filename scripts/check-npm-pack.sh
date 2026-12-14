#!/usr/bin/env bash
set -euo pipefail

usage() {
  cat >&2 <<'EOF'
usage: scripts/check-npm-pack.sh <package-directory> <version>

Check the contents and version of the client package.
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
cd -- "$1" || fail "cannot enter $1"
report=$(mktemp)
trap 'rm -f "$report"' EXIT
npm pack --dry-run --json > "$report"

node --input-type=module - "$report" "$2" <<'JS'
import { readFileSync } from "node:fs";

const [, , report, version] = process.argv;
const manifest = JSON.parse(readFileSync("package.json", "utf8"));
const [pack] = JSON.parse(readFileSync(report, "utf8"));
const files = new Set(pack.files.map(({ path }) => path));

function problem(message) {
  console.error(`check-npm-pack: ${message}`);
  process.exitCode = 1;
}

if (manifest.private) problem("package is private");
if (manifest.publishConfig?.access !== "public") problem("publishConfig.access must be public");
if (manifest.publishConfig?.provenance !== true) problem("publishConfig.provenance must be true");
if (pack.version !== version) problem(`package version is ${pack.version}, expected ${version}`);

for (const path of files) {
  if (path.startsWith("src/") || path.startsWith("test/")) problem(`unexpected packed file ${path}`);
}
for (const path of ["LICENSE-MIT", "LICENSE-APACHE", "NOTICE", "dist/session.js"]) {
  if (!files.has(path)) problem(`missing packed file ${path}`);
}

if (files.has("dist/session.js")) {
  const session = readFileSync("dist/session.js", "utf8");
  const object = /^export const CLIENT_INFO\s*=\s*\{([^{}]*)\}/m.exec(session);
  const builtVersion = /(?:^|,)\s*version\s*:\s*"([^"]*)"/.exec(object?.[1] ?? "")?.[1];
  if (builtVersion !== version) problem(`dist/session.js CLIENT_INFO must have version ${version}`);
}

if (!process.exitCode) console.log("check-npm-pack: ok");
JS
