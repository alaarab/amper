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
examples=(hello_window touch_controls sign_in)
for example in "${examples[@]}"; do
  nice -n 19 scripts/ios-app "$example" | tee "$out/build-$example.txt"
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
run_one() {
  local example=$1 id=dev.amper.${1//_/-}
  local app=$CARGO_TARGET_DIR/ios/iphonesimulator/debug/$example.app
  xcrun simctl install "$udid" "$app"
  xcrun simctl launch --terminate-running-process \
    --stdout="$out/$example-stdout.txt" --stderr="$out/$example-stderr.txt" "$udid" "$id"
  sleep 20
  xcrun simctl io "$udid" screenshot "$out/$example-launch.png"
  alive "$example" "$id" launch
  xcrun simctl launch "$udid" com.apple.Preferences >/dev/null
  sleep 5
  xcrun simctl launch "$udid" "$id" >/dev/null
  sleep 8
  xcrun simctl io "$udid" screenshot "$out/$example-resumed.png"
  alive "$example" "$id" resume
  xcrun simctl terminate "$udid" "$id"
}
alive() {
  # Read the whole list: grep -q would stop early and break the pipe under pipefail.
  xcrun simctl spawn "$udid" launchctl list | grep -F "$2" >/dev/null && return
  echo "$1 stopped after $3" >&2
  cat "$out/$1-stdout.txt" "$out/$1-stderr.txt" >&2 2>/dev/null || true
  xcrun simctl spawn "$udid" log show --last 3m --style compact \
    --predicate "process == \"$1\"" > "$out/$1-log.txt" 2>&1 || true
  tail -60 "$out/$1-log.txt" >&2
  # Crash reports land in the host account's diagnostics folder, not the job's HOME.
  local reports=~$(id -un)/Library/Logs/DiagnosticReports
  eval reports="$reports"
  local report
  report=$(ls -t "$reports"/"$1"*.ips 2>/dev/null | head -1) || true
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
export -f run_sim run_one alive; export udid out CARGO_TARGET_DIR
${AMPER_SIM_WRAPPER:-} bash -c 'run_sim "$@"' run_sim "${examples[@]}"
echo "ios-sim: ${examples[*]} launched and resumed; screenshots in $out"
