#!/usr/bin/env bash
# Cross-compile with the same target and linker as the game's Steam package.
set -euo pipefail
cd "$(dirname "$0")/.."
source ci/windows-env.sh

# Build the windowed shipping fixture and check the Steam-enabled platform library.
cargo zigbuild --locked --profile shipping --target "$target" \
  -p amper_client -p amper_platform --lib --example practice \
  --features amper_client/net,amper_client/example-window-only,amper_platform/steam
# 40 MB is the top of the native size budget (docs/native-size.md).
ci/size-budget.sh 'Windows practice shipping executable' \
  "${CARGO_TARGET_DIR:-target}/$target/shipping/examples/practice.exe" 40000000
