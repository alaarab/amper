#!/usr/bin/env bash
# Print a shipped file's size and fail when it is over its budget.
# Usage: ci/size-budget.sh LABEL FILE MAX_BYTES
set -euo pipefail
label=$1 file=$2 budget=$3
size=$(stat --format=%s "$file")
echo "$label: $size bytes (budget $budget)"
if (( size > budget )); then
  echo "$label is over its size budget by $(( size - budget )) bytes" >&2
  exit 1
fi
