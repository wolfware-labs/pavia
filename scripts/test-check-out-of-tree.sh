#!/usr/bin/env bash
set -euo pipefail

usage() {
  cat >&2 <<'EOF'
usage: scripts/test-check-out-of-tree.sh

Tests scripts/check-out-of-tree.sh --from-package against throwaway workspaces, without the network.

  1. builds a workspace in a temporary folder with a server crate that depends on a core crate, an example
     of the server crate, a stand-in pavia-cli whose pavia command copies the manifest it is given to
     contract.ts, and a stand-in @pavia/client tarball, and expects check-out-of-tree.sh to pass with
     "check-out-of-tree: ok" for both a single file and an example with two sibling modules;
  2. expects exit 1 naming the crate when the example imports a crate the scratch project does not list;
  3. expects exit 1 with a tsc error when the generated file misuses a type of the stand-in client;
  4. expects exit 1 for a --with crate that is not a dev-dependency of the server crate, and for a tsc that
     is missing;
  5. expects exit 2 with the usage for wrong arguments;
  6. expects exit 1 when an example reads a sibling folder it did not declare as a module;
  7. expects exit 1 with a compiler error when a declared module has no sibling folder;
  8. expects exit 1 when a probe reads a folder named only in a commented-out declaration, in
     a declaration with a trailing comment, or in a declaration inside a block comment (one line,
     several lines, nested, or closed on the declaration's own line);
  9. expects a declaration that follows a closed block comment on the same line to copy its folder, and
     a block comment opener inside a string literal to copy nothing.

The temporary folder is removed on exit. The TypeScript compiler is the one of clients/typescript
(run pnpm install there first).

Exit status: 0 when every case holds; 2 for wrong arguments; 1 for any other failure.
EOF
}

fail() {
  echo "test-check-out-of-tree: $*" >&2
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

root=$(cd "$(dirname "$0")/.." && pwd)
script=$root/scripts/check-out-of-tree.sh
tsc=$root/clients/typescript/node_modules/.bin/tsc
[ -x "$tsc" ] || fail "$tsc is missing: run pnpm install in clients/typescript"
export CARGO_NET_OFFLINE=true

work=$(mktemp -d)
trap 'rm -rf "$work"' EXIT
export CARGO_TARGET_DIR=${CARGO_TARGET_DIR:-$work/target}

template=$work/template
mkdir -p "$template/crates/fixture-core/src" "$template/crates/fixture-server/src" "$template/crates/pavia-cli/src"
cat >"$template/Cargo.toml" <<'EOF'
[workspace]
resolver = "3"
members = ["crates/*"]
EOF

manifest() {
  local name="$1" dependencies="$2"
  cat <<EOF
[package]
name = "$name"
version = "0.0.0"
edition = "2024"
description = "A crate of the throwaway workspace"
license = "MIT OR Apache-2.0"
repository = "https://example.com/repository"

[dependencies]
$dependencies
EOF
}

manifest fixture-core "" >"$template/crates/fixture-core/Cargo.toml"
echo 'pub fn base() -> u32 { 41 }' >"$template/crates/fixture-core/src/lib.rs"
manifest fixture-server 'fixture-core = { path = "../fixture-core", version = "0.0.0" }' >"$template/crates/fixture-server/Cargo.toml"
echo 'pub fn answer() -> u32 { fixture_core::base() + 1 }' >"$template/crates/fixture-server/src/lib.rs"
{
  manifest pavia-cli 'fixture-core = { path = "../fixture-core", version = "0.0.0" }'
  printf '\n[[bin]]\nname = "pavia"\npath = "src/main.rs"\n'
} >"$template/crates/pavia-cli/Cargo.toml"
cat >"$template/crates/pavia-cli/src/main.rs" <<'EOF'
use std::{env, fs, path::Path};

fn main() {
  let args: Vec<String> = env::args().collect();
  assert_eq!(fixture_core::base(), 41);
  assert_eq!(&args[1..3], ["codegen", "ts"]);
  assert_eq!(args[4], "--out");
  let out = Path::new(&args[5]);
  fs::create_dir_all(out).unwrap();
  fs::copy(&args[3], out.join("contract.ts")).unwrap();
}
EOF

examples=$work/examples
mkdir -p "$examples"
cat >"$examples/good.rs" <<'EOF'
fn main() {
  println!("{}", fixture_server::answer());
}
EOF
modules=$examples/with-module
mkdir -p "$modules/browser" "$modules/other_mod" "$modules/unused"
cat >"$modules/main.rs" <<'EOF'
mod browser;
mod  other_mod ;

fn main() {
  println!("{}", browser::answer() + other_mod::answer());
}
EOF
echo 'pub use fixture_server::answer;' >"$modules/browser/mod.rs"
printf '%s\n' 'mod nested;' 'pub use nested::answer;' >"$modules/other_mod/mod.rs"
echo 'pub use fixture_server::answer;' >"$modules/other_mod/nested.rs"
echo 'pub use fixture_server::answer;' >"$modules/unused/mod.rs"
cp "$modules/main.rs" "$modules/probe.rs"
echo 'const _: &str = include_str!("unused/mod.rs");' >>"$modules/probe.rs"
echo '// mod unused;' | cat - "$modules/probe.rs" >"$modules/probe-comment.rs"
echo 'mod unused; // a note' | cat - "$modules/probe.rs" >"$modules/probe-trailing.rs"
printf '%s\n' '/*' 'mod unused;' '*/' | cat - "$modules/probe.rs" >"$modules/probe-block.rs"
echo '/* mod unused; */' | cat - "$modules/probe.rs" >"$modules/probe-block-line.rs"
echo '/* /* */ mod unused; */' | cat - "$modules/probe.rs" >"$modules/probe-block-nested.rs"
printf '%s\n' '/* a note' 'mod unused; */' | cat - "$modules/probe.rs" >"$modules/probe-block-end.rs"
echo '/* a note */ mod unused;' | cat - "$modules/probe.rs" >"$modules/declared-after-block.rs"
printf '%s\n' '/* a note' 'over two lines */ mod unused;' | cat - "$modules/probe.rs" >"$modules/declared-after-span.rs"
printf '%s\n' 'mod absent;' 'fn main() {}' >"$modules/missing.rs"
printf '%s\n' 'const _: &str = "/*";' 'mod unused;' 'fn main() {}' >"$modules/quoted-opener.rs"
cat >"$examples/unlisted.rs" <<'EOF'
use omega::thing;

fn main() {
  println!("{}", fixture_server::answer());
  thing();
}
EOF

contracts=$work/contracts
mkdir -p "$contracts"
cat >"$contracts/good.ts" <<'EOF'
import { connect } from "@pavia/client";

export const pending: Promise<number> = connect("ws://localhost");
EOF
cat >"$contracts/bad.ts" <<'EOF'
import { connect } from "@pavia/client";

export const pending: string = connect("ws://localhost");
EOF

client=$work/client
mkdir -p "$client/package"
cat >"$client/package/package.json" <<'EOF'
{
  "name": "@pavia/client",
  "version": "0.0.0",
  "type": "module",
  "types": "./index.d.ts",
  "exports": { ".": { "types": "./index.d.ts" } }
}
EOF
echo 'export declare function connect(url: string): Promise<number>;' >"$client/package/index.d.ts"
tar -czf "$work/client.tgz" -C "$client" package

copy() {
  local name="$1"
  cp -R "$template" "$work/$name"
  cargo generate-lockfile --offline --manifest-path "$work/$name/Cargo.toml" >/dev/null 2>&1
  printf '%s\n' "$work/$name"
}

run() {
  status=0
  CARGO_TERM_COLOR=never NO_COLOR=1 "$script" "$@" >"$work/stdout" 2>"$work/stderr" || status=$?
  stdout=$(cat "$work/stdout")
  stderr=$(cat "$work/stderr")
}

check_args() {
  local workspace="$1" example="$2" contract="$3"
  shift 3
  run --from-package --client "$work/client.tgz" --workspace "$workspace/Cargo.toml" --crate fixture-server \
    --example "$example" --with "" --manifest "$contract" --tsc "$tsc" "$@"
}

expect() {
  local case="$1" want_status="$2" want_stdout="$3" want_stderr="$4"
  if [ "$status" -ne "$want_status" ] || [ "$stdout" != "$want_stdout" ] || [ "$stderr" != "$want_stderr" ]; then
    {
      echo "test-check-out-of-tree: $case"
      echo "  want exit $want_status, stdout [$want_stdout], stderr [$want_stderr]"
      echo "  got  exit $status, stdout [$stdout], stderr [$stderr]"
    } >&2
    failures=$((failures + 1))
  else
    echo "test-check-out-of-tree: ok: $case"
  fi
}

expect_failure() {
  local case="$1" want_last="$2" want_text="$3"
  local last
  last=$(tail -n 1 "$work/stderr")
  if [ "$status" -ne 1 ] || [ -n "$stdout" ] || [ "$last" != "$want_last" ] || ! grep -qF -- "$want_text" "$work/stderr"; then
    {
      echo "test-check-out-of-tree: $case"
      echo "  want exit 1, stdout [], stderr ending [$want_last] and holding [$want_text]"
      echo "  got  exit $status, stdout [$stdout], stderr [$stderr]"
    } >&2
    failures=$((failures + 1))
  else
    echo "test-check-out-of-tree: ok: $case"
  fi
}

failures=0

clean=$(copy clean)
check_args "$clean" "$examples/good.rs" "$contracts/good.ts"
expect "a server crate that builds and a client that typechecks pass" 0 "check-out-of-tree: ok" ""

with_module=$(copy with-module)
check_args "$with_module" "$modules/main.rs" "$contracts/good.ts"
expect "an example with two sibling modules builds" 0 "check-out-of-tree: ok" ""

for probe in probe.rs probe-comment.rs probe-trailing.rs probe-block.rs probe-block-line.rs probe-block-nested.rs probe-block-end.rs; do
  check_args "$with_module" "$modules/$probe" "$contracts/good.ts"
  expect_failure "$probe leaves the unused sibling folder out of the scratch project" \
    "check-out-of-tree: the example does not build from the packaged crates" "unused/mod.rs"
done

for declared in declared-after-block.rs declared-after-span.rs; do
  check_args "$with_module" "$modules/$declared" "$contracts/good.ts"
  expect "$declared copies the sibling folder it declares after a comment" 0 "check-out-of-tree: ok" ""
done

check_args "$with_module" "$modules/quoted-opener.rs" "$contracts/good.ts"
expect_failure "a block comment opener inside a string copies nothing" \
  "check-out-of-tree: the example does not build from the packaged crates" 'error[E0583]: file not found for module `unused`'

check_args "$with_module" "$modules/missing.rs" "$contracts/good.ts"
expect_failure "rustc reports a declared module with no sibling folder" \
  "check-out-of-tree: the example does not build from the packaged crates" 'error[E0583]: file not found for module `absent`'

empty_list=$(copy empty-list)
mkdir -p "$empty_list/crates/internal/src"
manifest internal "" | sed '/^edition = /a publish = []\nreadme = "missing.md"' >"$empty_list/crates/internal/Cargo.toml"
: >"$empty_list/crates/internal/src/lib.rs"
cargo generate-lockfile --offline --manifest-path "$empty_list/Cargo.toml"
check_args "$empty_list" "$examples/good.rs" "$contracts/good.ts"
expect "a crate with an empty publish list is skipped" 0 "check-out-of-tree: ok" ""

unlisted=$(copy unlisted)
check_args "$unlisted" "$examples/unlisted.rs" "$contracts/good.ts"
expect_failure "an example that imports an unlisted crate fails naming it" \
  "check-out-of-tree: the example does not build from the packaged crates" "omega"

misuse=$(copy misuse)
check_args "$misuse" "$examples/good.rs" "$contracts/bad.ts"
expect_failure "a generated file that misuses the client's types fails in tsc" \
  "check-out-of-tree: the generated client does not typecheck" "error TS2322"

absent_with=$(copy absent-with)
run --from-package --client "$work/client.tgz" --workspace "$absent_with/Cargo.toml" --crate fixture-server \
  --example "$examples/good.rs" --with nothere --manifest "$contracts/good.ts" --tsc "$tsc"
expect "a --with crate that the server crate does not dev-depend on fails" 1 "" \
  "check-out-of-tree: nothere is not a dev-dependency of fixture-server"

no_tsc=$(copy no-tsc)
check_args "$no_tsc" "$examples/good.rs" "$contracts/good.ts" --tsc "$work/absent-tsc"
expect "a missing tsc fails" 1 "" \
  "check-out-of-tree: $work/absent-tsc is missing: run pnpm install in clients/typescript"

no_mode=$(copy no-mode)
run --workspace "$no_mode/Cargo.toml"
stderr=$(head -n 1 "$work/stderr")
expect "no mode is a usage error" 2 "" "check-out-of-tree: choose --from-package or --from-registry"

run --from-package --from-registry 0.0.0
stderr=$(head -n 1 "$work/stderr")
expect "both modes are a usage error" 2 "" "check-out-of-tree: choose --from-package or --from-registry"

run --from-package
stderr=$(head -n 1 "$work/stderr")
expect "--from-package without --client is a usage error" 2 "" "check-out-of-tree: --from-package needs --client <tarball>"

run --from-registry
stderr=$(head -n 1 "$work/stderr")
expect "--from-registry without a version is a usage error" 2 "" "check-out-of-tree: --from-registry needs a version"

for bad in 1.0 v0.1.0 0.1.0+meta "" "0.1.0 -x"; do
  run --from-registry "$bad"
  stderr=$(head -n 1 "$work/stderr")
  expect "--from-registry $(printf '%q' "$bad") is a usage error" 2 "" "check-out-of-tree: \"$bad\" is not a version"
  grep -q '^usage: scripts/check-out-of-tree.sh' "$work/stderr" || failures=$((failures + 1))
done

run --frobnicate
stderr=$(head -n 1 "$work/stderr")
expect "an unknown option is a usage error" 2 "" "check-out-of-tree: unknown option --frobnicate"

[ "$failures" -eq 0 ] || fail "$failures case(s) failed"
echo "test-check-out-of-tree: ok"
