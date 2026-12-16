#!/usr/bin/env bash
set -euo pipefail
cd "$(dirname "$0")/.."
: "${CARGO_TARGET_DIR:?Set CARGO_TARGET_DIR to your assigned build directory}"

# On the shared build hosts, check again after acquiring the timing lock.
quiet() {
  LC_ALL=C uptime | awk -F 'load average[s]?: ' '{exit !($2 + 0 < 20)}'
}
export -f quiet

build() {
  until quiet; do sleep 5; done
  scripts/with-sccache cargo build --locked --release -p amper_anim --example anim_bench "$@"
}

timed() {
  local status
  until AMPER_TIMING_LOCKED=1 flock --conflict-exit-code 75 /tmp/amper-timing.lock \
    bash -c 'quiet || exit 75; exec "$@"' bash "$@"; do
    status=$?
    if (( status != 75 )); then return "$status"; fi
    sleep 5
  done
}

build
build --target wasm32-wasip1
timed "$CARGO_TARGET_DIR/release/examples/anim_bench" "$@"
timed node --experimental-wasi-unstable-preview1 crates/amper_tools/run-wasi.mjs \
  "$CARGO_TARGET_DIR/wasm32-wasip1/release/examples/anim_bench.wasm" "$@"
