#!/usr/bin/env bash
# Compile the lit materials' fragment shaders with Apple's Metal compiler, optimized for speed as wgpu does.
#
#   ci/metal-check.sh [--prepare | --run] [DIR]
#
# --prepare writes the Metal source and a manifest to DIR (default: metal-check) and needs no Mac. --run compiles what
# --prepare left and needs a Mac with Swift, but no Rust toolchain. With neither, it does both.
#
# --run builds every pipeline with the driver of the Mac it runs on. With the Metal toolchain installed it also compiles
# each one for the chips in AMPER_METAL_CHIPS (default: Apple M3, M4 and M5, and the iPhone's A17 Pro, A18 and A19),
# because the compiler's faults differ between chips.
#
# Exit status: 0 when everything compiles, 1 when a shader fails, 2 on a setup error, 77 when this is not a Mac.
set -euo pipefail
cd "$(dirname "$0")/.."

prepare=1
run=1
case ${1:-} in
  --prepare) run=0; shift ;;
  --run) prepare=0; shift ;;
esac
dir=${1:-metal-check}

if ((prepare)); then
  mkdir -p "$dir"
  AMPER_METAL_DIR=$(cd "$dir" && pwd) cargo test --locked -p amper_render --test metal || exit 2
fi
((run)) || exit 0
[[ $(uname -s) == Darwin ]] || { echo "skipped: Apple's Metal compiler runs only on a Mac" >&2; exit 77; }
[[ -f "$dir/manifest.txt" ]] || { echo "metal-check: no manifest in $dir (run --prepare)" >&2; exit 2; }

work=$(mktemp -d)
trap 'rm -rf -- "$work"' EXIT
status=0
swiftc -O ci/metal/pipelines.swift -o "$work/pipelines" || exit 2
"$work/pipelines" "$dir" || status=1

if ! metal=$(xcrun -f metal 2>/dev/null) || [[ ! -x "$(dirname "$metal")/metal-tt" ]]; then
  echo "skipped the other chips: the Metal toolchain is not installed" >&2
  exit "$status"
fi
translate=$(dirname "$metal")/metal-tt
python3 -I ci/metal/offline.py "$dir" "$work" "$translate" \
  ${AMPER_METAL_CHIPS:-g15g g16g g17g g16p g17p g18p} || status=1
exit "$status"
