#!/usr/bin/env bash
set -euo pipefail
cd "$(dirname "$0")/.."
series=1
priority=normal
case "$*" in
  "") ;;
  --tag) priority=release; shift ;;
  --calibrate) series=3 ;;
  *) echo "Usage: $0 [--calibrate|--tag]" >&2; exit 2 ;;
esac
export CARGO_TARGET_DIR="${CARGO_TARGET_DIR:-$HOME/.cache/amper-build/${WTNAME:-perf-check}}"
runner=${AMPER_LOCK_RUNNER:-}
mkdir -p "$CARGO_TARGET_DIR/out"
root=$(mktemp -d "$CARGO_TARGET_DIR/out/$(date +%Y%m%d-%H%M%S).XXXXXX")
echo "Results in $root"
git rev-parse HEAD >"$root/revision"
label=amper-perf-$$
step() {
  local lock=$1 tag=$2 limit=$3 code=0
  shift 3
  local -a prefix=()
  # Wait outside shared locks. Recheck on admission in case the queue took time.
  if [[ $tag != build ]]; then wait_quiet; fi
  if [[ $lock != capture && -n ${AMPER_HEAVY:-} ]]; then
    read -r -a prefix <<< "$AMPER_HEAVY"
    prefix+=(--priority "$priority" --timeout 30 --label "$label" --)
  fi
  if [[ $lock != build && -n $runner ]]; then
    prefix+=("$runner" lock "$lock" --)
  fi
  PERF_QUEUED_AT=$EPOCHREALTIME "${prefix[@]}" python3 ci/perf-step.py "$root" "$tag" "$limit" "$@" || code=$?
  if (( code == 75 )); then
    echo "inconclusive: machine busy (queue or sample), load $(cut -d' ' -f1 /proc/loadavg) / $(nproc) cores" >&2
    exit 75
  fi
  if (( code )); then echo "Step failed ($code), see $root" >&2; exit 2; fi
}

wait_quiet() {
  local code=0
  python3 ci/perf-step.py "$root" "$label" 0 || code=$?
  if (( code == 75 )); then exit 75; fi
  if (( code )); then exit 2; fi
}
wait_quiet
ps=/mnt/c/Windows/System32/WindowsPowerShell/v1.0/powershell.exe
[[ -x $ps ]] || { echo "Needs Windows interop" >&2; exit 2; }
dxc=$(timeout -k 10s 600 ci/fetch-dxc.sh) || { echo "DXC fetch failed or timed out" >&2; exit 2; }
step build build 1800 bash -ec 'source ci/windows-env.sh
  exec scripts/with-sccache cargo zigbuild --locked --profile shipping --target "$target" \
    -p amper_client --example practice --features net,example-window-only'
exe="$CARGO_TARGET_DIR/x86_64-pc-windows-gnu/shipping/examples/practice.exe"
prep=(scripts/with-sccache cargo test --release --locked -p amper_render --test prep_cpu)
memory=(scripts/with-sccache cargo test --release --locked -p amper_client --lib)
step test build 1800 "${prep[@]}" --no-run
step test build 1800 "${memory[@]}" --no-run
temp=$(wslpath -u "$("$ps" -NoProfile -Command '$env:TEMP' | tr -d '\r')")
win=$(mktemp -d "$temp/amper-perf-check.XXXXXX")
trap 'rm -rf -- "$win"' EXIT
cp "$exe" ci/perf-launch.ps1 "$win/"
menu=0
if grep -q AMPER_PRACTICE_MENU_FIRST crates/amper_client/examples/practice/main.rs; then menu=1; fi
launch() {
  step capture "$label" 600 bash -ec 'cd "$1"; exec "$2" -NoProfile -NonInteractive \
    -ExecutionPolicy Bypass -File ./perf-launch.ps1 "$3"' _ "$win" "$ps" "$1"
  cp "$win/practice.log" "$out/$1-$2.log"
}
export LP_NUM_THREADS=6 VK_DRIVER_FILES=/usr/share/vulkan/icd.d/lvp_icd.json WGPU_BACKEND=vulkan
for s in $(seq "$series"); do
  out=$root
  if (( series > 1 )); then out=$root/$s; mkdir "$out"; fi
  echo "series $s start $(date -Is) $(cut -d' ' -f1 /proc/loadavg)" >>"$root/load"
  stat -c %s "$win/practice.exe" >"$out/practice.bytes"
  echo "$menu" >"$out/menu"
  for i in $(seq 5); do
    cp "$dxc/dxcompiler.dll" "$dxc/dxil.dll" "$win/"
    launch cold "$i"
    launch warm "$i"
    if (( menu )); then launch menu "$i"; fi
    launch dxc "$i"
    if (( i <= 3 )); then
      rm "$win/dxcompiler.dll" "$win/dxil.dll"
      launch fxc "$i"
      step test "$label" 1800 "${prep[@]}" -- --ignored --nocapture >"$out/prep-$i.log"
    fi
  done
  step test "$label" 1800 "${memory[@]}" perf_high_gpu_memory -- --ignored --nocapture >"$out/memory.log"
  echo "series $s end $(date -Is) $(cut -d' ' -f1 /proc/loadavg)" >>"$root/load"
done
python3 ci/perf-report.py "$root" "$@"
