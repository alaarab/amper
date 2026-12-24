#!/usr/bin/env bash
# Run from the engine root on Linux with a freshly built amper CLI.
set -euo pipefail
read -r -a queue <<< "${AMPER_HEAVY:-}"
if (( ${#queue[@]} )); then queue+=(--); fi
amper=$(realpath "${AMPER_BIN:-target/debug/amper}")
mkdir -p .scratch
root=$(mktemp -d "$PWD/.scratch/relocate.XXXXXXXX")
trap 'rm -rf "$root"' EXIT
"$amper" new race --template multiplayer --folder "$root"
target=${CARGO_TARGET_DIR:-$PWD/target}
"${queue[@]}" nice env CARGO_TARGET_DIR="$target" scripts/with-sccache cargo build \
  -p starter --manifest-path "$root/race/Cargo.toml"
(cd "$root/race" && "$amper" export linux --from "$target/debug/starter")
mv "$root/race/build/linux" "$root/install"
mv "$root/race/assets" "$root/hidden"
cd "$root"
lock=()
runner=${FANOUT:-${AMPER_LOCK_RUNNER:-}}
if [[ -x "$runner" ]]; then lock=("$runner" lock test --); fi
timeout -k 5 900 "${lock[@]}" \
  timeout 90 ./install/game --headless > launch.log || {
  result=$?
  if [[ $result == 124 ]]; then echo "Relocation timed out" >&2; fi
  exit "$result"
}
grep 'First frame' launch.log
