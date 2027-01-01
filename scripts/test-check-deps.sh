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
  6. checks that a new member passes until pavia-macros depends on it;
  7. checks macro dependencies across targets, features and dependency kinds, including
     the two permitted paths for tests and dependencies through an external crate;
  8. points check-deps.sh at a manifest that does not exist and expects exit 1, with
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

for crate in "${crates[@]}" derive-only pavia-macros pavia-examples pavia-vectors; do
  [ ! -d "$template/crates/$crate" ] || continue
  add_crate "$template" "$crate"
done

copy() {
  local name="$1"
  cp -R "$template" "$work/$name"
  printf '%s\n' "$work/$name"
}

run() {
  status=0
  (
    cd "${2:-.}" || exit 1
    if [ "$#" -gt 0 ]; then
      export CHECK_DEPS_MANIFEST="$1"
    fi
    "$script"
  ) >"$work/stdout" 2>"$work/stderr" || status=$?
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

clean=$(copy "clean workspace")
run "$clean/Cargo.toml"
expect "a workspace with no forbidden edge passes" 0 "check-deps: ok" ""

run Cargo.toml "$clean"
expect "a relative manifest resolves from the caller" 0 "check-deps: ok" ""
run "" "$clean"
expect "an empty manifest uses the current workspace" 0 "check-deps: ok" ""
unset CHECK_DEPS_MANIFEST
pushd "$clean" >/dev/null
run
popd >/dev/null
expect "an unset manifest uses the current workspace" 0 "check-deps: ok" ""

edges=(
  "pavia-macros derive-only"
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
expect "a new workspace member needs no change to the checker" 0 "check-deps: ok" ""
printf '%s\n' 'pavia-extra = { path = "../pavia-extra" }' >>"$extra/crates/pavia-macros/Cargo.toml"
run "$extra/Cargo.toml"
expect "the new member is forbidden automatically" 1 "" "check-deps: pavia-macros must not depend on pavia-extra"

missing_macro=$(copy missing-macro)
rm -rf "$missing_macro/crates/pavia-macros"
run "$missing_macro/Cargo.toml"
expect "the macro crate must exist" 1 "" "check-deps: no package pavia-macros"

macro_edges() {
  local name="$1" dep="$2" label="$3" dir
  shift 3
  dir=$(copy "$name")
  printf '%s\n' "$@" >>"$dir/crates/pavia-macros/Cargo.toml"
  run "$dir/Cargo.toml"
  expect "$label" 1 "" "check-deps: pavia-macros must not depend on $dep"
}

macro_edges build pavia-codec "a build dependency on pavia-codec fails" \
  '[build-dependencies]' 'pavia-codec = { path = "../pavia-codec" }'
macro_edges optional pavia-proto "an optional dependency on a renamed pavia-proto fails" \
  'wire = { package = "pavia-proto", path = "../pavia-proto", optional = true }'
macro_edges target derive-only "a target-specific build edge fails on any host" \
  "[target.'cfg(target_os = \"none\")'.build-dependencies]" \
  'helper = { package = "derive-only", path = "../derive-only" }'
macro_edges dev pavia-vectors "a dev edge to pavia-vectors fails" \
  '[dev-dependencies]' 'pavia-vectors = { path = "../pavia-vectors" }'
macro_edges versioned pavia-contract "a versioned dev path to pavia-contract fails" \
  '[dev-dependencies]' 'pavia-contract = { path = "../pavia-contract", version = "0.0.0" }'
macro_edges mixed pavia-contract "a dev edge and a build edge to pavia-contract fail once" \
  '[dev-dependencies]' 'pavia-contract = { path = "../pavia-contract" }' \
  '[build-dependencies]' 'pavia-contract = { path = "../pavia-contract" }'

patched=$(copy patched)
printf '%s\n' '[patch.crates-io]' 'pavia-contract = { path = "crates/pavia-contract" }' >>"$patched/Cargo.toml"
printf '%s\n' '[dev-dependencies]' 'pavia-contract = "*"' >>"$patched/crates/pavia-macros/Cargo.toml"
run "$patched/Cargo.toml"
expect "a patched registry wildcard for pavia-contract fails" 1 "" \
  "check-deps: pavia-macros must not depend on pavia-contract"

add_contract_dev_path() {
  printf '%s\n' '[dev-dependencies]' 'pavia-contract = { path = "../pavia-contract" }' >>"$1/crates/pavia-macros/Cargo.toml"
}

cycle=$(copy cycle)
add_contract_dev_path "$cycle"
printf '%s\n' 'pavia-macros = { path = "../pavia-macros" }' >>"$cycle/crates/pavia-contract/Cargo.toml"
run "$cycle/Cargo.toml"
expect "a path-only dev edge can test the contract re-export" 0 "check-deps: ok" ""

renamed=$(copy renamed)
printf '%s\n' '[dev-dependencies]' 'server = { package = "pavia-server", path = "../pavia-server" }' \
  >>"$renamed/crates/pavia-macros/Cargo.toml"
run "$renamed/Cargo.toml"
expect "a path-only dev edge can use a renamed server" 0 "check-deps: ok" ""

for requirement in path version; do
  dir=$(copy "inherited-$requirement")
  version=""
  if [ "$requirement" = version ]; then
    version=', version = "=0.0.0"'
  fi
  printf '[workspace.dependencies]\nserver = { package = "pavia-server", path = "crates/pavia-server"%s }\n' "$version" \
    >>"$dir/Cargo.toml"
  printf '%s\n' '[dev-dependencies]' 'server.workspace = true' >>"$dir/crates/pavia-macros/Cargo.toml"
  run "$dir/Cargo.toml"
  if [ "$requirement" = version ]; then
    expect "an inherited version fails" 1 "" "check-deps: pavia-macros must not depend on pavia-server"
  else
    expect "an inherited dev path passes" 0 "check-deps: ok" ""
  fi
done

with_helper() {
  local name="$1" kind="$2" dep="${3:-}" dir
  dir=$(copy "$name")
  add_crate "$work/$name-helper" helper
  printf '[%s-dependencies]\nhelper = { path = "../../../%s-helper/crates/helper" }\n' "$kind" "$name" \
    >>"$dir/crates/pavia-macros/Cargo.toml"
  if [ -n "$dep" ]; then
    printf '%s = { path = "../../../%s/crates/%s" }\n' "$dep" "$name" "$dep" \
      >>"$work/$name-helper/crates/helper/Cargo.toml"
  fi
  printf '%s\n' "$dir"
}

external=$(with_helper external build)
printf '%s\n' '[dev-dependencies]' 'pavia-examples = { path = "../pavia-examples" }' \
  >>"$external/crates/pavia-cli/Cargo.toml"
run "$external/Cargo.toml"
expect "external helpers and other crates' dev edges pass" 0 "check-deps: ok" ""

indirect=$(with_helper indirect build derive-only)
run "$indirect/Cargo.toml"
expect "a build helper that reaches a member fails" 1 "" "check-deps: pavia-macros must not depend on derive-only"

dev_helper=$(with_helper dev-helper dev derive-only)
run "$dev_helper/Cargo.toml"
expect "a dev helper that reaches a member fails" 1 "" "check-deps: pavia-macros must not depend on derive-only"

both=$(with_helper both build pavia-contract)
add_contract_dev_path "$both"
run "$both/Cargo.toml"
expect "a build helper reaching pavia-contract fails even with a direct dev path" 1 "" \
  "check-deps: pavia-macros must not depend on pavia-contract"

real_cargo=$(command -v cargo)
run_metadata_case() {
  local dir="$1" filter="$2"
  mkdir "$dir/bin"
  cat >"$dir/bin/cargo" <<'EOF'
#!/usr/bin/env bash
set -euo pipefail
if [ "$1" != metadata ]; then
  exec "$REAL_CARGO" "$@"
fi
if [ -z "$METADATA_FILTER" ]; then
  echo "metadata unavailable" >&2
  exit 101
fi
"$REAL_CARGO" "$@" | jq "$METADATA_FILTER"
EOF
  chmod +x "$dir/bin/cargo"
  REAL_CARGO="$real_cargo" METADATA_FILTER="$filter" PATH="$dir/bin:$PATH" run "$dir/Cargo.toml"
  stderr=$(tail -n 1 "$work/stderr")
}

run_metadata_case "$(copy metadata-error)" ""
expect "a cargo metadata error fails the check" 1 "" "check-deps: cargo metadata failed"

unknown=$(copy unknown-kind)
add_contract_dev_path "$unknown"
run_metadata_case "$unknown" '(.resolve.nodes[].deps[].dep_kinds[0].kind) = "weird"'
expect "an unknown dependency kind fails the check" 1 "" "check-deps: cannot check macro dependencies"

run_metadata_case "$(copy missing-package)" '.workspace_members += ["missing"]'
stderr=${stderr##*: }
expect "a workspace member missing from the package list fails" 1 "" "missing workspace package"

run "$work/absent/Cargo.toml"
stderr=$(tail -n 1 "$work/stderr")
expect "a manifest that does not exist fails after cargo's error" 1 "" "check-deps: cargo tree failed for pavia-proto"

[ "$failures" -eq 0 ] || fail "$failures case(s) failed"
echo "test-check-deps: ok"
