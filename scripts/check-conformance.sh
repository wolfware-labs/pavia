#!/usr/bin/env bash
set -euo pipefail

usage() {
  cat >&2 <<'EOF'
usage: scripts/check-conformance.sh [-h] <new absolute evidence directory>

Collect fresh server and client results and compare them with the claims and README.
EOF
}

report() {
  echo "check-conformance: $*" >&2
}

fail() {
  report "$1"
  exit "${2:-1}"
}

if (( $# == 1 )); then
  case $1 in
    -h | --help) usage; exit 0 ;;
  esac
fi

if (( $# != 1 )) || [[ $1 != /* || -e $1 || -L $1 ]]; then
  usage
  fail "expected one new absolute evidence directory" 2
fi

out=$1
mkdir -- "$out" || fail "cannot create $out"
scripts=$(cd "$(dirname "$0")" && pwd) || fail "cannot locate scripts"
cd "$scripts/.." || fail "cannot enter the repository"
unset PAVIA_CONFORMANCE_SERVER PAVIA_UPDATE_MANIFEST PAVIA_UPDATE_GENERATED
unset PAVIA_TS_PEER_URL PAVIA_E2E_PAGE_URL PLAYWRIGHT_JSON_OUTPUT_FILE PLAYWRIGHT_JSON_OUTPUT_DIR PLAYWRIGHT_JSON_OUTPUT_NAME

require_report() {
  if [[ ! -s $1 || ! -f $1 || -L $1 ]]; then
    fail "missing or invalid report: $1"
  fi
}

PAVIA_CONFORMANCE_SERVER="$out/server.json" cargo test --locked -p pavia-server --test conformance record_scripts -- --exact
require_report "$out/server.json"
(
  cd clients/typescript
  corepack pnpm exec vitest run packages/client/test/conformance.test.ts --reporter=json --outputFile="$out/client.json"
  require_report "$out/client.json"
  cd packages/e2e
  PLAYWRIGHT_JSON_OUTPUT_FILE="$out/browser-list.json" corepack pnpm exec playwright test --list --reporter=json
  require_report "$out/browser-list.json"
  PLAYWRIGHT_JSON_OUTPUT_FILE="$out/browser.json" corepack pnpm run e2e --reporter=list,json
  require_report "$out/browser.json"
)
node scripts/conformance.mjs "$out"
