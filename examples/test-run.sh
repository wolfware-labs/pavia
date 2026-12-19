#!/usr/bin/env bash
set -euo pipefail

script=$(realpath "$(dirname "$0")/run.sh")
work=$(mktemp -d)
trap 'rm -rf "$work"' EXIT

expect() {
  local name=$1 want=$2 message=$3 code=0
  shift 3
  bash "$@" >"$work/output" 2>&1 || code=$?
  if [ "$code" -ne "$want" ] || ! grep -Fq "$message" "$work/output"; then
    echo "test-run: $name expected exit $want and '$message', got $code" >&2
    cat "$work/output" >&2
    exit 1
  fi
  echo "test-run: ok: $name"
}

expect help 0 "usage: bash examples/run.sh <upload|chat|dashboard>" "$script" -h
expect missing 2 "usage: bash examples/run.sh" "$script"
expect unknown 2 "usage: bash examples/run.sh" "$script" unknown
expect extra 2 "usage: bash examples/run.sh" "$script" upload extra

mkdir -p "$work/examples" "$work/clients/typescript"
cp "$script" "$work/examples/run.sh"
expect dependencies 1 "run pnpm install in clients/typescript" "$work/examples/run.sh" upload
expect chat-dependencies 1 "run pnpm install in clients/typescript" "$work/examples/run.sh" chat
expect dashboard-dependencies 1 "run pnpm install in clients/typescript" "$work/examples/run.sh" dashboard
