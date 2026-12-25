#!/usr/bin/env bash
# Run from the engine root with the amper binary, Python 3 and Node.
set -euo pipefail
read -r -a queue <<< "${AMPER_HEAVY:-}"
if (( ${#queue[@]} )); then queue+=(--); fi
export CARGO_TARGET_DIR=${CARGO_TARGET_DIR:-$PWD/target}
fanout=${FANOUT:-${AMPER_LOCK_RUNNER:-}}
lock=()
if [[ -x "$fanout" ]]; then
  lock=("$fanout" lock test --)
fi
if [[ -n ${AMPER_HEAVY:-} || -x $fanout ]]; then
  if [[ ${1:-} == --cargo ]]; then
    shift
    exec "${lock[@]}" "${queue[@]}" nice env CARGO_TARGET_DIR="$CARGO_TARGET_DIR" scripts/with-sccache cargo "$@"
  fi
  export STARTER_CARGO=${STARTER_CARGO:-"bash templates/smoke.sh --cargo"}
fi
amper=${AMPER_BIN:-$CARGO_TARGET_DIR/debug/amper}
mkdir -p .scratch
root=$(mktemp -d "$PWD/.scratch/starters.XXXXXXXX")
trap 'rm -rf "$root"' EXIT
export XDG_CONFIG_HOME="$root/config"
# Set STARTER_CARGO to a wrapper to schedule each Cargo invocation separately.
read -r -a runner <<< "${STARTER_CARGO:-cargo}"
step() {
  timeout -k 10 900 "$@" || {
    result=$?
    if [[ $result == 124 ]]; then echo "$* timed out" >&2; fi
    exit "$result"
  }
}
for template in blank third-person top-down platformer multiplayer vr; do
  "$amper" new "$template" --template "$template" --folder "$root"
  step "${runner[@]}" run -p starter --manifest-path "$root/$template/Cargo.toml" -- --headless
done
# --headless steps these three without a GPU. Draw them too, with any Vulkan adapter.
for template in blank third-person top-down; do
  picture="$root/$template.png"
  step "${runner[@]}" run -p starter --manifest-path "$root/$template/Cargo.toml" -- --screenshot "$picture"
  # One flat colour compresses to a few kilobytes. Only the blank scene may be empty.
  if [[ $template == blank ]]; then least=1; else least=10000; fi
  (( $(wc -c < "$picture") >= least )) || { echo "$template drew an empty picture" >&2; exit 1; }
done
for template in multiplayer platformer vr; do
  step "${runner[@]}" test -p starter --manifest-path "$root/$template/Cargo.toml"
done
step "${lock[@]}" node templates/check-race.cjs
step "${lock[@]}" node templates/check-vr.cjs
python3 templates/check-edits.py "$root"
