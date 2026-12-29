#!/usr/bin/env bash
set -euo pipefail

usage() {
  cat >&2 <<'EOF'
usage: scripts/check-public-api.sh [-h]

Compare the public Rust API with docs/public-api.
Set PAVIA_UPDATE_PUBLIC_API=1 locally to write the current listings.
EOF
}

report() {
  echo "check-public-api: $*" >&2
}

fail() {
  report "$@"
  exit 1
}

case "${1:-}" in
  -h | --help) usage; exit 0 ;;
esac
[[ $# == 0 ]] || fail "unexpected argument $1"

export LC_ALL=C
scripts=$(cd "$(dirname "$0")" && pwd) || fail "cannot locate scripts"
cd "$scripts/.." || fail "cannot enter the repository"
nightly=nightly-2026-10-01
target=x86_64-unknown-linux-gnu
tool=0.53.0
listings=docs/public-api
if [[ -L docs || -L $listings ]]; then
  fail "unexpected link to $listings"
fi
if [[ -v PAVIA_UPDATE_PUBLIC_API ]]; then
  [[ $PAVIA_UPDATE_PUBLIC_API == 1 ]] || fail 'PAVIA_UPDATE_PUBLIC_API must be 1 or unset'
  [[ ! -v CI && ! -v GITHUB_ACTIONS ]] || fail 'CI only compares the public API'
fi
version=$(cargo public-api --version) || fail "cannot run cargo-public-api"
[[ $version == "cargo-public-api $tool" ]] || fail "expected cargo-public-api $tool, got $version"

metadata=$(cargo metadata --locked --no-deps --format-version 1) || fail "cannot read Cargo metadata"
output=$(jq -er '.target_directory' <<< "$metadata") || fail "missing Cargo target directory"
mkdir -p "$output" || fail "cannot create $output"
work=$(mktemp -d "$output/check-public-api.XXXXXXXX") || fail "cannot create work folder"
trap 'rm -rf "$work"' EXIT
jq -L "$scripts" '
  include "publishable";
  [.packages[] as $package
    | (first($package.targets[] | select(any(.kind[]; . == "proc-macro" or endswith("lib")))) // {kind: []})
    | {name: $package.name, version: $package.version, library: .src_path, target: .name,
       host: (.kind | index("proc-macro") != null),
       public: ($package | publishable or .name == "pavia-axum"), dependencies: $package.dependencies,
       root: ($package.manifest_path | sub("/Cargo.toml$"; ""))}]
' <<< "$metadata" > "$work/members.json" || fail "cannot read workspace members"

jq '
  [.[] | select(.public) | {package: .name, name: .target, version, host}]
  | sort_by(.package) | if all(.name == null) then error("no public libraries") else . end
' "$work/members.json" > "$work/crates.json" || fail "cannot select public libraries"

jq -r '.[] | select(.name) | .package' "$work/crates.json" > "$work/packages" || fail "cannot list packages"
packages=()
while read -r package; do
  packages+=(-p "$package")
done < "$work/packages"
doc=(cargo "+$nightly" doc --locked -Z unstable-options --output-format json --no-deps --lib
  --target "$target" "${packages[@]}")
RUSTDOCFLAGS='-Z unstable-options --document-hidden-items' "${doc[@]}" || fail "cannot document hidden items"
node "$scripts/public-api.mjs" hidden "$work" "$target" "$output" "$nightly" || fail "hidden item check failed"
RUSTDOCFLAGS='' "${doc[@]}" || fail "cannot document public items"
node "$scripts/public-api.mjs" public "$work" "$target" "$output" || fail "public listing check failed"

for file in "$listings"/* "$listings"/.[!.]* "$listings"/..?*; do
  [[ -e $file || -L $file ]] || continue
  if [[ ! -f $file || -L $file || ! -f "$work/listings/${file##*/}" ]]; then
    fail "unexpected public API file $file"
  fi
done
if [[ -v PAVIA_UPDATE_PUBLIC_API ]]; then
  mkdir -p "$listings" || fail "cannot create $listings"
  cp "$work"/listings/*.txt "$listings/" || fail "cannot update listings"
else
  changed=0
  for file in "$work"/listings/*.txt; do
    saved="$listings/${file##*/}"
    if [[ ! -s $saved ]]; then
      report "missing or empty public API listing $saved"
      changed=1
    else
      diff -u "$saved" "$file" || changed=1
    fi
  done
  [[ $changed == 0 ]] || fail "public API listings differ"
fi
