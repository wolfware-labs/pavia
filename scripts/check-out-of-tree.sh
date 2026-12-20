#!/usr/bin/env bash
set -euo pipefail

usage() {
  cat >&2 <<'EOF'
usage: scripts/check-out-of-tree.sh --from-package --client <tarball> [options]
       scripts/check-out-of-tree.sh --from-registry <version> [options]

Builds the demo server and typechecks the generated client the way code outside this repository
would, from released artifacts and not from the checkout.

  --from-package      packages the publishable crates (cargo package --no-verify), unpacks each one,
                      and builds from them with a [patch.crates-io] entry per crate. --client names
                      the tarball of @pavia/client that pnpm pack made.
  --from-registry V   builds from crates.io and npm at version V: cargo install of the CLI, and
                      npm pack of @pavia/client@V.

Both modes then:

  1. build the example as src/main.rs of a scratch project, copying each sibling folder with
     a mod.rs file declared by a line of the form "mod name;", after comments are removed (a
     block comment opener inside a string literal hides the lines after it, so those folders
     are not copied). The only dependencies are the
     server crate at the exact version and the --with crates, taken with their requirement and
     features from the server crate's dev-dependencies;
  2. install the CLI crate and run its codegen ts command over the manifest file;
  3. unpack the client tarball into a scratch node_modules and typecheck the generated module
     against it with tsc --strict --noEmit.

Options (a later one replaces an earlier one):
  --workspace <Cargo.toml>  the workspace to read (default: Cargo.toml of this repository)
  --crate <name>            the server crate (default: pavia-server)
  --example <file>          the example to build (default: crates/pavia-server/examples/demo.rs)
  --with <a,b>              crates the example uses besides the server crate; empty for none
                            (default: tokio,anyhow)
  --manifest <file>         the manifest to generate from
                            (default: crates/pavia-server/tests/manifest/demo.json)
  --cli <name>              the CLI crate (default: pavia-cli)
  --cli-bin <name>          its binary (default: pavia)
  --tsc <file>              the TypeScript compiler (default: clients/typescript/node_modules/.bin/tsc)

Cargo output is printed only when a step fails. Scratch builds go under the workspace's target
directory (CARGO_TARGET_DIR when set).

Exit status: 0 when every step holds; 1 when one fails; 2 for wrong arguments.
EOF
}

fail() {
  echo "check-out-of-tree: $*" >&2
  exit 1
}

usage_error() {
  echo "check-out-of-tree: $*" >&2
  usage
  exit 2
}

root=$(cd "$(dirname "$0")/.." && pwd)
mode=""
version=""
client=""
workspace=$root/Cargo.toml
crate=pavia-server
example=$root/crates/pavia-server/examples/demo.rs
with="tokio,anyhow"
contract=$root/crates/pavia-server/tests/manifest/demo.json
cli=pavia-cli
cli_bin=pavia
tsc=$root/clients/typescript/node_modules/.bin/tsc

set_mode() {
  [ -z "$mode" ] || [ "$mode" = "$1" ] || usage_error "choose --from-package or --from-registry"
  mode="$1"
}

while [ "$#" -gt 0 ]; do
  case "$1" in
    -h | --help)
      usage
      exit 0
      ;;
    --from-package)
      set_mode package
      shift
      ;;
    --from-registry)
      [ "$#" -ge 2 ] || usage_error "--from-registry needs a version"
      set_mode registry
      version="$2"
      shift 2
      ;;
    --client | --workspace | --crate | --example | --with | --manifest | --cli | --cli-bin | --tsc)
      [ "$#" -ge 2 ] || usage_error "$1 needs a value"
      case "$1" in
        --client) client="$2" ;;
        --workspace) workspace="$2" ;;
        --crate) crate="$2" ;;
        --example) example="$2" ;;
        --with) with="$2" ;;
        --manifest) contract="$2" ;;
        --cli) cli="$2" ;;
        --cli-bin) cli_bin="$2" ;;
        --tsc) tsc="$2" ;;
      esac
      shift 2
      ;;
    *) usage_error "unknown option $1" ;;
  esac
done

[ -n "$mode" ] || usage_error "choose --from-package or --from-registry"
version_pattern='^[0-9]+\.[0-9]+\.[0-9]+(-[0-9A-Za-z-]+(\.[0-9A-Za-z-]+)*)?$'
if [ "$mode" = registry ] && ! [[ $version =~ $version_pattern ]]; then
  usage_error "\"$version\" is not a version"
fi
if [ "$mode" = package ] && [ -z "$client" ]; then
  usage_error "--from-package needs --client <tarball>"
fi

[ -x "$tsc" ] || fail "$tsc is missing: run pnpm install in clients/typescript"
[ -f "$example" ] || fail "$example is missing"
[ -f "$contract" ] || fail "$contract is missing"
[ "$mode" = registry ] || [ -f "$client" ] || fail "$client is missing"

work=$(mktemp -d)
trap 'rm -rf "$work"' EXIT

step() {
  local message="$1"
  shift
  if ! "$@" >"$work/step.log" 2>&1; then
    cat "$work/step.log" >&2
    fail "$message"
  fi
}

cargo metadata --manifest-path "$workspace" --no-deps --format-version 1 >"$work/metadata.json" 2>"$work/step.log" || {
  cat "$work/step.log" >&2
  fail "cargo metadata failed"
}

target=$(jq -r '.target_directory' "$work/metadata.json")
edition=$(jq -r --arg crate "$crate" '.packages[] | select(.name == $crate) | .edition' "$work/metadata.json")
[ -n "$edition" ] || fail "$crate is not in the workspace"
crate_version=$(jq -r --arg crate "$crate" '.packages[] | select(.name == $crate) | .version' "$work/metadata.json")

dependencies=""
IFS=',' read -r -a extra <<<"$with"
for name in "${extra[@]}"; do
  [ -n "$name" ] || continue
  line=$(jq -r --arg crate "$crate" --arg name "$name" '
    .packages[] | select(.name == $crate) | .dependencies[]
    | select(.name == $name and .kind == "dev" and .path == null and .rename == null)
    | "\(.name) = { version = \"\(.req)\", default-features = \(.uses_default_features), features = \(.features | tojson) }"
  ' "$work/metadata.json")
  [ -n "$line" ] || fail "$name is not a dev-dependency of $crate"
  dependencies+="$line"$'\n'
done

: >"$work/config.toml"

if [ "$mode" = package ]; then
  mapfile -t published < <(jq -L "$root/scripts" -r '
    include "publishable";
    .packages | sort_by(.name)[]
    | select(publishable)
    | "\(.name) \(.version)"
  ' "$work/metadata.json")
  [ "${#published[@]}" -gt 0 ] || fail "the workspace has no publishable crate"
  packages=()
  for entry in "${published[@]}"; do
    packages+=(-p "${entry% *}")
  done
  step "cargo package failed" cargo package --manifest-path "$workspace" --locked --allow-dirty --no-verify "${packages[@]}"
  mkdir -p "$work/crates"
  echo '[patch.crates-io]' >"$work/config.toml"
  for entry in "${published[@]}"; do
    name=${entry% *}
    unpacked=$name-${entry#* }
    step "unpacking $unpacked failed" tar -xzf "$target/package/$unpacked.crate" -C "$work/crates"
    echo "$name = { path = \"$work/crates/$unpacked\" }" >>"$work/config.toml"
  done
  pin=$crate_version
  built="packaged"
else
  pin=$version
  built="published"
fi

mkdir -p "$work/app/src"
cp "$example" "$work/app/src/main.rs"
examples=$(dirname "$example")
names=$(LC_ALL=C awk '
  {
    line = ""
    i = 1
    n = length($0)
    while (i <= n) {
      pair = substr($0, i, 2)
      if (pair == "/*") {
        if (depth == 0) line = line " "
        depth++
        i += 2
      } else if (depth > 0 && pair == "*/") {
        depth--
        i += 2
      } else if (depth == 0 && pair == "//") {
        line = line substr($0, i)
        break
      } else {
        if (depth == 0) line = line substr($0, i, 1)
        i++
      }
    }
    print line
  }
' "$example" | LC_ALL=C sed -nE 's/^[[:space:]]*mod[[:space:]]+([A-Za-z_][A-Za-z0-9_]*)[[:space:]]*;[[:space:]]*$/\1/p')
for name in $names; do
  dir=$examples/$name
  [ -f "$dir/mod.rs" ] || continue
  cp -R "$dir" "$work/app/src/" || fail "copying $dir failed"
done
cat >"$work/app/Cargo.toml" <<EOF
[package]
name = "out-of-tree-app"
version = "0.0.0"
edition = "$edition"
publish = false

[workspace]

[dependencies]
$crate = "=$pin"
$dependencies
EOF

step "the example does not build from the $built crates" \
  cargo build --manifest-path "$work/app/Cargo.toml" --config "$work/config.toml" --target-dir "$target/out-of-tree-app"

if [ "$mode" = package ]; then
  cli_version=$(jq -r --arg cli "$cli" '.packages[] | select(.name == $cli) | .version' "$work/metadata.json")
  [ -n "$cli_version" ] || fail "$cli is not in the workspace"
  step "installing $cli from the packaged crates failed" \
    cargo install --path "$work/crates/$cli-$cli_version" --root "$work/install" --config "$work/config.toml" --target-dir "$target/out-of-tree-cli"
else
  step "installing $cli from crates.io failed" \
    cargo install "$cli" --version "=$version" --root "$work/install" --target-dir "$target/out-of-tree-cli"
fi

step "$cli_bin codegen ts failed" "$work/install/bin/$cli_bin" codegen ts "$contract" --out "$work/ts/generated"

if [ "$mode" = registry ]; then
  mkdir -p "$work/npm"
  step "npm pack of @pavia/client@$version failed" npm pack "@pavia/client@$version" --pack-destination "$work/npm"
  client=$(find "$work/npm" -name '*.tgz' | head -n 1)
  [ -n "$client" ] || fail "npm pack of @pavia/client@$version made no tarball"
fi

mkdir -p "$work/ts/node_modules/@pavia/client"
step "unpacking $client failed" tar -xzf "$client" --strip-components=1 -C "$work/ts/node_modules/@pavia/client"
cat >"$work/ts/tsconfig.json" <<'EOF'
{
  "compilerOptions": {
    "strict": true,
    "noEmit": true,
    "target": "es2023",
    "lib": ["es2023", "dom"],
    "module": "esnext",
    "moduleResolution": "bundler",
    "skipLibCheck": true,
    "types": []
  },
  "include": ["generated"]
}
EOF

step "the generated client does not typecheck" "$tsc" -p "$work/ts/tsconfig.json"
echo "check-out-of-tree: ok"
