#!/usr/bin/env bash
# Build the iOS samples for the simulator, launch each on a fresh iPhone simulator and keep
# screenshots and logs under ios-sim/. Runs in the ios lane on a Mac (.gitboy.yml). The simulator it creates is
# deleted on exit. A host that offers a simulator queue sets AMPER_SIM_WRAPPER to a command prefix.
set -euo pipefail
cd "$(dirname "$0")/.."
out=$PWD/ios-sim
rm -rf "$out"; mkdir -p "$out"
[ -f "$HOME/.cargo/env" ] && . "$HOME/.cargo/env"
rustup target add aarch64-apple-ios-sim >/dev/null
# Use the pinned toolchain's own cargo and rustc, ahead of any other Rust on the host.
PATH="$(dirname "$(rustup which cargo)"):$PATH"
RUSTC=$(rustup which rustc)
export PATH RUSTC
xcodebuild -version | tee "$out/xcode.txt"

export CARGO_TARGET_DIR=${CARGO_TARGET_DIR:-$HOME/.cache/amper-ios-target}
# hello_window comes last: its intro pass has to act within 2.6 s, and a slow host that misses that
# must not keep the other samples from being checked.
examples=(touch_controls sign_in hello_window)
for example in "${examples[@]}"; do
  if [[ $example == hello_window ]]; then
    nice -n 19 scripts/ios-app "$example" --features intro
  else
    nice -n 19 scripts/ios-app "$example"
  fi | tee "$out/build-$example.txt"
done

# The newest iOS runtime and the newest iPhone it supports.
read -r runtime device < <(xcrun simctl list runtimes available -j | python3 -c '
import json, sys
rs = [r for r in json.load(sys.stdin)["runtimes"] if r["platform"] == "iOS"]
r = max(rs, key=lambda r: [int(p) for p in r["version"].split(".")])
phones = sorted((t["identifier"] for t in r["supportedDeviceTypes"] if t["productFamily"] == "iPhone"), key=lambda i: [int(n) for n in __import__("re").findall(r"\d+", i)] or [0])
print(r["identifier"], phones[-1])')
udid=$(xcrun simctl create "amper-ci-$$" "$device" "$runtime")
cleanup() {
  xcrun simctl shutdown "$udid" >/dev/null 2>&1 || true
  xcrun simctl delete "$udid" >/dev/null 2>&1 || true
}
trap cleanup EXIT
echo "simulator $udid ($device, $runtime)" | tee "$out/device.txt"

# Launch one sample, check it is still running after its first frames, send it to the
# background and bring it back: the surface and the process must survive both.
# A second pass turns the app to landscape before the same steps: after a resume the drawing
# must still fill the rotated screen. Each pass logs the view and Metal layer geometry.
run_one() {
  local example=$1 id=dev.amper.${1//_/-}
  local app=$CARGO_TARGET_DIR/ios/iphonesimulator/debug/$example.app
  xcrun simctl install "$udid" "$app"
  local pass
  for pass in portrait landscape; do
    local name=$example-$pass
    # The console stays attached while the app runs and ends when it is terminated.
    SIMCTL_CHILD_AMPER_IOS_ORIENTATION=$pass SIMCTL_CHILD_AMPER_IOS_GEOMETRY=1 \
      xcrun simctl launch --terminate-running-process --console-pty "$udid" "$id" \
      > "$out/$name-stdout.txt" 2>&1 < /dev/null &
    local console=$!
    wait_started "$name" "$id" || return 1
    sleep 20
    xcrun simctl io "$udid" screenshot "$out/$name-launch.png"
    alive "$name" "$id" launch "$example"
    background
    xcrun simctl launch "$udid" "$id" >/dev/null
    sleep 8
    xcrun simctl io "$udid" screenshot "$out/$name-resumed.png"
    alive "$name" "$id" resume "$example"
    xcrun simctl terminate "$udid" "$id"
    local attempt
    for attempt in $(seq 1 50); do
      kill -0 "$console" 2>/dev/null || break
      sleep 0.2
    done
    if kill -0 "$console" 2>/dev/null; then
      kill "$console" 2>/dev/null || true
      echo "$name console timeout after termination" >&2
      return 1
    fi
    wait "$console" 2>/dev/null || true
    grep -h "amper ios geometry" "$out/$name-stdout.txt" || true
  done
  [ "$example" = hello_window ] && intro_pass "$example" "$id"
  [ "$example" = touch_controls ] && save_pass "$example" "$id"
  [ "$example" = sign_in ] && input_pass "$example" "$id"
  return 0
}
# Background the intro on first presentation. Capture only after the same process
# resumes, finishes playing and reports one Metal layer.
intro_pass() {
  python3 ci/ios-intro.py "$udid" "$2" "$out/$1-intro"
}
# sign_in once more: sound stops for an interruption and returns with the player, and the focused
# text field takes what the on-screen keyboard sends (ci/ios-input.py). The screenshot shows the text.
input_pass() {
  SIMCTL_CHILD_AMPER_SIGN_IN_REFOCUS=1 SIMCTL_CHILD_AMPER_SIGN_IN_STATE="$out/$1-state" \
    xcrun simctl launch "$udid" "$2" >/dev/null
  sleep 8
  xcrun simctl io "$udid" screenshot "$out/$1-keyboard.png"
  PYTHONPATH=$(xcrun lldb -P) xcrun python3 ci/ios-input.py "$udid" "$2" "$out/$1" 2>&1 | tee "$out/$1-input.txt"
  xcrun simctl terminate "$udid" "$2"
}
# touch_controls counts how often it is put in the background and saves in its suspend hook. Close
# it there, as iOS does when it needs the memory: the count must be on disk, and the next start
# must go on from it.
put_away() {
  local home
  home=$(xcrun simctl get_app_container "$udid" "$1" data) || return
  python3 -c 'import json, sys; print(json.load(open(sys.argv[1]))["game"]["put_away"])' \
    "$home/Library/Application Support/amper-touch-controls/settings.json"
}
# Start the sample and wait until it draws its interface. A slow Mac needs longer than any fixed
# pause, and a game that has not started yet has nothing to save.
start_and_wait() {
  local text="$out/$1-save-$3-stdout.txt" try
  xcrun simctl launch --terminate-running-process --console-pty "$udid" "$2" > "$text" 2>&1 < /dev/null &
  for try in $(seq 1 120); do
    grep -q "$1 ready" "$text" && { echo "$1 $3 start: ready after ${try} s"; sleep 3; return; }
    sleep 1
  done
  echo "$1 did not start within 120 s" >&2
  cat "$text" >&2
  return 1
}
save_pass() {
  local before first second
  before=$(put_away "$2") || { echo "$1 saved nothing when it was suspended" >&2; return 1; }
  start_and_wait "$1" "$2" first || return 1
  background
  first=$(put_away "$2")
  xcrun simctl terminate "$udid" "$2"
  start_and_wait "$1" "$2" second || return 1
  xcrun simctl io "$udid" screenshot "$out/$1-after-closing.png"
  background
  second=$(put_away "$2")
  xcrun simctl terminate "$udid" "$2"
  echo "$1 save on suspend: $before, $first, $second" | tee "$out/$1-saves.txt"
  [ "$first" -eq $((before + 1)) ] && [ "$second" -eq $((first + 1)) ] && return
  echo "$1 lost a save made while it was suspended" >&2
  return 1
}
# Send the app to the background by opening Settings. A freshly booted simulator sometimes
# refuses the first launch, so try a few times.
background() {
  local try
  for try in 1 2 3; do
    xcrun simctl launch "$udid" com.apple.Preferences >/dev/null && { sleep 5; return; }
    sleep 3
  done
  echo "could not open Settings to background the app" >&2
  return 1
}
# Wait until the app has a process. The first launch on a freshly booted simulator can take longer
# than the pause before the first check, and an app that has not started yet is not a crash.
wait_started() {
  local try
  for try in $(seq 1 120); do
    xcrun simctl spawn "$udid" launchctl list |
      awk -v id="$2" '$1 ~ /^[0-9]+$/ && index($0, id) { found = 1 } END { exit !found }' &&
      { echo "$1: process after ${try} checks"; return; }
    sleep 1
  done
  echo "$1 did not start" >&2
  cat "$out/$1-stdout.txt" >&2 2>/dev/null || true
  return 1
}
alive() {
  # Read the whole list: grep -q would stop early and break the pipe under pipefail.
  xcrun simctl spawn "$udid" launchctl list | grep -F "$2" >/dev/null && return
  echo "$1 stopped after $3" >&2
  cat "$out/$1-stdout.txt" >&2 2>/dev/null || true
  xcrun simctl spawn "$udid" log show --last 3m --style compact \
    --predicate "process == \"${4:-$1}\"" > "$out/$1-log.txt" 2>&1 || true
  tail -60 "$out/$1-log.txt" >&2
  # Crash reports land in the host account's diagnostics folder, not the job's HOME.
  local reports=~$(id -un)/Library/Logs/DiagnosticReports
  eval reports="$reports"
  local report
  report=$(ls -t "$reports"/"${4:-$1}"*.ips 2>/dev/null | head -1) || true
  if [ -n "$report" ]; then
    cp "$report" "$out/"
    head -c 6000 "$report" >&2
  fi
  return 1
}
run_sim() {
  set -euo pipefail
  xcrun simctl boot "$udid"
  xcrun simctl bootstatus "$udid" -b >/dev/null
  for example in "$@"; do run_one "$example"; done
}
export SIMCTL_CHILD_RUST_BACKTRACE=1 SIMCTL_CHILD_RUST_LOG=info
export -f run_sim run_one intro_pass input_pass save_pass start_and_wait put_away wait_started alive background; export udid out CARGO_TARGET_DIR
${AMPER_SIM_WRAPPER:-} bash -c 'run_sim "$@"' run_sim "${examples[@]}"
echo "ios-sim: ${examples[*]} launched and resumed; screenshots in $out"
