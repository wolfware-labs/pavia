#!/usr/bin/env bash
set -euo pipefail

export LC_ALL=C
unset CARGO_TARGET_DIR
scripts=$(cd "$(dirname "$0")" && pwd)
nightly=nightly-2026-10-01
target=x86_64-unknown-linux-gnu
tool=0.53.0
listings=docs/public-api
if [[ -L docs || -L $listings ]]; then
  echo "unexpected link to $listings" >&2
  exit 1
fi
if [[ -v PAVIA_UPDATE_PUBLIC_API ]]; then
  [[ $PAVIA_UPDATE_PUBLIC_API == 1 ]] || { echo 'PAVIA_UPDATE_PUBLIC_API must be 1 or unset' >&2; exit 1; }
  [[ ! -v CI && ! -v GITHUB_ACTIONS ]] || { echo 'CI only compares the public API' >&2; exit 1; }
fi
version=$(cargo public-api --version)
[[ $version == "cargo-public-api $tool" ]] || { echo "Expected cargo-public-api $tool, got $version" >&2; exit 1; }

mkdir -p target
work=$(mktemp -d target/check-public-api.XXXXXXXX)
trap 'rm -rf "$work"' EXIT
cargo metadata --locked --no-deps --format-version 1 | jq -L "$scripts" '
  include "publishable";
  [.packages[] | select(publishable or .name == "pavia-axum") as $package
    | (first($package.targets[] | select(any(.kind[]; . == "proc-macro" or endswith("lib")))) // {kind: []})
    | {package: $package.name, name, host: (.kind | index("proc-macro") != null),
       root: ($package.manifest_path | sub("/Cargo.toml$"; ""))}]
  | sort_by(.package) | if all(.name == null) then error("no public libraries") else . end
' > "$work/crates.json"

jq -r '.[] | select(.name) | .package' "$work/crates.json" > "$work/packages"
packages=()
while read -r package; do
  packages+=(-p "$package")
done < "$work/packages"
doc=(cargo "+$nightly" doc --locked -Z unstable-options --output-format json --no-deps --lib --target "$target" "${packages[@]}")
RUSTDOCFLAGS='-Z unstable-options --document-hidden-items' "${doc[@]}"
if grep -qx pavia-server "$work/packages"; then
  for fixture in derive-server-only derive-renamed-contract; do
    cargo "+$nightly" rustc --locked --target "$target" --lib -p "$fixture" -- -Zunpretty=expanded >> "$work/expanded.rs"
  done
fi
node "$scripts/public-api.mjs" hidden "$work" "$target"
RUSTDOCFLAGS='' "${doc[@]}"
node "$scripts/public-api.mjs" public "$work" "$target"

for file in "$listings"/* "$listings"/.[!.]* "$listings"/..?*; do
  [[ -e $file || -L $file ]] || continue
  if [[ ! -f $file || -L $file || ! -f "$work/listings/${file##*/}" ]]; then
    echo "unexpected public API file $file" >&2
    exit 1
  fi
done
if [[ -v PAVIA_UPDATE_PUBLIC_API ]]; then
  mkdir -p "$listings"
  cp "$work"/listings/*.txt "$listings/"
else
  for file in "$work"/listings/*.txt; do
    saved="$listings/${file##*/}"
    [[ -s $saved ]] || { echo "missing or empty public API listing $saved" >&2; exit 1; }
    diff -u "$saved" "$file"
  done
fi
