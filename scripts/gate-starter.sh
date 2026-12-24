#!/usr/bin/env bash
# Create a starter project with this checkout's `amper new`, compile it and step it without a window.
set -euo pipefail
export CARGO_TARGET_DIR=${CARGO_TARGET_DIR:-$PWD/target}
mkdir -p .scratch
root=$(mktemp -d "$PWD/.scratch/starter.XXXXXXXX")
trap 'rm -rf "$root"' EXIT
export XDG_CONFIG_HOME="$root/config"
cargo build --locked -p amper_tools --bin amper
"$CARGO_TARGET_DIR/debug/amper" new starter --template third-person --folder "$root"
cargo run -p starter --manifest-path "$root/starter/Cargo.toml" -- --headless
