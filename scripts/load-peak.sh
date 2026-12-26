#!/usr/bin/env bash
# Run on an idle Linux host. The two builds have separate target directories.
set -euo pipefail

if (( $# != 3 )); then
  echo "usage: $0 BEFORE_CHECKOUT AFTER_CHECKOUT OUTPUT_DIRECTORY" >&2
  exit 2
fi

example=crates/amper_client/examples/load_peak.rs
source_file=$(realpath "$(dirname "$0")/../$example")
before=$(realpath "$1")
after=$(realpath "$2")
mkdir -p -- "$3"
out=$(realpath "$3")

# Restrict discovery before device creation. The example checks the selected
# backend, device type and adapter name before it draws even an empty frame.
arch=$(uname -m)
driver=
for manifest in /usr/{,local/}share/vulkan/icd.d/lvp_icd{."$arch",}.json; do
  if [[ -r $manifest ]]; then
    driver=$manifest
    break
  fi
done
if [[ -z $driver ]]; then
  echo "No software Vulkan driver manifest found, refusing to run" >&2
  exit 1
fi
export VK_DRIVER_FILES="$driver" VK_ICD_FILENAMES="$driver" WGPU_BACKEND=vulkan
# glibc raises its limit for returning memory after the first large free, and then keeps what the
# program gave back. Fixed limits return large blocks at once, as the phones' allocators do.
export MALLOC_MMAP_THRESHOLD_=131072 MALLOC_TRIM_THRESHOLD_=131072 MALLOC_ARENA_MAX=2
export LP_NUM_THREADS=4 AMPER_PIPELINE_THREADS=4 RAYON_NUM_THREADS=4

timed() {
  local limit=$1 label=$2 status
  shift 2
  timeout --kill-after=10s "$limit" nice -n 19 "$@" || {
    status=$?
    if (( status == 124 || status == 137 )); then
      echo "$label timed out after $limit" >&2
    else
      echo "$label failed with status $status" >&2
    fi
    return "$status"
  }
}

build() (
  local checkout=$1 label=$2
  cd "$checkout"
  # Expose the same example to both manifests without overwriting local work.
  if [[ ! -e $example ]]; then
    set -o noclobber
    cat "$source_file" > "$example"
    trap 'rm -f -- "$example"' EXIT
  elif ! cmp -s -- "$source_file" "$example"; then
    echo "$label already has a different load_peak.rs" >&2
    exit 1
  fi
  timed 2h "$label build" cargo build --locked --release --jobs 4 \
    --target-dir "$out/target-$label" -p amper_client --example load_peak
)

build "$before" before
build "$after" after
work=$(mktemp -d "$out/load-peak.XXXXXXXX")
pack=$work/model.apak
trap 'rm -f -- "$pack"; rmdir -- "$work"' EXIT
timed 5m "pack generation" "$out/target-before/release/examples/load_peak" --make "$pack"
echo "Pack size $(stat -c %s "$pack") bytes" >&2

csv=$out/load-peak.csv
echo "round,build,case,vmhwm_kib,vmrss_end_kib,vmrss_before_kib,frames,longest_ms" > "$csv"
# The first runs fill shader caches, so they do not count. They also show what each build holds.
for label in before after; do
  for scenario in empty budget; do
    [[ $scenario == empty ]] && args=(--empty) || args=("$pack")
    for turn in 1 2; do
      echo "== $label $scenario, warm-up $turn" >&2
      LOAD_PEAK_DETAIL=1 timed 3m "warm-up" "$out/target-$label/release/examples/load_peak" "${args[@]}" >&2
    done
  done
done
for round in $(seq 1 5); do
  for scenario in empty budget whole; do
    case $scenario in
      empty) args=(--empty) ;;
      budget) args=("$pack") ;;
      whole) args=(--whole "$pack") ;;
    esac
    for label in before after; do
      run="$label $scenario round $round"
      echo "$run" >&2
      row=$(timed 3m "$run" "$out/target-$label/release/examples/load_peak" "${args[@]}")
      if [[ ! $row =~ ^$scenario(,[0-9]+){4},[0-9]+[.][0-9]+$ ]]; then
        echo "Unexpected output from $run" >&2
        exit 1
      fi
      printf '%s,%s,%s\n' "$round" "$label" "$row" >> "$csv"
    done
  done
done

timed 30s summary python3 - "$csv" <<'PY' | tee "$out/summary.txt"
import csv
import sys
from statistics import median

with open(sys.argv[1], newline="") as source:
    rows = {(r["build"], r["case"], int(r["round"])): r for r in csv.DictReader(source)}

def spread(values):
    return max(values) - min(values)

def summary(values):
    return f"{median(values):.1f} ({spread(values):.1f})"

print("Median (max - min) across five rounds. Memory in MiB.")
print(f"{'Build':7} {'Case':7} {'Peak':>16} {'Peak - empty':>16} {'End RSS':>16} {'Frames':>13} {'Longest ms':>16}")
net = {}
for build in ("before", "after"):
    for case in ("empty", "budget", "whole"):
        group = [rows[build, case, i] for i in range(1, 6)]
        peak = [int(r["vmhwm_kib"]) / 1024 for r in group]
        if case == "empty":
            baseline = peak
        extra = [p - b for p, b in zip(peak, baseline)]
        net[build, case] = extra
        end = [int(r["vmrss_end_kib"]) / 1024 for r in group]
        frames = [int(r["frames"]) for r in group]
        longest = [float(r["longest_ms"]) for r in group]
        print(f"{build:7} {case:7} {summary(peak):>16} {summary(extra):>16} "
              f"{summary(end):>16} {summary(frames):>13} {summary(longest):>16}")

for case in ("budget", "whole"):
    change = [a - b for a, b in zip(net["before", case], net["after", case])]
    clear = abs(median(change)) > 3 * spread(change)
    print(f"{case} paired peak minus empty, before - after: {summary(change)} MiB, "
          f"exceeds three times the spread: {'yes' if clear else 'no'}")
PY
