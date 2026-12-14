#!/usr/bin/env bash
set -euo pipefail

usage() {
  cat >&2 <<'EOF'
usage: scripts/release/plan.sh <branch>

Compute the next release with pushes redirected to a local mirror.
EOF
}

fail() {
  echo "plan: $*" >&2
  exit 1
}

case "${1:-}" in
  -h | --help) usage; exit 0 ;;
esac
[ "$#" -eq 1 ] || { usage; exit 2; }

[ -d "${RUNNER_TEMP:-}" ] || fail "RUNNER_TEMP must name a directory"
mirror=$(mktemp -d "$RUNNER_TEMP/release-plan.XXXXXX")
trap 'rm -rf "$mirror"' EXIT
git clone --quiet --bare . "$mirror"
GIT_CONFIG_VALUE_0=$(git remote get-url origin)
export GIT_CONFIG_COUNT=2
export GIT_CONFIG_KEY_0="url.file://$mirror.pushInsteadOf"
export GIT_CONFIG_VALUE_0
export GIT_CONFIG_KEY_1=credential.https://github.com.helper
export GIT_CONFIG_VALUE_1='!gh auth git-credential'
GITHUB_REF="refs/heads/$1" node scripts/release/next.mjs --branch "$1"
