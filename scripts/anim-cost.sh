#!/usr/bin/env bash
# Compares what 200 animated figures cost in two checkouts. Run it on an idle Linux host.
set -euo pipefail

if (( $# != 3 )); then
  echo "usage: $0 BEFORE_CHECKOUT AFTER_CHECKOUT OUTPUT_DIRECTORY" >&2
  exit 2
fi

example=crates/amper_anim/examples/anim_cost.rs
source_file=$(realpath "$(dirname "$0")/../$example")
before=$(realpath "$1")
after=$(realpath "$2")
mkdir -p -- "$3"
out=$(realpath "$3")

build() (
  local checkout=$1 label=$2
  cd "$checkout"
  # Both versions build the same example, without overwriting local work.
  if [[ ! -e $example ]]; then
    cp -- "$source_file" "$example"
    trap 'rm -f -- "$example"' EXIT
  elif ! cmp -s -- "$source_file" "$example"; then
    echo "$label already has a different anim_cost.rs" >&2
    exit 1
  fi
  timeout 1h cargo build --locked --release --target-dir "$out/target-$label" \
    -p amper_anim --example anim_cost
)

# One core, so that a move to another one does not count.
measure() {
  timeout 10m taskset -c 1 "$out/target-$1/release/examples/anim_cost"
}

build "$before" before
build "$after" after

csv=$out/anim-cost.csv
echo "round,build,case,p50_us,p99_us,allocations,most_allocations,bytes,contacts,poses" > "$csv"
for label in before after; do
  echo "warm-up $label" >&2
  measure "$label" >&2
done
for round in $(seq 1 5); do
  # The order turns with each round, so neither version always runs on the warmer machine.
  if (( round % 2 )); then order=(before after); else order=(after before); fi
  for label in "${order[@]}"; do
    echo "$label round $round" >&2
    rows=$(measure "$label")
    while IFS= read -r row; do
      printf '%s,%s,%s\n' "$round" "$label" "$row"
    done <<< "$rows" >> "$csv"
  done
done

python3 -I - "$csv" <<'PY' | tee "$out/summary.txt"
import csv
import sys
from statistics import median

with open(sys.argv[1], newline="") as source:
    rows = {(r["build"], r["case"], int(r["round"])): r for r in csv.DictReader(source)}

rounds = range(1, 6)

def values(build, case, field, scale=1.0):
    return [float(rows[build, case, i][field]) * scale for i in rounds]

def summary(numbers):
    return f"{median(numbers):.2f} ({max(numbers) - min(numbers):.2f})"

print("200 figures of 60 bones, 600 frames, one core. Milliseconds per frame:")
print("the median (max - min) of five runs.")
print(f"{'Case':7} {'Build':7} {'Median':>14} {'99th':>14} {'Allocations':>12} {'Most':>6} {'Bytes':>8} {'Contacts':>9}")
cases = ("clip", "feet", "all", "layers")
for case in cases:
    for build in ("before", "after"):
        last = rows[build, case, 5]
        print(f"{case:7} {build:7} {summary(values(build, case, 'p50_us', 0.001)):>14} "
              f"{summary(values(build, case, 'p99_us', 0.001)):>14} {last['allocations']:>12} "
              f"{last['most_allocations']:>6} {last['bytes']:>8} {last['contacts']:>9}")
print()
print("Change of the median, after against before, round by round:")
for case in cases:
    pairs = zip(values("before", case, "p50_us"), values("after", case, "p50_us"))
    change = [(a / b - 1) * 100 for b, a in pairs]
    clear = abs(median(change)) > max(change) - min(change)
    poses = {rows[build, case, i]["poses"] for build in ("before", "after") for i in rounds}
    print(f"{case:7} {median(change):+6.1f} % ({max(change) - min(change):.1f}), "
          f"larger than the spread: {'yes' if clear else 'no'}, "
          f"same last pose: {'yes' if len(poses) == 1 else 'no'}")
PY
