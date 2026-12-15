#!/usr/bin/env bash
set -euo pipefail

usage() {
  cat >&2 <<'EOF'
usage: scripts/check-package.sh

Checks that the publishable crates of the workspace can be packaged for crates.io. A crate is
publishable unless its manifest says publish = false. Every publishable crate must have:

  - a description, a license, categories and a homepage distinct from its repository;
  - documentation at https://docs.rs/<name> for a library or proc macro, and no docs.rs link for a binary-only crate;
  - one to five keywords, each at most 20 characters long;
  - the files LICENSE-MIT, LICENSE-APACHE and NOTICE in its folder (a symlink must resolve);
  - a version on each normal or build dependency on a workspace crate, and no such dependency on
    a crate that is not published;
  - no dev-dependency on a workspace crate with a version when that crate depends back on it,
    since cargo then cannot find the crate while packaging.

Then it runs cargo package --locked over every publishable crate, which builds each package from
its own files. Cargo's output is printed only when that fails.

Run it from the repository root. CHECK_PACKAGE_MANIFEST, when set, names the Cargo.toml of the
workspace to check (passed to cargo as --manifest-path); scripts/test-check-package.sh uses it.

Exit status: 0 when every check holds; 1 when a check fails, cargo metadata fails or cargo package
fails.
EOF
}

case "${1:-}" in
  -h | --help)
    usage
    exit 0
    ;;
esac

scripts_dir=$(cd "$(dirname "$0")" && pwd)
manifest=()
if [ -n "${CHECK_PACKAGE_MANIFEST:-}" ]; then
  manifest=(--manifest-path "$CHECK_PACKAGE_MANIFEST")
fi

work=$(mktemp -d)
trap 'rm -rf "$work"' EXIT

if ! cargo metadata "${manifest[@]}" --no-deps --format-version 1 >"$work/metadata.json" 2>"$work/errors"; then
  cat "$work/errors" >&2
  echo "check-package: cargo metadata failed" >&2
  exit 1
fi

problems=$(jq -L "$scripts_dir" -r '
  include "publishable";
  def blank: . == null or . == "";
  . as $metadata
  | ($metadata.packages | map({ key: .name, value: . }) | from_entries) as $by
  | def reached($start):
      { seen: [], todo: [$start] }
      | until(
          .todo | length == 0;
          .todo[0] as $name
          | .todo |= .[1:]
          | if .seen | index($name) then .
            else
              .seen += [$name]
              | .todo += [($by[$name].dependencies // [])[] | select(.kind != "dev" and .path != null) | .name]
            end
        )
      | .seen;
  $metadata.packages
  | sort_by(.name)
  | map(select(publishable))[]
  | . as $package
  | ([.targets[].kind[]] | any(. == "lib" or . == "rlib" or . == "proc-macro")) as $library
  | (
      (if .description | blank then "\(.name) has no description" else empty end),
      (if (.license | blank) and (.license_file | blank) then "\(.name) has no license" else empty end),
      (if (.keywords | length) == 0 then "\(.name) has no keywords" else empty end),
      (if (.keywords | length) > 5 then "\(.name) has more than 5 keywords" else empty end),
      (if any(.keywords[]; length > 20) then "\(.name) has a keyword longer than 20 characters" else empty end),
      (if (.categories | length) == 0 then "\(.name) has no categories" else empty end),
      (if .homepage | blank then "\(.name) has no homepage" else empty end),
      (if $library and .documentation != "https://docs.rs/\(.name)" then "\(.name) needs documentation https://docs.rs/\(.name)" else empty end),
      (if ($library | not) and ((.documentation // "") | test("^https?://docs\\.rs([/:?#]|$)"; "i"))
       then "\(.name) has no library, so docs.rs has no page for it" else empty end),
      (if .homepage != null and .homepage == .repository then "\(.name) has a homepage that repeats its repository" else empty end),
      (
        .dependencies[]
        | select(.path != null and $by[.name] != null)
        | if .kind == "dev" then
            if .req != "*" and (reached(.name) | index($package.name)) then
              "\($package.name) dev-depends on \(.name) with a version, and \(.name) depends on \($package.name)"
            else empty end
          elif ($by[.name] | publishable | not) then
            "\($package.name) depends on \(.name), which is not published"
          elif .req == "*" then
            "\($package.name) depends on \(.name) without a version"
          else empty end
      )
    )
' "$work/metadata.json")

fail=0
if [ -n "$problems" ]; then
  while IFS= read -r problem; do
    echo "check-package: $problem" >&2
  done <<<"$problems"
  fail=1
fi

publishable=()
while IFS=$'\t' read -r name directory; do
  publishable+=("$name")
  for file in LICENSE-MIT LICENSE-APACHE NOTICE; do
    if [ ! -f "$directory/$file" ]; then
      echo "check-package: $name lacks $file" >&2
      fail=1
    fi
  done
done < <(jq -L "$scripts_dir" -r '
  include "publishable";
  .packages
  | sort_by(.name)[]
  | select(publishable)
  | [.name, (.manifest_path | sub("/Cargo.toml$"; ""))]
  | @tsv
' "$work/metadata.json")

if [ "$fail" -ne 0 ]; then exit 1; fi

[ "${#publishable[@]}" -gt 0 ] || {
  echo "check-package: the workspace has no publishable crate" >&2
  exit 1
}

packages=()
for name in "${publishable[@]}"; do
  packages+=(-p "$name")
done

if ! cargo package "${manifest[@]}" --locked --allow-dirty "${packages[@]}" >"$work/package.log" 2>&1; then
  cat "$work/package.log" >&2
  echo "check-package: cargo package failed" >&2
  exit 1
fi
echo "check-package: ok"
