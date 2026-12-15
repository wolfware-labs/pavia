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
manifest_dir=$(dirname "$checker")/../clients/typescript/packages/client
jq -e '
  .homepage == "https://pavia.sh" and .author == "Wolfware LLC" and
  (.keywords | contains(["realtime", "messaging"]))
' "$manifest_dir/package.json" > /dev/null || fail "check the client homepage, author and messaging keywords"
echo "test-check-npm-pack: ok: client homepage, author and messaging keywords"

work=$(mktemp -d)
trap 'rm -rf "$work"' EXIT
template="$work/template"
mkdir -p "$template/dist"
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
