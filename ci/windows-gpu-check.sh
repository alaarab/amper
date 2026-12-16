#!/usr/bin/env bash
# Run the engine on the Windows host's real GPU with D3D12. Runs on a WSL host: the Windows
# executables are cross-built here and started on Windows through interop, in place, from the WSL filesystem.
#
#   ci/windows-gpu-check.sh [--build | --run] [--allow-software] [--frames N] [--dxc DIR]
#
# Two halves, so a pipeline job can build in the CI image and run on the host:
#   --build  cross-build amper.exe, the debug-view fixture and the shipping `practice` example for
#            x86_64-pc-windows-gnu into $CARGO_TARGET_DIR/windows-gpu-check/bin. Needs no Windows.
#   --run    start them on Windows with WGPU_BACKEND=dx12. Needs no Rust toolchain.
# With neither, it does both.
#
# What must hold:
#   adapter      Every run reports a D3D12 adapter, and not a software one (WARP, "Microsoft Basic Render
#                Driver") unless --allow-software is given.
#   debug-views  The ten debug views of tests/golden/debug-views, against the lavapipe references: mean
#                channel difference at most 2 of 255, and at most 2% of pixels more than 8 away. The exact
#                comparison stays with lavapipe (`cargo test -p amper_tools --features golden`).
#   ui-kit, vfx-overlap
#                `amper golden --backend any` and `amper vfx-sheet --check-overlap`, against the lavapipe
#                references: FLIP mean at most 0.05, FLIP p99 at most 0.30, SSIM at least 0.95, for the
#                frame and each mask. These are this script's limits for another GPU; the manifests'
#                thresholds are printed beside the scores and are not changed.
#   practice     The windowed shipping example builds its pipelines, presents --frames frames (default 30)
#                and exits with status 0. It opens a window on the Windows desktop for a few seconds.
#
# Exit status: 0 when everything holds; 1 when a check fails (the frames and reports stay under
# $CARGO_TARGET_DIR/windows-gpu-check/out); 2 on a usage or setup error; 77 when there is no Windows
# interop, so the check was skipped, not passed.
set -euo pipefail

build=1
run=1
allow_software=0
frames=30
dxc=
while (( $# )); do
  case $1 in
    --build) run=0; shift ;;
    --run) build=0; shift ;;
    --allow-software) allow_software=1; shift ;;
    --dxc) dxc=${2:?--dxc needs a directory}; shift 2 ;;
    --frames) frames=${2:?--frames needs a number}; shift 2 ;;
    *) echo "windows-gpu-check: unknown argument $1" >&2; exit 2 ;;
  esac
done
if (( !build && !run )); then
  echo "windows-gpu-check: --build and --run together are the default; give one or neither" >&2
  exit 2
fi
[[ $frames =~ ^[0-9]+$ ]] || { echo "windows-gpu-check: --frames needs a number" >&2; exit 2; }

interop=0
if grep -qs '^enabled' /proc/sys/fs/binfmt_misc/WSLInterop /proc/sys/fs/binfmt_misc/WSLInterop-late; then interop=1; fi
if (( run && !interop )); then
  echo "skipped: no Windows interop; the D3D12 run needs a WSL host" >&2
  exit 77
fi

if [[ -n $dxc ]]; then dxc=$(realpath "$dxc"); fi
cd "$(dirname "$0")/.."
target_dir=$(realpath -m "${CARGO_TARGET_DIR:-target}")
dir="$target_dir/windows-gpu-check"
bin="$dir/bin"
out="$dir/out"

if (( build )); then
  source ci/windows-env.sh
  mkdir -p "$bin"
  messages="$dir/build.json"
  # The fixture is a test target, so its file name carries a hash: take the paths from cargo.
  cargo zigbuild --locked --target "$target" -p amper_tools --features golden \
    --bin amper --test debug_views --message-format=json-render-diagnostics >"$messages" || exit 2
  for name in amper debug_views; do
    exe=$(grep -o "\"executable\":\"[^\"]*[/\\\\]$name[^/\\\\\"]*\\.exe\"" "$messages" | tail -n 1 | cut -d'"' -f4)
    [[ -f "$exe" ]] || { echo "windows-gpu-check: cargo built no $name executable" >&2; exit 2; }
    cp -f -- "$exe" "$bin/$name.exe"
  done
  cargo zigbuild --locked --profile shipping --target "$target" -p amper_client --example practice \
    --features amper_client/net,amper_client/example-window-only || exit 2
  cp -f -- "$target_dir/$target/shipping/examples/practice.exe" "$bin/practice.exe"
fi
(( run )) || exit 0

for name in amper debug_views practice; do
  [[ -f "$bin/$name.exe" ]] || { echo "windows-gpu-check: $bin/$name.exe is not built (run --build)" >&2; exit 2; }
done
command -v python3 >/dev/null || { echo "windows-gpu-check: python3 is needed to compare frames" >&2; exit 2; }
rm -rf "$out"
mkdir -p "$out/debug-views"
chmod +x "$bin"/*.exe
compiler=fxc
if [[ -n $dxc ]]; then
  cp -f -- "$dxc/dxcompiler.dll" "$dxc/dxil.dll" "$bin/"
  compiler=dxc
else
  rm -f -- "$bin/dxcompiler.dll" "$bin/dxil.dll"
fi
# Exercise the shipped default even when the caller has an override.
unset WGPU_DX12_COMPILER

# Windows sees these through \\wsl.localhost; every path an executable is given goes through here.
win() { wslpath -w "$1"; }
export WGPU_BACKEND=dx12 AMPER_PRACTICE_QUIT_AFTER_FRAMES="$frames"
export WSLENV="WGPU_BACKEND:AMPER_PRACTICE_QUIT_AFTER_FRAMES${WSLENV:+:$WSLENV}"

failed=0
adapters="$out/adapters.log"
: >"$adapters"
verdict() { # verdict PASS|FAIL NAME DETAIL
  printf '%-5s %-28s %s\n' "$1" "$2" "$3"
  if [[ $1 == FAIL ]]; then failed=1; fi
}

record_adapters() {
  if ! grep '^amper:golden-adapter ' "$1" >>"$adapters"; then
    verdict FAIL adapter "no adapter report in $1"
  fi
}

# --- Debug views ---
views=(albedo world-normal shadow-factor direct-diffuse direct-specular ambient emission ao shadow-map-0 shadow-map-1)
scene=$(win tests/golden/debug-views/terms.scene.json)
views_out=$(win "$out/debug-views")
for view in "${views[@]}"; do
  log="$out/debug-views/$view.log"
  if timeout 300 "$bin/debug_views.exe" golden-render "$scene" "$views_out\\terms-$view.png" any --view "$view" 2>"$log"; then
    record_adapters "$log"
    status=0
    detail=$(python3 ci/png-diff.py "tests/golden/debug-views/terms-$view.png" "$out/debug-views/terms-$view.png" \
      --max-mean 2 --max-over-fraction 0.02 2>&1) || status=$?
    verdict "$( ((status == 0)) && echo PASS || echo FAIL)" "debug-views/$view" "$detail"
  else
    verdict FAIL "debug-views/$view" "the render failed: $(tr -d '\r' <"$log" | tail -n 3 | tr '\n' ' ')"
  fi
done

# --- Golden suites, scored by the tool and judged here with limits for another GPU ---
judge() { # judge NAME REPORT.json
  local status=0 rows
  rows=$(python3 - "$2" <<'PY' 2>&1
import json, sys
try:
    report = json.load(open(sys.argv[1]))
except OSError as error:
    print(f"no report: {error}")
    sys.exit(1)
bad = not report["scenes"]
for scene in report["scenes"]:
    for region, entry in [("frame", scene["frame"]), *sorted(scene["masks"].items())]:
        if entry is None:
            print(f"{scene['id']}/{region}: not scored")
            bad = True
            continue
        s, t = entry["scores"], entry["thresholds"]
        ok = s["flip_mean"] <= 0.05 and s["flip_p99"] <= 0.30 and s["ssim"] >= 0.95
        bad |= not ok
        print(f"{scene['id']}/{region}: FLIP mean {s['flip_mean']:.4f} p99 {s['flip_p99']:.4f} SSIM {s['ssim']:.4f}"
              f" (manifest {t['flip_mean']}/{t['flip_p99']}/{t['ssim']}: {'within' if entry['passed'] else 'outside'})"
              f"{'' if ok else ' OUTSIDE 0.05/0.30/0.95'}")
sys.exit(1 if bad else 0)
PY
  ) || status=$?
  while IFS= read -r row; do
    verdict "$( ((status == 0)) && echo PASS || echo FAIL)" "$1" "$row"
  done <<<"$rows"
}

amper=$(win "$bin/amper.exe")
log="$out/ui-kit.log"
# The tool's own status follows the manifest thresholds; the report is what is judged.
timeout 600 "$bin/amper.exe" golden "$(win tests/golden/ui-kit)" --game "$amper" --backend any \
  --out "$(win "$out")\\ui-kit" >"$log" 2>&1 || true
record_adapters "$log"
judge ui-kit "$out/ui-kit/report.json"

log="$out/vfx-overlap.log"
timeout 600 "$bin/amper.exe" vfx-sheet --check-overlap "$(win tests/golden/vfx-overlap)" \
  "$(win "$out")\\vfx-overlap" any >"$log" 2>&1 || true
record_adapters "$log"
judge vfx-overlap "$out/vfx-overlap/report.json"

# --- The windowed example ---
log="$out/practice.log"
status=0
timeout 300 "$bin/practice.exe" >"$log" 2>&1 || status=$?
tr -d '\r' <"$log" | sed 's/^/      /'
init=$(grep -m1 '^amper:cache-init ' "$log" || true)
present=$(grep -m1 '^amper:first-present ' "$log" || true)
quit=$(grep -m1 '^amper:practice-quit ' "$log" || true)
if [[ -n $init ]]; then
  name=$(sed -n 's/.* adapter="\([^"]*\)".*/\1/p' <<<"$init")
  reported=$(sed -n 's/.* dx12_compiler=\([a-z]*\).*/\1/p' <<<"$init")
  echo "amper:golden-adapter dx12_compiler=$reported name=\"$name\" backend=Dx12 type=Windowed driver=\"$(sed -n 's/.* driver="\([^"]*\)".*/\1/p' <<<"$init")\"" >>"$adapters"
fi
pipelines=$(sed -n 's/.* pipelines=\([0-9][0-9]*\).*/\1/p' <<<"$present")
if [[ -z $init ]]; then
  verdict FAIL practice "no cache-init compiler report"
elif (( status != 0 )); then
  verdict FAIL practice "exit status $status"
elif [[ -z $present || ${pipelines:-0} -eq 0 ]]; then
  verdict FAIL practice "no first present with pipelines"
elif [[ -z $quit ]]; then
  verdict FAIL practice "it exited before presenting $frames frames"
else
  verdict PASS practice "$pipelines pipelines at the first present, $frames more frames presented, exit status 0"
fi

# --- A broken local DXC must leave D3D12 usable ---
if [[ -n $dxc ]]; then
  log="$out/practice-fallback.log"
  status=0
  (
    set -e
    trap 'cp -f -- "$dxc/dxcompiler.dll" "$bin/dxcompiler.dll"' EXIT
    printf 'invalid DLL\n' >"$bin/dxcompiler.dll"
    AMPER_PRACTICE_QUIT_AFTER_FRAMES=5 timeout 300 "$bin/practice.exe"
  ) >"$log" 2>&1 || status=$?
  cmp -s "$dxc/dxcompiler.dll" "$bin/dxcompiler.dll" || { echo "failed to restore DXC" >&2; exit 2; }
  if (( status == 0 )) && grep -q '^amper:cache-init .* dx12_compiler=fxc' "$log" &&
      [[ $(grep -c 'retrying with FXC' "$log") == 1 ]] && grep -q '^amper:first-present ' "$log"; then
    verdict PASS practice-fallback "invalid DXC, one FXC retry and first present"
  else
    verdict FAIL practice-fallback "exit status $status, expected one FXC retry and first present (see $log)"
  fi
fi

# --- Which GPU ---
tr -d '\r' <"$adapters" | sed 's/^amper:golden-adapter //' | sort | uniq -c | sed 's/^ */      /'
if ! grep -q . "$adapters"; then
  verdict FAIL adapter "no run reported its adapter"
elif grep -qv 'backend=Dx12' "$adapters"; then
  verdict FAIL adapter "a run was not on D3D12"
elif grep -qvE " dx12_compiler=$compiler([[:space:]]|$)" "$adapters"; then
  verdict FAIL compiler "expected dx12_compiler=$compiler for every adapter"
elif grep -qiE 'type=Cpu|Microsoft Basic Render Driver' "$adapters"; then
  if (( allow_software )); then
    verdict PASS adapter "D3D12 on a software adapter (--allow-software)"
  else
    verdict FAIL adapter "D3D12 ran on a software adapter; a real GPU is required (--allow-software to accept WARP)"
  fi
else
  verdict PASS adapter "D3D12 on $(sed -n 's/.*name="\([^"]*\)".*/\1/p' "$adapters" | tr -d '\r' | sort -u | paste -sd, -)"
fi

if (( failed )); then
  echo "windows-gpu-check: failed; frames and reports: $out" >&2
  exit 1
fi
echo "windows-gpu-check: passed"
