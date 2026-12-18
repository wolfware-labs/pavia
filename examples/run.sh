#!/usr/bin/env bash
set -euo pipefail

usage() {
  cat >&2 <<'USAGE'
usage: bash examples/run.sh <upload|chat|dashboard>

Build the page and start the example on a free loopback port.
Open the printed URL. Ctrl-C stops the server.
USAGE
}

fail() {
  echo "examples: $*" >&2
  exit 1
}

case "${1:-}" in
  -h | --help)
    usage
    exit 0
    ;;
  upload | chat | dashboard) ;;
  *)
    usage
    exit 2
    ;;
esac
[ "$#" -eq 1 ] || {
  usage
  exit 2
}

name=$1
root=$(cd "$(dirname "$0")/.." && pwd)
cd "$root"
[ -d clients/typescript/node_modules ] && [ -d "examples/$name/web/node_modules" ] ||
  fail "dependencies are missing, run pnpm install in clients/typescript"

work=$(mktemp -d)
server_pid=""

stop() {
  trap - EXIT
  if [ -n "$server_pid" ]; then
    kill -- "-$server_pid" 2>/dev/null || true
    wait "$server_pid" 2>/dev/null || true
  fi
  rm -rf "$work"
}
trap stop EXIT
trap 'exit 130' INT
trap 'exit 143' TERM

(cd clients/typescript && pnpm --filter "@pavia/$name-app" --fail-if-no-match exec vite build \
  --outDir "$work/dist" --emptyOutDir) >&2 ||
  fail "could not build the $name page"

: >"$work/server.log"
set -m
cargo run --locked --quiet -p pavia-examples --example "$name" -- "$work/dist" >"$work/server.log" &
server_pid=$!
deadline=$((SECONDS + 300))
while :; do
  if grep -Eq '^listening http://127\.0\.0\.1:[0-9]+/$' "$work/server.log"; then
    cat "$work/server.log"
    break
  fi
  kill -0 "$server_pid" 2>/dev/null || fail "the server stopped before it listened"
  [ "$SECONDS" -lt "$deadline" ] || fail "the server did not listen within 300 s"
  sleep 0.2
done
wait "$server_pid"
