#!/usr/bin/env bash
set -euo pipefail

usage() {
  cat >&2 <<'EOF'
usage: scripts/test-check-npm-pack.sh

Run the client package checker against local fixtures.
EOF
}

fail() {
  echo "test-check-npm-pack: $*" >&2
  exit 1
}

case "${1:-}" in
  -h | --help) usage; exit 0 ;;
esac
[ "$#" -eq 0 ] || { usage; exit 2; }

checker=$(realpath "$(dirname "$0")")/check-npm-pack.sh
work=$(mktemp -d)
trap 'rm -rf "$work"' EXIT
template="$work/template"
mkdir -p "$template/dist/generated" "$template/dist/wire"
cat > "$template/package.json" <<'JSON'
{
  "name": "@pavia/client",
  "version": "0.1.0",
  "type": "module",
  "exports": {
    ".": {
      "@pavia/source": "./src/index.ts",
      "types": "./dist/index.d.ts",
      "default": "./dist/index.js"
    },
    "./generated": {
      "@pavia/source": "./src/generated/index.ts",
      "types": "./dist/generated/index.d.ts",
      "default": "./dist/generated/index.js"
    },
    "./wire": {
      "@pavia/source": "./src/wire/index.ts",
      "types": "./dist/wire/index.d.ts",
      "default": "./dist/wire/index.js"
    }
  },
  "homepage": "https://pavia.sh",
  "author": "Wolfware LLC",
  "files": ["dist", "LICENSE-MIT", "LICENSE-APACHE", "NOTICE"],
  "publishConfig": { "access": "public", "provenance": true }
}
JSON
printf '%s\n' 'export const CLIENT_INFO = { name: "pavia-ts", version: "0.1.0" };' > "$template/dist/session.js"
printf '%s\n' 'export function connect() {}' > "$template/dist/index.js"
printf '%s\n' 'export declare function connect(): void;' 'export interface ConnectOptions {}' > "$template/dist/index.d.ts"
printf '%s\n' 'export class Handlers {}' > "$template/dist/generated/index.js"
printf '%s\n' 'export declare class Handlers {}' 'export interface CallSignature {}' > "$template/dist/generated/index.d.ts"
printf '%s\n' 'export function decodeFrame() {}' > "$template/dist/wire/index.js"
printf '%s\n' 'export declare function decodeFrame(): void;' 'export interface Frame {}' > "$template/dist/wire/index.d.ts"
for name in LICENSE-MIT LICENSE-APACHE NOTICE; do
  echo fixture > "$template/$name"
done

expect() {
  local label=$1 expected=$2 detail=$3 actual=0
  tar -czf "$work/client.tgz" -C "$(dirname "$package")" package
  "$checker" "$work/client.tgz" 0.1.0 > "$work/output" 2>&1 || actual=$?
  if [[ $actual != "$expected" ]] || ! grep -Fq -- "$detail" "$work/output"; then
    echo "test-check-npm-pack: $label expected exit $expected and '$detail', got exit $actual" >&2
    cat "$work/output" >&2
    exit 1
  fi
  echo "test-check-npm-pack: ok: $label"
}

fixture() {
  mkdir -p "$work/$1"
  package="$work/$1/package"
  cp -R "$template" "$package"
}

manifest() {
  jq "$1" "$package/package.json" > "$work/manifest.json"
  mv "$work/manifest.json" "$package/package.json"
}

actual=0
"$checker" "$template" >"$work/output" 2>&1 || actual=$?
if [[ $actual != 2 ]] || ! grep -q '^usage:' "$work/output"; then
  fail "expected usage and exit 2 with one argument"
fi

fixture clean
expect "clean package" 0 "check-npm-pack: ok"

for dir in src test; do
  fixture "$dir"
  mkdir -p "$package/$dir"
  echo fixture >"$package/$dir/index.ts"
  expect "packed $dir file" 1 "$dir/index.ts"
done

for entry in . ./generated ./wire; do
  fixture "missing-entry-${entry##*/}"
  manifest "del(.exports[\"$entry\"])"
  expect "missing $entry export" 1 "exports[$entry]"
done

fixture order
manifest '.exports["."] |= {default, types, "@pavia/source": .["@pavia/source"]}'
expect "default before types" 1 'exports[.]'

fixture source
manifest '.exports["./wire"]["@pavia/source"] = "./dist/wire/index.js"'
expect "source points at dist" 1 'exports[./wire]'

fixture wrong
manifest '.exports["./generated"].types = "./dist/index.d.ts"'
expect "wrong declaration path" 1 'exports[./generated]'

fixture wrong-js
manifest '.exports["."].default = "./dist/wire/index.js"'
expect "wrong runtime path" 1 'exports[.]'

fixture extra
manifest '.exports["./other"] = .exports["."]'
expect "unexpected entry" 1 'exports'

fixture types
printf '%s\n' 'export declare class Handlers {}' > "$package/dist/generated/index.d.ts"
expect "broken type import" 1 "CallSignature"

fixture runtime
printf '%s\n' 'export const other = 1;' > "$package/dist/wire/index.js"
expect "broken value import" 1 "decodeFrame"

fixture async
printf '%s\n' 'await Promise.resolve();' >> "$package/dist/index.js"
expect "asynchronous module" 1 "ERR_REQUIRE_ASYNC_MODULE"

for name in LICENSE-MIT LICENSE-APACHE NOTICE dist/session.js dist/{,generated/,wire/}index.{js,d.ts}; do
  fixture "missing-${name//\//-}"
  rm "$package/$name"
  expect "missing $name" 1 "$name"
done

for field in homepage author; do
  fixture "missing-$field"
  manifest "del(.$field)"
  expect "missing $field" 1 "$field must be set"

  fixture "blank-$field"
  manifest ".$field = \"  \""
  expect "blank $field" 1 "$field must be set"
done

fixture private
manifest '.private = true'
expect "private package" 1 "private"

for field in access provenance; do
  fixture "$field"
  manifest "del(.publishConfig.$field)"
  expect "missing publishConfig.$field" 1 "publishConfig.$field"
done

fixture version
manifest '.version = "0.0.0"'
expect "manifest version mismatch" 1 "package version"

fixture stale
cat > "$package/dist/session.js" <<'JS'
export const CLIENT_INFO = { name: "pavia-ts", version: "0.0.0" };
export const other = { version: "0.1.0" };
JS
expect "stale CLIENT_INFO in dist" 1 "CLIENT_INFO"

echo "test-check-npm-pack: ok"
