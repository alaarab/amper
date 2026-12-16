#!/usr/bin/env bash
# Compile every amper shader, and any extra WGSL given, with FXC: the D3D12 shader compiler the client
# pins, System32's d3dcompiler_47.dll on the player's Windows. Runs on a WSL host, where the
# zig-built driver (ci/fxc/fxc_check.c) runs on Windows through interop.
#
#   ci/fxc-check.sh [--prepare | --run] [WGSL file or directory]...
#
# Two halves, so a pipeline job can translate in the CI image and compile on the host: --prepare builds the
# driver and writes the HLSL and manifest, and needs no Windows; --run starts the driver on what --prepare
# left, and needs no Rust toolchain. With neither, it does both.
#
# Naga translates every entry point to HLSL as wgpu-hal does for FXC (shader model 5.1). The driver
# compiles each with the release flags (D3DCOMPILE_ENABLE_STRICTNESS) and with the debug-build flags.
# Extra sources come on top of amper's own (amper_render::fxc::engine_shaders and
# crates/amper_render/tests/d3d12_fxc.rs). A directory contributes every *.wgsl file under it. Each file
# is one complete module, exactly as the game registers it:
#   NAME.material.wgsl  a MaterialModule source. Gets amper's material ABI for each preset and palette.
#   NAME.grade.wgsl     a PostProcess ldr_grade hook. Gets amper's post shader for each preset.
#   NAME.vfx.wgsl       a VFX quad shader (the text given to register_quad_shader). Gets amper_vfx's
#                       quad ABI.
#   NAME.wgsl           any other module, compiled as is.
# A game dumps its registered texts into a directory and runs this script from its amper checkout:
#   path/to/amper/ci/fxc-check.sh target/game-wgsl
#
# Every compile also has a budget: FXC's CPU time for one shader, 30 s unless AMPER_FXC_BUDGET_MS says
# otherwise (0 turns it off). A D3D12 player waits for these compiles on every launch, so a shader that
# takes longer fails the check like one that does not compile. The summary lists the five slowest.
#
# Exit status: 0 when everything compiles within the budget; 1 when a shader fails or takes longer (FXC's
# messages are printed, and the HLSL and manifest stay under $CARGO_TARGET_DIR/fxc-check); 2 on a setup
# error; 77 when there is no Windows interop, so the check was skipped, not passed.
set -euo pipefail

prepare=1
run=1
case ${1:-} in
  --prepare) run=0; shift ;;
  --run) prepare=0; shift ;;
esac

if (( run )) && ! grep -qs '^enabled' /proc/sys/fs/binfmt_misc/WSLInterop /proc/sys/fs/binfmt_misc/WSLInterop-late; then
  echo "skipped: no Windows interop; FXC runs only on a WSL host" >&2
  exit 77
fi

extra=()
for path in "$@"; do
  [[ -e "$path" ]] || { echo "no such WGSL file or directory: $path" >&2; exit 2; }
  extra+=("$(realpath "$path")")
done

cd "$(dirname "$0")/.."
target=$(realpath -m "${CARGO_TARGET_DIR:-target}")
dir="$target/fxc-check"
mkdir -p "$dir"

if (( prepare )); then
  cache="${CARGO_HOME:-$HOME/.cargo}/amper-windows-ci"
  if ! zig=$(command -v zig); then
    source ci/zig.sh
    zig="$cache/$zig_archive/zig"
    mkdir -p "$cache"
    (
      flock 9
      stage=$(mktemp -d "$cache/.install.XXXXXXXX")
      trap 'rm -rf -- "$stage"' EXIT
      fetch_zig "$stage" "$cache/$zig_archive"
    ) 9>"$cache/install.lock"
  fi
  ZIG_GLOBAL_CACHE_DIR="$cache/zig-cache" "$zig" cc -target x86_64-windows-gnu -O2 -Wall -Wextra -Werror \
    -o "$dir/fxc_check.exe" ci/fxc/fxc_check.c -lversion || exit 2
  rm -f "$dir/fxc_check.pdb"

  # The test writes the HLSL and manifest; it empties its directory, so the driver stays outside it.
  env -u AMPER_FXC AMPER_FXC_DIR="$dir/shaders" AMPER_FXC_EXTRA="$(printf '%s\n' "${extra[@]}")" \
    cargo test --locked -p amper_render --features fxc --test d3d12_fxc || exit 2
fi
(( run )) || exit 0

[[ -f "$dir/fxc_check.exe" && -f "$dir/shaders/manifest.txt" ]] || {
  echo "fxc-check: $dir has no driver or manifest (run --prepare)" >&2
  exit 2
}
chmod +x "$dir/fxc_check.exe"
cd "$dir/shaders"
status=0
"$dir/fxc_check.exe" manifest.txt ${AMPER_FXC_BUDGET_MS:+"$AMPER_FXC_BUDGET_MS"} || status=$?
if ((status == 1)); then
  echo "HLSL and manifest: $dir/shaders" >&2
fi
exit "$status"
