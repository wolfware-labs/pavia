#!/usr/bin/env bash
set -euo pipefail

usage() {
  cat >&2 <<'EOF'
usage: scripts/test-script-levels.sh [-h | --ci]

Check the script level schema and its fixtures. Use --ci with CHECK_JSONSCHEMA and pipx.
EOF
}

report() {
  echo "test-script-levels: $*" >&2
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

if (( $# == 0 )); then
  validator=(uvx --offline --from check-jsonschema==0.38.2 check-jsonschema)
elif (( $# == 1 )) && [[ $1 == --ci ]]; then
  [[ -n ${CHECK_JSONSCHEMA:-} ]] || fail "set CHECK_JSONSCHEMA for --ci"
  validator=(pipx run --spec "$CHECK_JSONSCHEMA" check-jsonschema)
else
  usage
  fail "expected no arguments or --ci" 2
fi

scripts=$(cd "$(dirname "$0")" && pwd) || fail "cannot locate scripts"
cd "$scripts/.." || fail "cannot enter the repository"
schema=vectors/schema/scripts.schema.json
"${validator[@]}" --check-metaschema "$schema" || fail "cannot validate $schema" "$?"
work=$(mktemp -d) || fail "cannot create a temporary directory"
trap 'rm -rf "$work"' EXIT
missing=vectors/schema/invalid/scripts-missing-levels.json
unknown=vectors/schema/invalid/scripts-unknown-level.json
failed=0

check_case() {
  local file=$1 expected=$2 output code=0
  output=$("${validator[@]}" --schemafile "$schema" "$file" 2>&1) || code=$?
  if [[ -z $expected && $code == 0 ]]; then
    return
  fi
  if [[ -n $expected && $code == 1 && $output == *"$expected"* ]]; then
    return
  fi
  report "$file expected ${expected:-valid}, got exit $code"
  report "$output"
  failed=1
}

with_levels() {
  local file=$work/$1.json
  sed "s/\"id\":/\"levels\": $2, \"id\":/" "$missing" >"$file"
  check_case "$file" "$3"
}

check_case "$missing" "'levels' is a required property"
check_case "$unknown" "'Unknown' is not one of"
with_levels single '["Core"]' ''
with_levels multiple '["Streaming", "Server calls"]' ''
with_levels reversed '["Server calls", "Streaming"]' ''
with_levels scalar '"Core"' "is not of type 'array'"
with_levels empty '[]' 'should be non-empty'
with_levels duplicate '["Core", "Core"]' 'has non-unique elements'
with_levels lowercase '["core"]' "'core' is not one of"
with_levels whitespace '["Core "]' "'Core ' is not one of"
exit "$failed"
