#!/usr/bin/env bash
# Startup and frame time of each downstream game built against this engine checkout, recorded per
# release and compared with the last one. docs/ci.md "Game performance".
#
#   ci/game-perf.sh [--windows] [--runs N] [--only ALIAS[,ALIAS]] [--no-record] [--tag]
#
# AMPER_GAME_PERF_LIST names a local, untracked list with one game per line:
#   ALIAS SOURCE PACKAGE [dir=DIR] [bin=BIN] [ref=REF] [ARGS...]
# Exit status: 0 pass, 1 a game is more than 10% slower than the last release, 2 a setup error or
# a game that could not be built or measured, 3 a slowdown the launches are too uneven to judge, 75 the machine or Windows desktop is busy: retry later.
set -euo pipefail
root=$(cd "$(dirname "$0")/.." && pwd)
platform=linux runs=5 only= priority=normal
record=()
usage() { sed -n '5p' "$0" | sed 's/^# *//' >&2; exit 2; }
while (( $# )); do
  case $1 in
    --windows) platform=windows ;;
    --runs) [[ ${2:-} =~ ^[1-9][0-9]?$ ]] || usage; runs=$2; shift ;;
    --only) [[ -n ${2:-} ]] || usage; only=$2; shift ;;
    --no-record) record=(--no-record) ;;
    --tag) priority=release ;;
    *) usage ;;
  esac
  shift
done
list=${AMPER_GAME_PERF_LIST:-}
[[ -n $list && -f $list ]] || { echo "Set AMPER_GAME_PERF_LIST to the local game list" >&2; exit 2; }
window=${AMPER_GAME_PERF_WINDOW:-2+10}
idle_needed=${AMPER_GAME_PERF_IDLE:-600}
helper=$root/ci/game-perf.py
games=$(python3 "$helper" games "$list" ${only:+--only "$only"}) || exit 2
[[ -n $games ]] || { echo "No game matches --only $only" >&2; exit 2; }

export CARGO_TARGET_DIR="${CARGO_TARGET_DIR:-$HOME/.cache/amper-build/game-perf}"
# Four games' release builds with debug info take tens of GB. Debug info does not change the code.
export CARGO_PROFILE_RELEASE_DEBUG=${CARGO_PROFILE_RELEASE_DEBUG:-false}
mkdir -p "$CARGO_TARGET_DIR/out"
out=$(mktemp -d "$CARGO_TARGET_DIR/out/games-$(date +%Y%m%d-%H%M%S).XXXXXX")
work=$CARGO_TARGET_DIR/game-perf-src
echo "Results in $out"
git -C "$root" rev-parse HEAD >"$out/revision"
label=amper-game-perf-$$
toolchain=$(sed -n 's/^channel = "\(.*\)"/\1/p' "$root/rust-toolchain.toml")
pids=()
cleanup() {
  local pid
  for pid in "${pids[@]}"; do kill "$pid" 2>/dev/null || true; done
  [[ -z ${win:-} ]] || rm -rf -- "$win"
  # The disposable game checkouts hold the games' assets; keep them only with AMPER_GAME_PERF_KEEP=1.
  [[ ${AMPER_GAME_PERF_KEEP:-} == 1 ]] || rm -rf -- "$work"
}
trap cleanup EXIT
trap 'exit 130' INT
trap 'exit 143' TERM

# One command inside the optional heavy queue and lock, after a quiet-host wait (ci/perf-step.py).
# Returns the command's status; 75 means the host was busy.
step() {
  local lock=$1 tag=$2 limit=$3 code=0
  shift 3
  local -a prefix=()
  if [[ $tag != build ]]; then wait_quiet || return; fi
  if [[ $lock != capture && -n ${AMPER_HEAVY:-} ]]; then
    read -r -a prefix <<< "$AMPER_HEAVY"
    prefix+=(--priority "$priority" --timeout $((limit / 60 + 1)) --label "$label" --)
  fi
  if [[ $lock != build && -n ${AMPER_LOCK_RUNNER:-} ]]; then
    prefix+=("$AMPER_LOCK_RUNNER" lock "$lock" --)
  fi
  PERF_QUEUED_AT=$EPOCHREALTIME "${prefix[@]}" python3 "$root/ci/perf-step.py" "$out" "$tag" "$limit" "$@" || code=$?
  return "$code"
}
wait_quiet() {
  local code=0
  python3 "$root/ci/perf-step.py" "$out" "$label" 0 || code=$?
  if (( code == 75 )); then return 75; fi
  if (( code )); then exit 2; fi
}

if [[ $platform == windows ]]; then
  ps=/mnt/c/Windows/System32/WindowsPowerShell/v1.0/powershell.exe
  [[ -x $ps ]] || { echo "Needs Windows interop" >&2; exit 2; }
  temp=$(wslpath -u "$("$ps" -NoProfile -Command '$env:TEMP' | tr -d '\r')")
  win=$(mktemp -d "$temp/amper-game-perf.XXXXXX")
  cp "$root/ci/game-perf.ps1" "$win/"
  # Each game's binary, plus installed builds' process names from AMPER_GAME_PERF_PROCESSES (comma separated).
  names=$(cut -f5 <<< "$games" | paste -sd,)${AMPER_GAME_PERF_PROCESSES:+,$AMPER_GAME_PERF_PROCESSES}
  # Check before the series only: a game window resets the desktop's last-input time.
  idle_gate() {
    local state idle
    state=$("$ps" -NoProfile -NonInteractive -ExecutionPolicy Bypass -File "$(wslpath -w "$win/game-perf.ps1")" \
      -Mode idle -Names "$names" | tr -d '\r') || { echo "Idle check failed" >&2; exit 2; }
    idle=$(sed -n 's/^idle //p' <<< "$state")
    echo "windows $(date -Is) idle ${idle}s $(grep '^running' <<< "$state" | paste -sd' ')" >>"$out/load"
    if grep -q '^running' <<< "$state"; then
      echo "inconclusive: a game is running on Windows ($(grep '^running' <<< "$state" | paste -sd' '))" >&2
      exit 75
    fi
    if [[ ! $idle =~ ^[0-9]+$ ]] || (( idle < idle_needed )); then
      echo "inconclusive: Windows desktop idle ${idle}s, need ${idle_needed}s" >&2
      exit 75
    fi
  }
  idle_gate
  dxc=$(timeout -k 10s 600 "$root/ci/fetch-dxc.sh") || { echo "DXC fetch failed or timed out" >&2; exit 2; }
else
  icd=${AMPER_LVP_ICD:-/usr/share/vulkan/icd.d/lvp_icd.json}
  [[ -f $icd ]] || { echo "No Lavapipe ICD at $icd (set AMPER_LVP_ICD)" >&2; exit 2; }
  command -v Xvfb >/dev/null || { echo "Needs Xvfb" >&2; exit 2; }
fi

# The record keeps only the generic line in `error`; details stay in error.log beside it.
fail() { echo "$2" >"$out/$1/error"; return 1; }

# A disposable checkout of the game at REF (default origin/main), with LFS content from the source's store.
prepare() {
  local alias=$1 src=$2 ref=$3 dest=$work/$1 rev gitdir
  git -C "$src" rev-parse --git-dir >/dev/null 2>&1 || fail "$alias" "no Git clone at the configured source" || return
  ref=${ref:-origin/main}
  rev=$(git -C "$src" rev-parse --verify -q "$ref^{commit}") ||
    fail "$alias" "the configured ref is not in the source clone" || return
  gitdir=$(cd "$src" && cd "$(git rev-parse --git-common-dir)" && pwd)
  rm -rf -- "$dest"
  mkdir -p "$work"
  GIT_LFS_SKIP_SMUDGE=1 git clone -q --shared --no-checkout "$src" "$dest"
  git -C "$dest" config lfs.storage "$gitdir/lfs"
  GIT_LFS_SKIP_SMUDGE=1 git -C "$dest" -c advice.detachedHead=false checkout -q --detach "$rev"
  if git -C "$dest" lfs env >/dev/null 2>&1; then
    git -C "$dest" lfs checkout >/dev/null 2>&1 || true
  fi
  echo "$rev" >"$out/$alias/game-revision"
  echo "$alias: game $(git -C "$dest" log -1 --format='%h %cd' --date=short)"
}

build() {
  local alias=$1 dir=$2 package=$3 bin=$4 code=0 workspace=$work/$1/$2
  local -a update=()
  python3 "$helper" patch "$root" "$workspace" >"$out/$alias/locked" 2>"$out/$alias/error.log" ||
    fail "$alias" "no engine crate to patch in the game's Cargo.lock" || return
  cp "$workspace/.cargo/config.toml" "$out/$alias/cargo-config.toml"
  # Move the locked engine packages to the patched checkout before building.
  for spec in $(cat "$out/$alias/locked"); do update+=(-p "$spec"); done
  (cd "$workspace" && RUSTUP_TOOLCHAIN=$toolchain cargo update "${update[@]}") >"$out/$alias/update.log" 2>&1 ||
    fail "$alias" "cargo update to this engine failed" || return
  if [[ $platform == windows ]]; then
    (cd "$root" && step build build 5400 bash -ec 'source ci/windows-env.sh; cd "$1"; shift
      exec "$0" cargo zigbuild --target "$target" "$@"' "$root/scripts/with-sccache" "$workspace" --release \
      --message-format=json-render-diagnostics -p "$package" --bin "$bin") \
      >"$out/$alias/build.json" 2>"$out/$alias/build.log" || code=$?
  else
    (cd "$workspace" && export RUSTUP_TOOLCHAIN=$toolchain && step build build 5400 \
      "$root/scripts/with-sccache" cargo build --release \
      --message-format=json-render-diagnostics -p "$package" --bin "$bin") \
      >"$out/$alias/build.json" 2>"$out/$alias/build.log" || code=$?
  fi
  if (( code )); then
    grep -E '^error' "$out/$alias/build.log" | sort -u | head -n 20 >"$out/$alias/error.log" || true
    fail "$alias" "build failed (exit $code)" || return
  fi
  python3 "$helper" built "$out/$alias/build.json" "$root" "$package" "$bin" 2>"$out/$alias/error.log" >"$out/$alias/exe" ||
    fail "$alias" "the build used engine crates from outside this checkout, or made no executable" || return
}

(cd "$root" && cargo --version) >"$out/toolchain" 2>&1 || true
declare -A exe=()
while IFS=$'\t' read -r alias src dir package bin ref; do
  mkdir -p "$out/$alias"
  if prepare "$alias" "$src" "$ref" && build "$alias" "$dir" "$package" "$bin"; then
    exe[$alias]=$(cat "$out/$alias/exe")
  else
    echo "$alias: $(cat "$out/$alias/error"); see $out/$alias" >&2
  fi
done <<< "$games"
(( ${#exe[@]} )) || { python3 "$helper" report "$out" --platform "$platform" --no-record --window "$window" || true; exit 2; }

# One launch; a busy host is retried AMPER_GAME_PERF_RETRIES times (3) before the series gives up.
launch() {
  local alias=$1 mode=$2 i=$3 profile=$4 dir=$5 attempt code
  local log=$out/$alias/$mode-$i.log
  local -a args=(--list "$list" --alias "$alias" --platform "$platform" --profile "$profile" --log "$log"
    --window "$window" --timeout "${AMPER_GAME_PERF_TIMEOUT:-240}")
  if [[ $platform == windows ]]; then
    local wlog=$win/$alias/$mode-$i.log
    args=(--list "$list" --alias "$alias" --platform windows --log "$wlog" --log-windows "$(wslpath -w "$wlog")"
      --profile "$(wslpath -w "$profile")" --exe "$(wslpath -w "$win/$alias/${exe[$alias]##*/}")"
      --cwd "$(wslpath -w "$work/$alias/$dir")" --powershell "$ps" --script "$(wslpath -w "$win/game-perf.ps1")"
      --window "$window" --timeout "${AMPER_GAME_PERF_TIMEOUT:-240}")
  else
    args+=(--exe "${exe[$alias]}" --cwd "$work/$alias/$dir")
  fi
  for attempt in $(seq "${AMPER_GAME_PERF_RETRIES:-3}"); do
    code=0
    # A cold launch always starts from an empty profile, also when it is retried.
    if [[ $mode == cold ]]; then rm -rf -- "$profile"; mkdir -p "$profile"; fi
    step capture "$label" "$(( ${AMPER_GAME_PERF_TIMEOUT:-240} + 90 ))" python3 "$helper" launch "${args[@]}" || code=$?
    (( code == 75 )) || break
    echo "$alias $mode-$i: host busy, retrying" >&2
  done
  if [[ $platform == windows && -f $win/$alias/$mode-$i.log ]]; then cp "$win/$alias/$mode-$i.log" "$log"; fi
  (( code != 75 )) || exit 75
  return "$code"
}

if [[ $platform == linux ]]; then
  # One X server for the series, with Lavapipe and a null ALSA device. The display is the first free
  # one from 90, found by its socket: -displayfd needs a writable /tmp/.X11-unix, which WSLg mounts
  # read-only, while the abstract socket works everywhere.
  xvfb_started=
  for n in $(seq 90 189); do
    [[ -e /tmp/.X$n-lock || -e /tmp/.X11-unix/X$n ]] && continue
    grep -q "/tmp/.X11-unix/X$n\$" /proc/net/unix && continue
    Xvfb ":$n" -screen 0 1920x1080x24 -nolisten tcp 2>"$out/xvfb.log" &
    pids+=($!)
    for _ in $(seq 50); do
      grep -q "/tmp/.X11-unix/X$n\$" /proc/net/unix && { xvfb_started=$n; break 2; }
      kill -0 "${pids[-1]}" 2>/dev/null || break
      sleep 0.2
    done
    kill "${pids[-1]}" 2>/dev/null || true
  done
  [[ -n $xvfb_started ]] || { echo "Xvfb did not start, see $out/xvfb.log" >&2; exit 2; }
  printf 'pcm.!default { type null }\nctl.!default { type hw card 0 }\n' >"$out/asound.conf"
  export DISPLAY=:$xvfb_started ALSA_CONFIG_PATH=$out/asound.conf
  export VK_ICD_FILENAMES=$icd VK_DRIVER_FILES=$icd WGPU_BACKEND=vulkan LP_NUM_THREADS=${LP_NUM_THREADS:-4}
  # Pin every launch to the same CPUs: the rasteriser threads plus two for the game's own threads.
  # AMPER_GAME_PERF_CPUS sets another taskset list, or "none" to not pin.
  cpus=$(python3 "$helper" cpus --threads "$LP_NUM_THREADS") || exit 2
  export AMPER_GAME_PERF_CPUS=${cpus:-none}
  echo "$cpus" >"$out/cpus"
  echo "pinned to CPUs ${cpus:-(not pinned)}" | tee -a "$out/load"
  unset PULSE_SERVER WAYLAND_DISPLAY WAYLAND_SOCKET
else
  idle_gate
  export WGPU_BACKEND=dx12 WSLENV=${WSLENV:+$WSLENV:}WGPU_BACKEND
fi

echo "series start $(date -Is) $(cut -d' ' -f1 /proc/loadavg)" >>"$out/load"
measured=() # built games, in order
declare -A dirs=()
for alias in $(printf '%s\n' "${!exe[@]}" | sort); do
  measured+=("$alias")
  dirs[$alias]=$(awk -F'\t' -v a="$alias" '$1 == a { print $3 }' <<< "$games")
  if [[ $platform == windows ]]; then
    # A Windows folder, as shipped: the executable with DXC beside it.
    mkdir -p "$win/$alias"
    cp "${exe[$alias]}" "$dxc/dxcompiler.dll" "$dxc/dxil.dll" "$win/$alias/"
  fi
done
# One pair of each game per round, so a host that slows down for part of the series widens every game's
# spread instead of shifting one game's median.
for i in $(seq "$runs"); do
  for alias in "${measured[@]}"; do
    [[ ! -e $out/$alias/error ]] || continue
    if [[ $platform == windows ]]; then profile=$win/$alias/profile-$i; else profile=$out/$alias/profile-$i; fi
    rm -rf -- "$profile"; mkdir -p "$profile"
    # Cold starts with an empty profile; warm reuses the profile the cold launch left.
    if ! launch "$alias" cold "$i" "$profile" "${dirs[$alias]}" || ! launch "$alias" warm "$i" "$profile" "${dirs[$alias]}"; then
      echo "launch failed" >"$out/$alias/error"
      echo "$alias: launch failed, see $out/$alias" >&2
      continue
    fi
    rm -rf -- "$profile"
  done
done
echo "series end $(date -Is) $(cut -d' ' -f1 /proc/loadavg)" >>"$out/load"
python3 "$helper" report "$out" --platform "$platform" "${record[@]}" --window "$window"
