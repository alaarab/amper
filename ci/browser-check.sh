#!/usr/bin/env bash
# Build the browser_check example for the browser, serve it on loopback and drive it in headless Chrome
# (ci/browser/check.mjs). Runs on a host with Chrome, Node 22+ and the wasm-bindgen CLI matching Cargo.lock.
# Exit: 0 every check passed, 1 a check failed or was skipped, 2 setup error, 77 no browser or tool here.
# Usage: ci/browser-check.sh [--backend webgl2|webgpu|all] [--allow NAME[,NAME]] [--hidden-seconds N]
#                            [--long-hidden-seconds N] [--long-transport webtransport|websocket]
#                            [--long-burn N|auto] [--long-stall AT:SECONDS[,AT:SECONDS]] [--long-output FILE]
#                            [--long-tick worker|timer]
#                            [--keep] [--no-build | --build-only] [--hardware]
#   --backend picks the build to check (default webgl2); all runs both, one after the other.
#   --allow lets the named checks fail or be skipped without failing the run.
#   --hidden-seconds is how long the session checks hide the tab (default 10).
#   --long-hidden-seconds is a measurement, not part of the default run: in place of the session checks it
#     hides the tab this long on WebTransport and on WSS (420 covers Chrome's throttling of tabs hidden over
#     5 minutes) and prints the longest gaps between keepalives. It raises the page's keepalive limit past the
#     hidden time and takes twice that time; --long-transport runs one transport only. Only a broken harness
#     fails it (no join, the match server or Chrome gone), not a long gap or a closed seat.
#   --long-burn runs N busy processes while the tab is hidden; auto is one per CPU the run may use (a
#     container's limit, else the host's cores).
#   --long-stall has the match server send the seat nothing for SECONDS, starting AT seconds into the hidden
#     time, once per entry, and prints the keepalive gap across each stall.
#   --long-tick timer takes the page's Worker away, so the keepalive ticks on the page's throttled timer alone,
#     as it does where no worker can start; the default is worker. The run prints which it had.
#   --long-output is where the measurement's numbers go as JSON (default: keepalive-long.json next to the
#     served page).
#   --keep leaves screenshots next to the served page.
#   --build-only builds the page and the match server and stops; --no-build checks what that left, and needs
#     Chrome and Node but no Rust toolchain or wasm-bindgen. A pipeline job builds in the CI image and checks
#     on the host.
#   --hardware runs on a real GPU instead of SwiftShader, prints the adapter and fails on a software one. On
#     a WSL host it uses the Chrome installed on Windows, through interop, with its profile in a directory
#     under the Windows TEMP that it removes; elsewhere the Linux Chrome with its own adapter. Exits 77 on a
#     WSL host whose Windows has no Chrome.
# Environment: AMPER_CHROME (browser binary; a Windows chrome.exe as its /mnt/c path), CARGO_TARGET_DIR.
set -euo pipefail
cd "$(dirname "$0")/.."

backend=webgl2
build=1
check=1
hardware=0
long=0
long_output=
pass=()
while (( $# )); do
  case $1 in
    --backend) backend=$2; shift 2 ;;
    --no-build) build=0; shift ;;
    --build-only) check=0; shift ;;
    --allow) pass+=(--allow "$2"); shift 2 ;;
    --hidden-seconds) pass+=(--hidden-seconds "$2"); shift 2 ;;
    --long-hidden-seconds) long=1; pass+=(--long-hidden-seconds "$2"); shift 2 ;;
    --long-transport) pass+=(--long-transport "$2"); shift 2 ;;
    --long-burn) pass+=(--long-burn "$2"); shift 2 ;;
    --long-stall) pass+=(--long-stall "$2"); shift 2 ;;
    --long-tick) pass+=(--long-tick "$2"); shift 2 ;;
    --long-output) long_output=$2; shift 2 ;;
    --keep) pass+=(--keep); shift ;;
    --hardware) hardware=1; pass+=(--hardware); shift ;;
    *) echo "browser-check: unknown argument $1" >&2; exit 2 ;;
  esac
done
case $backend in
  webgl2|webgpu) backends=("$backend") ;;
  all) backends=(webgl2 webgpu) ;;
  *) echo "browser-check: unknown backend $backend" >&2; exit 2 ;;
esac

if (( !build && !check )); then
  echo "browser-check: --no-build and --build-only leave nothing to do" >&2
  exit 2
fi
chrome=${AMPER_CHROME:-}
if (( !check )); then chrome=unused; hardware=0; fi
interop=0
if grep -qs '^enabled' /proc/sys/fs/binfmt_misc/WSLInterop /proc/sys/fs/binfmt_misc/WSLInterop-late; then interop=1; fi
if [ -z "$chrome" ] && (( hardware && interop )); then
  # The Linux Chrome of a WSL guest has no hardware WebGPU adapter; the Windows one has the host's.
  for candidate in "/mnt/c/Program Files/Google/Chrome/Application/chrome.exe" \
      "/mnt/c/Program Files (x86)/Google/Chrome/Application/chrome.exe"; do
    if [ -x "$candidate" ]; then chrome=$candidate; break; fi
  done
  if [ -z "$chrome" ]; then
    echo "browser-check: not run, no Chrome on the Windows host (set AMPER_CHROME)" >&2
    exit 77
  fi
fi
case $chrome in
  *.exe)
    # Chrome on Windows cannot keep its profile on the WSL filesystem.
    windows_temp=$(cd /mnt/c && /mnt/c/Windows/System32/cmd.exe /d /c 'echo %TEMP%' 2>/dev/null | tr -d '\r')
    profile_root=$(wslpath -u "$windows_temp") || { echo "browser-check: no Windows TEMP directory" >&2; exit 2; }
    pass+=(--profile-root "$profile_root")
    ;;
esac
if [ -z "$chrome" ]; then
  for candidate in google-chrome google-chrome-stable chromium chromium-browser; do
    if command -v "$candidate" >/dev/null; then chrome=$(command -v "$candidate"); break; fi
  done
fi
if [ -z "$chrome" ]; then
  chrome=$(ls -d "$HOME"/.cache/ms-playwright/chromium-*/chrome-linux*/chrome 2>/dev/null | sort -V | tail -1 || true)
fi
missing=()
if (( check )); then
  [ -n "$chrome" ] && [ -x "$chrome" ] || missing+=("Chrome (set AMPER_CHROME)")
  command -v node >/dev/null || missing+=(node)
fi
if (( build )); then command -v wasm-bindgen >/dev/null || missing+=(wasm-bindgen); fi
if (( ${#missing[@]} )); then
  echo "browser-check: not run, missing: ${missing[*]}" >&2
  exit 77
fi
if (( build )); then
  wanted=$(sed -n '/^name = "wasm-bindgen"$/{n;s/version = "\(.*\)"/\1/p}' Cargo.lock)
  have=$(wasm-bindgen --version | awk '{print $2}')
  if [ "$wanted" != "$have" ]; then
    echo "browser-check: wasm-bindgen CLI is $have, Cargo.lock needs $wanted" >&2
    exit 77
  fi
fi

target=${CARGO_TARGET_DIR:-target}
# The loopback match server the page joins, from the same example built natively.
server="$target/debug/examples/browser_check"
if (( build )); then
  scripts/with-sccache cargo build --locked -p amper_client --features net-server --example browser_check
fi
[ -x "$server" ] || { echo "browser-check: $server is not built" >&2; exit 2; }
status=0
for backend in "${backends[@]}"; do
  site="$target/browser-check/$backend"
  if (( build )); then
    # The launcher keeps WebGL2 as the build for browsers without SIMD.
    simd=()
    if [ "$backend" = webgpu ]; then simd=(--config .cargo/simd.toml); fi
    scripts/with-sccache cargo build --locked --release --target wasm32-unknown-unknown \
      -p amper_client --features "net,$backend" --example browser_check "${simd[@]}"
    rm -rf "$site"
    mkdir -p "$site"
    wasm-bindgen --target web --no-typescript --out-dir "$site" \
      "$target/wasm32-unknown-unknown/release/examples/browser_check.wasm"
    cp crates/amper_client/examples/browser_check/index.html \
      crates/amper_client/examples/browser_check/fixture.zpak "$site/"
  fi
  [ -f "$site/browser_check_bg.wasm" ] || { echo "browser-check: $site is not built" >&2; exit 2; }
  (( check )) || continue
  result=0
  output=()
  if (( long )); then output=(--long-output "${long_output:-$site/keepalive-long.json}"); fi
  node ci/browser/check.mjs --site "$site" --chrome "$chrome" --server "$server" --backend "$backend" "${pass[@]}" "${output[@]}" || result=$?
  (( result > status )) && status=$result
done
exit "$status"
