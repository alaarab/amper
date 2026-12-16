#!/usr/bin/env bash
# Windowed lavapipe pipeline-cache smoke run.
#
# The fixture quits through the shell on the first reported present. The cold
# launch must save a snapshot on present and again on clean exit, the warm launch
# must load it with the same first-present pipeline counts, and the opt-out must
# start with an empty data directory and leave it empty.
set -euo pipefail

binary=${1:-target/debug/examples/preview}
root=${2:-.scratch/pipeline-cache-smoke}
rm -rf "$root"
mkdir -p "$root/cold-data" "$root/disabled-data" "$root/config"
export XDG_DATA_HOME="$PWD/$root/cold-data"
export XDG_CONFIG_HOME="$PWD/$root/config"
export WGPU_BACKEND=vulkan
export AMPER_PREVIEW_QUIT_ON_PRESENT=1
export LP_NUM_THREADS="${LP_NUM_THREADS:-4}"
if [ -r /usr/share/vulkan/icd.d/lvp_icd.json ]; then
    export VK_ICD_FILENAMES=/usr/share/vulkan/icd.d/lvp_icd.json
fi

run() {
    local log=$1
    local status=0
    AMPER_TIMING_LOCKED=1 flock -w 300 /tmp/amper-timing.lock \
        timeout 40s xvfb-run -a -s "-screen 0 1280x720x24" "$binary" >"$log" 2>&1 || status=$?
    if [ "$status" -ne 0 ]; then
        echo "pipeline-cache smoke run failed with status $status" >&2
        cat "$log" >&2
        exit 1
    fi
    if ! grep -q '^amper:cache-init ' "$log"; then
        echo "pipeline-cache smoke run emitted no cache-init timing" >&2
        cat "$log" >&2
        exit 1
    fi
    if ! grep -q '^amper:first-present ' "$log"; then
        echo "pipeline-cache smoke run never presented" >&2
        cat "$log" >&2
        exit 1
    fi
}

first_present_count() {
    sed -n 's/^amper:first-present .* pipelines=\([0-9][0-9]*\).*/\1/p' "$1" | head -n 1
}

run "$root/cold.log"
grep -q 'outcome=empty ' "$root/cold.log"
grep -q '^amper:cache-save .*phase=first-present .*bytes=[1-9][0-9]*' "$root/cold.log"
grep -q '^amper:cache-save .*phase=exit .*bytes=[1-9][0-9]*' "$root/cold.log"
cache_file=$(find "$XDG_DATA_HOME/amper-preview/pipeline-cache" -type f -name '*.bin' -print -quit)
if [ -z "$cache_file" ]; then
    echo "cold launch did not create a pipeline cache file" >&2
    exit 1
fi

run "$root/warm.log"
grep -q 'outcome=seed-supplied ' "$root/warm.log"
grep -q '^amper:cache-save .*phase=exit .*bytes=[1-9][0-9]*' "$root/warm.log"
if [ ! -s "$cache_file" ]; then
    echo "warm clean exit left no cache snapshot" >&2
    exit 1
fi
cold_count=$(first_present_count "$root/cold.log")
warm_count=$(first_present_count "$root/warm.log")
if [ -z "$cold_count" ] || [ "$cold_count" != "$warm_count" ]; then
    echo "first-present pipeline counts differ: cold=$cold_count warm=$warm_count" >&2
    exit 1
fi

mkdir -p "$XDG_CONFIG_HOME/amper-preview"
printf '{"disable_pipeline_cache": true}\n' >"$XDG_CONFIG_HOME/amper-preview/settings.json"
export XDG_DATA_HOME="$PWD/$root/disabled-data"
run "$root/disabled.log"
grep -q 'outcome=disabled ' "$root/disabled.log"
if grep -q '^amper:cache-save ' "$root/disabled.log"; then
    echo "opt-out launch wrote a pipeline cache" >&2
    exit 1
fi
if [ -n "$(find "$XDG_DATA_HOME" -mindepth 1 -print -quit)" ]; then
    echo "opt-out launch created files under its data directory" >&2
    find "$XDG_DATA_HOME" -mindepth 1 -print >&2
    exit 1
fi

echo "pipeline-cache smoke: cold=$cold_count first-present pipelines, warm=$warm_count, opt-out left its data directory empty"
grep '^amper:' "$root/cold.log" "$root/warm.log" "$root/disabled.log"
