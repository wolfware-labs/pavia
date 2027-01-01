#!/usr/bin/env bash
set -euo pipefail

if (( $# == 0 )); then
  validator=(uvx --offline --from check-jsonschema==0.38.2 check-jsonschema)
elif (( $# == 1 )) && [[ $1 == --ci ]]; then
  validator=(pipx run --spec "${CHECK_JSONSCHEMA:?}" check-jsonschema)
else
  echo "usage: $0 [--ci]" >&2
  exit 2
fi

schema=vectors/schema/scripts.schema.json
"${validator[@]}" --check-metaschema "$schema"
work=$(mktemp -d)
trap 'rm -rf "$work"' EXIT
missing=vectors/schema/invalid/scripts-missing-levels.json
unknown=vectors/schema/invalid/scripts-unknown-level.json
failed=0

function check_case {
  local file=$1 expected=$2 output code=0
  output=$("${validator[@]}" --schemafile "$schema" "$file" 2>&1) || code=$?
  if [[ -z $expected && $code == 0 ]]; then
    return
  fi
  if [[ -n $expected && $code == 1 && $output == *"$expected"* ]]; then
    return
  fi
  printf '%s expected %s, got exit %s\n%s\n' "$file" "${expected:-valid}" "$code" "$output" >&2
  failed=1
}

function with_levels {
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
