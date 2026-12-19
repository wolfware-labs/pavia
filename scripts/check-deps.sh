#!/usr/bin/env bash
set -euo pipefail

usage() {
  cat >&2 <<'EOF'
usage: scripts/check-deps.sh

Checks the crate dependency rules of docs/design/sans-io.md and .github/copilot-instructions.md:
for each forbid line, the normal dependency tree of the crate (cargo tree -e normal) must not
hold any of the crates listed after it. The pavia-macros forbid line must list every other
workspace crate whose name starts with pavia-. The check also rejects any workspace crate
that pulls in pavia-examples as a normal dependency, directly or transitively.

Run it from the repository root. CHECK_DEPS_MANIFEST, when set, names the Cargo.toml of the
workspace to check (passed to cargo tree and cargo metadata as --manifest-path).
scripts/test-check-deps.sh uses it.

Exit status: 0 when every rule holds; 1 when a rule is broken, a crate on a forbid line is not
in the workspace, or Cargo fails.
EOF
}

case "${1:-}" in
  -h | --help)
    usage
    exit 0
    ;;
esac

manifest=()
if [ -n "${CHECK_DEPS_MANIFEST:-}" ]; then
  manifest=(--manifest-path "$CHECK_DEPS_MANIFEST")
fi

errors=$(mktemp)
trap 'rm -f "$errors"' EXIT

fail=0
macro_bans=()
forbid() {
  local crate="$1"; shift
  local tree deps
  if [ "$crate" = pavia-macros ]; then
    macro_bans=("$@")
  fi
  if ! tree=$(cargo tree "${manifest[@]}" -p "$crate" -e normal --prefix none 2>"$errors"); then
    if grep -q "did not match any packages" "$errors"; then
      echo "check-deps: no package $crate" >&2
      fail=1
      return
    fi
    cat "$errors" >&2
    echo "check-deps: cargo tree failed for $crate" >&2
    exit 1
  fi
  deps=$(awk '{print $1}' <<<"$tree" | sort -u)
  for banned in "$@"; do
    if grep -qx "$banned" <<<"$deps"; then
      echo "check-deps: $crate must not depend on $banned" >&2
      fail=1
    fi
  done
}

forbid pavia-proto           tokio hyper axum quinn h3
forbid pavia-contract        pavia-proto tokio hyper axum quinn
forbid pavia-codec           tokio hyper axum quinn
forbid pavia-webtransport    pavia-proto
forbid pavia-codegen         pavia-proto pavia-server tokio
forbid pavia-server          axum
forbid pavia-client          pavia-server axum
forbid pavia-cli             pavia-server pavia-axum axum
forbid pavia-macros          pavia-axum pavia-cli pavia-client pavia-codec pavia-codegen pavia-contract pavia-examples pavia-proto pavia-server pavia-vectors pavia-webtransport

metadata=$(cargo metadata "${manifest[@]}" --no-deps --format-version 1)
members=$(jq -r '.packages[].name' <<<"$metadata")
while IFS= read -r member; do
  case "$member" in
    pavia-examples | pavia-macros) continue ;;
    *) forbid "$member" pavia-examples ;;
  esac
done <<<"$members"

missing=$(jq -r --args '
  ([.packages[].name | select(startswith("pavia-"))] - ["pavia-macros"] - $ARGS.positional)[]
' "${macro_bans[@]}" <<<"$metadata")
if [ -n "$missing" ]; then
  while IFS= read -r name; do
    echo "check-deps: pavia-macros forbid line misses $name" >&2
  done <<<"$missing"
  fail=1
fi

if [ "$fail" -ne 0 ]; then exit 1; fi
echo "check-deps: ok"
