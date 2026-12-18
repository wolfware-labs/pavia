#!/usr/bin/env bash
set -euo pipefail

usage() {
  cat >&2 <<'EOF'
usage: scripts/test-check-deps.sh

Tests scripts/check-deps.sh against throwaway workspaces, without the network.

  1. builds a workspace in a temporary folder with one empty path crate for every crate
     named on a forbid line of check-deps.sh, and no dependency between them;
  2. expects check-deps.sh to pass on it with "check-deps: ok";
  3. adds one forbidden edge at a time (a runtime crate, a workspace crate, the macro
     crate or the examples) to a copy and expects exit 1 with exactly that edge's message;
  4. checks that an unlisted workspace member cannot depend on pavia-examples;
  5. removes one crate from a copy and expects exit 1 with "check-deps: no package";
  6. adds a pavia- crate missing from the pavia-macros forbid line and expects exit 1;
  7. points check-deps.sh at a manifest that does not exist and expects exit 1, with
     cargo's error followed by "check-deps: cargo tree failed for <crate>".

The temporary folder is removed on exit.

Exit status: 0 when every case holds; 2 for wrong arguments; 1 for any other failure.
EOF
}

fail() {
  echo "test-check-deps: $*" >&2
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

script=$(realpath "$(dirname "$0")/check-deps.sh")
export CARGO_NET_OFFLINE=true

mapfile -t crates < <(awk '$1 == "forbid" { for (i = 2; i <= NF; i++) print $i }' "$script" | sort -u)
[ "${#crates[@]}" -gt 0 ] || fail "found no forbid lines in $script"

work=$(mktemp -d)
trap 'rm -rf "$work"' EXIT

template=$work/template
mkdir -p "$template/crates"
cat >"$template/Cargo.toml" <<'EOF'
[workspace]
resolver = "3"
members = ["crates/*"]
EOF

add_crate() {
  local workspace="$1" crate="$2"
  mkdir -p "$workspace/crates/$crate/src"
  : >"$workspace/crates/$crate/src/lib.rs"
  cat >"$workspace/crates/$crate/Cargo.toml" <<EOF
[package]
name = "$crate"
version = "0.0.0"
edition = "2024"
publish = false

[dependencies]
EOF
}

for crate in "${crates[@]}" derive-only; do
  add_crate "$template" "$crate"
done

copy() {
  local name="$1"
  cp -R "$template" "$work/$name"
  printf '%s\n' "$work/$name"
}

run() {
  local manifest="$1"
  status=0
  CHECK_DEPS_MANIFEST=$manifest "$script" >"$work/stdout" 2>"$work/stderr" || status=$?
  stdout=$(cat "$work/stdout")
  stderr=$(cat "$work/stderr")
}

expect() {
  local case="$1" want_status="$2" want_stdout="$3" want_stderr="$4"
  if [ "$status" -ne "$want_status" ] || [ "$stdout" != "$want_stdout" ] || [ "$stderr" != "$want_stderr" ]; then
    {
      echo "test-check-deps: $case"
      echo "  want exit $want_status, stdout [$want_stdout], stderr [$want_stderr]"
      echo "  got  exit $status, stdout [$stdout], stderr [$stderr]"
    } >&2
    failures=$((failures + 1))
  else
    echo "test-check-deps: ok: $case"
  fi
}

failures=0

clean=$(copy clean)
run "$clean/Cargo.toml"
expect "a workspace with no forbidden edge passes" 0 "check-deps: ok" ""

edges=(
  "pavia-proto tokio"
  "pavia-cli pavia-server"
  "pavia-macros pavia-proto"
  "pavia-macros pavia-examples"
  "pavia-cli pavia-examples"
  "pavia-axum pavia-examples"
  "derive-only pavia-examples"
)
for edge in "${edges[@]}"; do
  read -r crate dep <<<"$edge"
  [ -f "$template/crates/$crate/Cargo.toml" ] || fail "no dependency rule for $crate"
  dir=$(copy "edge-$crate-$dep")
  printf '%s = { path = "../%s" }\n' "$dep" "$dep" >>"$dir/crates/$crate/Cargo.toml"
  run "$dir/Cargo.toml"
  expect "$crate -> $dep fails" 1 "" "check-deps: $crate must not depend on $dep"
done

unlisted=$(copy unlisted)
add_crate "$unlisted" new-member
printf '%s\n' 'pavia-examples = { path = "../pavia-examples" }' >>"$unlisted/crates/new-member/Cargo.toml"
run "$unlisted/Cargo.toml"
expect "an unlisted member cannot depend on the examples" 1 "" "check-deps: new-member must not depend on pavia-examples"

missing=$(copy missing)
rm -rf "$missing/crates/pavia-cli"
run "$missing/Cargo.toml"
expect "a forbid line naming a missing crate fails" 1 "" "check-deps: no package pavia-cli"

extra=$(copy extra)
add_crate "$extra" pavia-extra
run "$extra/Cargo.toml"
expect "a workspace crate missing from the macro forbid line fails" 1 "" "check-deps: pavia-macros forbid line misses pavia-extra"

run "$work/absent/Cargo.toml"
stderr=$(tail -n 1 "$work/stderr")
expect "a manifest that does not exist fails after cargo's error" 1 "" "check-deps: cargo tree failed for pavia-proto"

[ "$failures" -eq 0 ] || fail "$failures case(s) failed"
echo "test-check-deps: ok"
