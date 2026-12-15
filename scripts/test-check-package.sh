#!/usr/bin/env bash
set -euo pipefail

usage() {
  cat >&2 <<'EOF'
usage: scripts/test-check-package.sh

Tests scripts/check-package.sh against throwaway workspaces, without the network.

  1. builds a workspace in a temporary folder with two publishable crates that depend on each
     other the way a release needs (alpha on beta, with a path and a version), and one crate
     with publish = false, and expects check-package.sh to pass with "check-package: ok";
  2. changes one thing at a time in a copy (a versioned dev-dependency cycle, a normal
     dependency on an unpublished crate or without a version, a missing description, licence,
     keywords, categories or licence file, a missing or repeated homepage, incorrect documentation
     for a library or binary, too many keywords, an overlong keyword, a crate that cargo cannot
     package) and expects exit 1 with exactly that message;
  3. points check-package.sh at a manifest that does not exist and expects exit 1.

The temporary folder is removed on exit.

Exit status: 0 when every case holds; 2 for wrong arguments; 1 for any other failure.
EOF
}

fail() {
  echo "test-check-package: $*" >&2
  exit 1
}

case "${1:-}" in
  -h | --help)
    usage
    exit 0
    ;;
esac
[ "$#" -eq 0 ] || {
  usage
  exit 2
}

script=$(realpath "$(dirname "$0")/check-package.sh")
export CARGO_NET_OFFLINE=true

work=$(mktemp -d)
trap 'rm -rf "$work"' EXIT
export CARGO_TARGET_DIR=${CARGO_TARGET_DIR:-$work/target}

add_crate() {
  local root="$1" name="$2"
  mkdir -p "$root/crates/$name/src"
  : >"$root/crates/$name/src/lib.rs"
  cat >"$root/crates/$name/Cargo.toml" <<EOF
[package]
name = "$name"
version = "0.0.0"
edition = "2024"
description = "A crate of the throwaway workspace"
license = "MIT OR Apache-2.0"
repository = "https://example.com/repository"
homepage = "https://example.com"
documentation = "https://docs.rs/$name"
keywords = ["example"]
categories = ["encoding"]

[dependencies]
EOF
  for file in LICENSE-MIT LICENSE-APACHE NOTICE; do
    ln -s "../../$file" "$root/crates/$name/$file"
  done
}

lock() {
  cargo generate-lockfile --offline --manifest-path "$1/Cargo.toml" >/dev/null 2>&1
}

template=$work/template
mkdir -p "$template/crates"
cat >"$template/Cargo.toml" <<'EOF'
[workspace]
resolver = "3"
members = ["crates/*"]
EOF
for file in LICENSE-MIT LICENSE-APACHE NOTICE; do
  echo "$file" >"$template/$file"
done
add_crate "$template" alpha
add_crate "$template" beta
add_crate "$template" internal
printf 'beta = { path = "../beta", version = "0.0.0" }\n' >>"$template/crates/alpha/Cargo.toml"
sed -i 's/^keywords = .*/&\npublish = false/' "$template/crates/internal/Cargo.toml"
rm -f "$template"/crates/internal/LICENSE-* "$template/crates/internal/NOTICE"
printf 'alpha = { path = "../alpha", version = "0.0.0" }\n' >>"$template/crates/internal/Cargo.toml"

copy() {
  local name="$1"
  cp -R "$template" "$work/$name"
  printf '%s\n' "$work/$name"
}

run() {
  local manifest="$1"
  lock "$(dirname "$manifest")" || true
  status=0
  CHECK_PACKAGE_MANIFEST=$manifest "$script" >"$work/stdout" 2>"$work/stderr" || status=$?
  stdout=$(cat "$work/stdout")
  stderr=$(cat "$work/stderr")
}

expect() {
  local case="$1" want_status="$2" want_stdout="$3" want_stderr="$4"
  if [ "$status" -ne "$want_status" ] || [ "$stdout" != "$want_stdout" ] || [ "$stderr" != "$want_stderr" ]; then
    {
      echo "test-check-package: $case"
      echo "  want exit $want_status, stdout [$want_stdout], stderr [$want_stderr]"
      echo "  got  exit $status, stdout [$stdout], stderr [$stderr]"
    } >&2
    failures=$((failures + 1))
  else
    echo "test-check-package: ok: $case"
  fi
}

failures=0

clean=$(copy clean)
run "$clean/Cargo.toml"
expect "a publishable pair and an unpublished member pass" 0 "check-package: ok" ""

empty_list=$(copy empty-list)
sed -i 's/publish = false/publish = []/' "$empty_list/crates/internal/Cargo.toml"
run "$empty_list/Cargo.toml"
expect "a crate with an empty publish list is skipped" 0 "check-package: ok" ""

cycle=$(copy cycle)
sed -i '/^beta = /d' "$cycle/crates/alpha/Cargo.toml"
printf '\n[dev-dependencies]\nbeta = { path = "../beta", version = "0.0.0" }\n' >>"$cycle/crates/alpha/Cargo.toml"
printf 'alpha = { path = "../alpha", version = "0.0.0" }\n' >>"$cycle/crates/beta/Cargo.toml"
run "$cycle/Cargo.toml"
expect "a dev-dependency with a version that closes a cycle fails" 1 "" \
  "check-package: alpha dev-depends on beta with a version, and beta depends on alpha"

path_only_cycle=$(copy path-only-cycle)
sed -i '/^beta = /d' "$path_only_cycle/crates/alpha/Cargo.toml"
printf '\n[dev-dependencies]\nbeta = { path = "../beta" }\n' >>"$path_only_cycle/crates/alpha/Cargo.toml"
printf 'alpha = { path = "../alpha", version = "0.0.0" }\n' >>"$path_only_cycle/crates/beta/Cargo.toml"
run "$path_only_cycle/Cargo.toml"
expect "a path-only dev-dependency in a cycle passes" 0 "check-package: ok" ""

unpublished=$(copy unpublished)
printf 'internal = { path = "../internal", version = "0.0.0" }\n' >>"$unpublished/crates/beta/Cargo.toml"
run "$unpublished/Cargo.toml"
expect "a normal dependency on an unpublished crate fails" 1 "" \
  "check-package: beta depends on internal, which is not published"

versionless=$(copy versionless)
sed -i '/^beta = /d' "$versionless/crates/alpha/Cargo.toml"
printf 'beta = { path = "../beta" }\n' >>"$versionless/crates/alpha/Cargo.toml"
run "$versionless/Cargo.toml"
expect "a normal dependency with no version fails" 1 "" \
  "check-package: alpha depends on beta without a version"

no_description=$(copy no-description)
sed -i '/^description = /d' "$no_description/crates/beta/Cargo.toml"
run "$no_description/Cargo.toml"
expect "a crate with no description fails" 1 "" "check-package: beta has no description"

no_license=$(copy no-license)
sed -i '/^license = /d' "$no_license/crates/beta/Cargo.toml"
run "$no_license/Cargo.toml"
expect "a crate with no license fails" 1 "" "check-package: beta has no license"

no_keywords=$(copy no-keywords)
sed -i '/^keywords = /d' "$no_keywords/crates/beta/Cargo.toml"
run "$no_keywords/Cargo.toml"
expect "a crate with no keywords fails" 1 "" "check-package: beta has no keywords"

many_keywords=$(copy many-keywords)
sed -i 's/^keywords = .*/keywords = ["a", "b", "c", "d", "e", "f"]/' "$many_keywords/crates/beta/Cargo.toml"
run "$many_keywords/Cargo.toml"
expect "six keywords fail" 1 "" "check-package: beta has more than 5 keywords"

long_keyword=$(copy long-keyword)
sed -i 's/^keywords = .*/keywords = ["abcdefghijklmnopqrstu"]/' "$long_keyword/crates/beta/Cargo.toml"
run "$long_keyword/Cargo.toml"
expect "a 21-character keyword fails" 1 "" "check-package: beta has a keyword longer than 20 characters"

no_categories=$(copy no-categories)
sed -i '/^categories = /d' "$no_categories/crates/beta/Cargo.toml"
run "$no_categories/Cargo.toml"
expect "a crate with no categories fails" 1 "" "check-package: beta has no categories"

no_notice=$(copy no-notice)
rm "$no_notice/crates/beta/NOTICE"
run "$no_notice/Cargo.toml"
expect "a crate with no NOTICE fails" 1 "" "check-package: beta lacks NOTICE"

no_licenses=$(copy no-licenses)
rm "$no_licenses/crates/alpha/LICENSE-MIT" "$no_licenses/crates/alpha/LICENSE-APACHE"
run "$no_licenses/Cargo.toml"
expect "a crate with no licence texts fails for each" 1 "" \
  "check-package: alpha lacks LICENSE-MIT
check-package: alpha lacks LICENSE-APACHE"

dangling=$(copy dangling)
rm "$dangling/LICENSE-MIT"
run "$dangling/Cargo.toml"
expect "a licence symlink that points nowhere fails" 1 "" \
  "check-package: alpha lacks LICENSE-MIT
check-package: beta lacks LICENSE-MIT"

no_homepage=$(copy no-homepage)
sed -i '/^homepage = /d' "$no_homepage/crates/beta/Cargo.toml"
run "$no_homepage/Cargo.toml"
expect "a crate with no homepage fails" 1 "" "check-package: beta has no homepage"

no_docs=$(copy no-docs)
sed -i '/^documentation = /d' "$no_docs/crates/beta/Cargo.toml"
run "$no_docs/Cargo.toml"
expect "a library with no documentation fails" 1 "" "check-package: beta needs documentation https://docs.rs/beta"

wrong_docs=$(copy wrong-docs)
sed -i 's|^documentation = .*|documentation = "https://docs.rs/alpha"|' "$wrong_docs/crates/beta/Cargo.toml"
run "$wrong_docs/Cargo.toml"
expect "a library with another crate's documentation fails" 1 "" "check-package: beta needs documentation https://docs.rs/beta"

binary=$(copy binary)
sed -i '/^beta = /d' "$binary/crates/alpha/Cargo.toml"
mv "$binary/crates/beta/src/lib.rs" "$binary/crates/beta/src/main.rs"
printf '%s\n' 'fn main() {}' > "$binary/crates/beta/src/main.rs"
printf '\n[[bin]]\nname = "beta"\npath = "src/main.rs"\n' >> "$binary/crates/beta/Cargo.toml"
run "$binary/Cargo.toml"
expect "a binary-only crate with docs.rs documentation fails" 1 "" "check-package: beta has no library, so docs.rs has no page for it"
sed -i '/^documentation = /d' "$binary/crates/beta/Cargo.toml"
run "$binary/Cargo.toml"
expect "a binary-only crate without documentation passes" 0 "check-package: ok" ""

homepage=$(copy homepage)
sed -i 's|^homepage = .*|homepage = "https://example.com/repository"|' "$homepage/crates/beta/Cargo.toml"
run "$homepage/Cargo.toml"
expect "a homepage that repeats the repository fails" 1 "" \
  "check-package: beta has a homepage that repeats its repository"

unpackable=$(copy unpackable)
sed -i 's|^repository = .*|&\nreadme = "README.md"|' "$unpackable/crates/beta/Cargo.toml"
run "$unpackable/Cargo.toml"
stderr=$(tail -n 1 "$work/stderr")
expect "a crate cargo cannot package fails after cargo's error" 1 "" "check-package: cargo package failed"

run "$work/absent/Cargo.toml"
stderr=$(tail -n 1 "$work/stderr")
expect "a manifest that does not exist fails" 1 "" "check-package: cargo metadata failed"

[ "$failures" -eq 0 ] || fail "$failures case(s) failed"
echo "test-check-package: ok"
