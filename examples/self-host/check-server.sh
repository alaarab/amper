#!/usr/bin/env bash
set -euo pipefail
cd "$(dirname "$0")/../.."
target=()
if [[ -n "${2:-}" ]]; then target=(--target "$2"); fi
tree=$(cargo tree --locked -p "${1:-amper_server}" --no-default-features --edges normal,build --prefix none "${target[@]}")
names=$(paste -sd '|' crates/amper_tools/src/client-dependencies.txt)
if grep -E "^($names)([-_ ]|$)" <<<"$tree"; then
  echo 'Unexpected client dependencies in the server build' >&2
  exit 1
fi
