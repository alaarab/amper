#!/usr/bin/env bash
# Clippy for the Windows and macOS targets: the D3D12, Metal and platform code a Linux lint never compiles.
# cargo-zigbuild supplies the C compiler `ring` needs for each target, and nothing is linked, so neither
# target needs its SDK. The first run downloads the macOS Rust standard library into the Windows cache.
set -euo pipefail
cd "$(dirname "$0")/.."
export AMPER_EXTRA_TARGETS=aarch64-apple-darwin
source ci/windows-env.sh

for lint_target in "$target" $AMPER_EXTRA_TARGETS; do
  cargo-zigbuild clippy --locked --workspace --all-targets --target "$lint_target" -- -D warnings
  cargo-zigbuild clippy --locked -p amper_platform --features steam --all-targets --target "$lint_target" -- -D warnings
done
