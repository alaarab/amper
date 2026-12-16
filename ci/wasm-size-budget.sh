#!/usr/bin/env bash
# Check the wasm-shipping practice modules against the 6 MB Brotli budget (docs/wasm-size.md).
# Runs on the runner host after the wasm job's build: needs python3 and the brotli CLI or libbrotlienc.
# Each backend's module is copied aside by the build, since both builds write the same practice.wasm. Cargo's
# module carries DWARF (the profile keeps line tables), which packaging drops, so it is measured without it.
set -euo pipefail
cd "$(dirname "$0")/.."
dir="${CARGO_TARGET_DIR:-target}/wasm-size"
for backend in webgpu webgl2; do
  echo "== $backend"
  python3 ci/wasm-size.py --shipping --budget-mb "${AMPER_WASM_BUDGET_MB:-6}" "$dir/practice-$backend.wasm"
done
