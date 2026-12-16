#!/usr/bin/env bash
# Run on a desktop Vulkan, Metal or D3D12 display with a windowed practice build.
# Headless can override readiness, but only a real surface reports presentations.
set -euo pipefail

binary=${1:-target/debug/examples/practice}
export AMPER_FIRST_FRAME_PROBE=1 AMPER_PRACTICE_QUIT_AFTER_FRAMES=4
for mode in off on; do
    unset AMPER_PRACTICE_MENU_FIRST
    if [[ $mode == on ]]; then
        export AMPER_PRACTICE_MENU_FIRST=1
    fi
    timeout -k 5s 150s "$binary" 2>&1 | awk -v mode="$mode" '
        { print }
        /^amper:first-present / { ui = NR; ++nui }
        /^amper:renderer / { renderer = NR; ++nrenderer }
        /^amper:first-scene / { scene = NR; ++nscene }
        END {
            if (nui != 1 || nrenderer != 1 ||
                (mode == "on" ? !(nscene == 1 && ui < renderer && renderer < scene) : nscene != 0)) {
                print "Unexpected presentation order with menu-first " mode > "/dev/stderr"
                exit 1
            }
        }'
done
