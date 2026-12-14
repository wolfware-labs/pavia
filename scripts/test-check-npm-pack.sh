#!/usr/bin/env bash
set -euo pipefail

checker=$(realpath "$(dirname "$0")")/check-npm-pack.sh
work=$(mktemp -d)
trap 'rm -rf "$work"' EXIT
export npm_config_cache="$work/cache"
template="$work/template"
mkdir -p "$template"/{src,test,dist}
cat > "$template/package.json" <<'JSON'
{
  "name": "@pavia/client",
  "version": "0.1.0",
  "type": "module",
  "files": ["dist", "LICENSE-MIT", "LICENSE-APACHE", "NOTICE"],
  "publishConfig": { "access": "public", "provenance": true }
}
JSON
printf '%s\n' 'export const CLIENT_INFO = { name: "pavia-ts", version: "0.1.0" };' > "$template/dist/session.js"
for name in LICENSE-MIT LICENSE-APACHE NOTICE src/index.ts test/index.ts; do
  echo fixture > "$template/$name"
done

expect() {
  local label=$1 expected=$2 detail=$3 actual=0
  "$checker" "$package" 0.1.0 > "$work/output" 2>&1 || actual=$?
  if [[ $actual != "$expected" ]] || ! grep -Fq -- "$detail" "$work/output"; then
    echo "test-check-npm-pack: $label expected exit $expected and '$detail', got exit $actual" >&2
    cat "$work/output" >&2
    exit 1
  fi
  echo "test-check-npm-pack: ok: $label"
}

fixture() {
  package="$work/$1"
  cp -R "$template" "$package"
}

manifest() {
  jq "$1" "$package/package.json" > "$work/manifest.json"
  mv "$work/manifest.json" "$package/package.json"
}

fixture clean
expect "clean package" 0 "check-npm-pack: ok"

for dir in src test; do
  fixture "$dir"
  manifest ".files += [\"$dir\"]"
  expect "packed $dir file" 1 "$dir/index.ts"
done

for name in LICENSE-MIT LICENSE-APACHE NOTICE dist/session.js; do
  fixture "missing-${name##*/}"
  rm "$package/$name"
  expect "missing $name" 1 "$name"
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
