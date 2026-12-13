#!/usr/bin/env bash
set -euo pipefail

usage() {
  cat >&2 <<'USAGE'
usage: scripts/demo.sh

Starts the demo: the Rust server (crates/pavia-server/examples/demo.rs) on a port the operating system picks,
then serves the page of clients/typescript/packages/demo on one address that also proxies /rt to the server.
Vite prints that address. Ctrl-C or SIGTERM stops both.

Run `pnpm install` in clients/typescript first, with pnpm 12 first on PATH (see its package.json).

Environment:
  PAVIA_DEMO_PORT  the port of the page, 0 (any free port) when unset
  CARGO_TARGET_DIR where cargo builds the server, as for any cargo run
USAGE
}

fail() {
  echo "demo: $*" >&2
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
package=$root/clients/typescript/packages/demo
[ -d "$package/node_modules" ] || fail "$package/node_modules is missing: run pnpm install in clients/typescript"

work=$(mktemp -d)
server_log=$work/server.log
: >"$server_log"
server_pid=""
preview_pid=""

stop() {
  trap - EXIT
  [ -z "$preview_pid" ] || kill -- "-$preview_pid" 2>/dev/null || true
  [ -z "$server_pid" ] || kill -- "-$server_pid" 2>/dev/null || true
  rm -rf "$work"
}
trap stop EXIT
trap 'exit 130' INT
trap 'exit 143' TERM

set -m

(cd "$root" && PAVIA_ADDR=127.0.0.1:0 exec cargo run --locked --quiet -p pavia-server --example demo) >"$server_log" 2>&1 &
server_pid=$!

deadline=$((SECONDS + 300))
while :; do
  address=$(sed -n 's|^listening \(ws://[0-9.]*:[0-9]*\)/rt$|\1|p' "$server_log" | head -n 1)
  [ -z "$address" ] || break
  kill -0 "$server_pid" 2>/dev/null || {
    cat "$server_log" >&2
    fail "the server stopped before it listened"
  }
  [ "$SECONDS" -lt "$deadline" ] || {
    cat "$server_log" >&2
    fail "the server did not listen within 300 s"
  }
  sleep 0.2
done

cd "$package"
pnpm exec vite build --outDir "$work/dist" --emptyOutDir >&2 || fail "vite build failed"
PAVIA_DEMO_SERVER=$address pnpm exec vite preview --outDir "$work/dist" --host 127.0.0.1 --port "${PAVIA_DEMO_PORT:-0}" --strictPort &
preview_pid=$!
wait "$preview_pid"
