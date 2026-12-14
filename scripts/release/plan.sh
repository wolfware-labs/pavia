#!/usr/bin/env bash
set -euo pipefail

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
