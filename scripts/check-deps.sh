#!/usr/bin/env bash
set -euo pipefail

usage() {
  cat >&2 <<'EOF'
usage: scripts/check-deps.sh

Checks the crate dependency rules of docs/design/sans-io.md and .github/copilot-instructions.md:
for each forbid line, the normal dependency tree of the crate (cargo tree -e normal) must not
hold any of the crates listed after it. Workspace crates cannot pull in pavia-examples as
a normal dependency, directly or transitively.

Across all targets and features, pavia-macros cannot reach another workspace member through
normal or build dependencies. The only permitted workspace dependencies are direct dev paths
to pavia-contract and pavia-server without a version.

For a path dependency, Cargo reports "*" for both an omitted version and version = "*".
scripts/check-package.sh reads the same requirement. Neither script can tell the two cases
apart. Only scripts/check-deps.sh enforces the macro rule.

Run it from the repository root. CHECK_DEPS_MANIFEST, when set, names the Cargo.toml of the
workspace to check (passed to cargo tree and cargo metadata as --manifest-path).
scripts/test-check-deps.sh uses it.

Exit status: 0 when every rule holds; 1 when a rule is broken, a crate on a forbid line is not
in the workspace, or Cargo or jq fails.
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

work=$(mktemp -d)
trap 'rm -rf "$work"' EXIT
errors=$work/errors
metadata=$work/metadata.json

fail=0
forbid() {
  local crate="$1"; shift
  local tree deps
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

if ! cargo metadata "${manifest[@]}" --all-features --format-version 1 >"$metadata" 2>"$errors"; then
  cat "$errors" >&2
  echo "check-deps: cargo metadata failed" >&2
  exit 1
fi

check_macro_dependencies() {
  local problems
  if ! problems=$(jq -ce '
    INDEX(.packages[]; .id) as $packages
    | INDEX(.resolve.nodes[]; .id) as $nodes
    | INDEX(.workspace_members[]; .) as $members
    | def edges($id):
        ($nodes[$id].deps // error("missing dependencies for \($id)"))[]
        | if $packages[.pkg] == null or ($nodes[.pkg].deps | type) != "array"
             or (.dep_kinds | type) != "array" or (.dep_kinds | length) == 0
             or any(.dep_kinds[]; (has("kind") and has("target")
                and (.kind == null or .kind == "build" or .kind == "dev")) | not)
          then error("invalid dependency of \($id)")
          else . end;
      def allowed_dev_edge($root; $id; $kinds):
        $packages[$id] as $member
        | ($member.manifest_path | sub("[/\\\\]Cargo.toml$"; "")) as $dir
        | [$root.dependencies[] | select(.name == $member.name and .path == $dir)] as $records
        | ($member.name == "pavia-contract" or $member.name == "pavia-server")
          and all($kinds[]; .kind == "dev" and
            (.target as $target | any($records[]; .target == $target)))
          and all($records[]; has("target") and .kind == "dev" and .req == "*");
      def reached($root):
        [edges($root.id)] | group_by(.pkg)
        | map(.[0].pkg as $id
              | select(($members[$id] and allowed_dev_edge($root; $id; [.[].dep_kinds[]])) | not)
              | $id)
        | {todo: ., seen: {}, bad: []}
        | until(
            .todo | length == 0;
            .todo[-1] as $id
            | .todo |= .[:-1]
            | if .seen[$id] then .
              else
                .seen[$id] = true
                | if $members[$id] then .bad += [$packages[$id].name]
                  else .todo += [edges($id) | select(any(.dep_kinds[]; .kind != "dev")) | .pkg]
                  end
              end
          )
        | .bad | unique;
      [.workspace_members[] | $packages[.] | select(.name == "pavia-macros")]
      | if length == 0 then ["check-deps: no package pavia-macros"]
        elif length != 1 then error("ambiguous pavia-macros package")
        else reached(.[0]) | map("check-deps: pavia-macros must not depend on \(.)")
        end
  ' "$metadata"); then
    echo "check-deps: cannot check macro dependencies" >&2
    exit 1
  fi
  if [ "$problems" != '[]' ]; then
    jq -r '.[]' <<<"$problems" >&2 || exit 1
    fail=1
  fi
}

check_macro_dependencies
members=$(jq -er '
  INDEX(.packages[]; .id) as $packages
  | .workspace_members[] | $packages[.].name // error("missing workspace package")
' "$metadata") || exit 1
while IFS= read -r member; do
  case "$member" in
    pavia-examples | pavia-macros) continue ;;
    *) forbid "$member" pavia-examples ;;
  esac
done <<<"$members"

if [ "$fail" -ne 0 ]; then exit 1; fi
echo "check-deps: ok"
