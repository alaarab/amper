#!/usr/bin/env bash
# Build the iOS sample for the simulator, launch it on a fresh iPhone simulator and keep a screenshot
# and its log under ios-sim/. Runs in the ios lane on a Mac (.gitboy.yml). The simulator it creates is
# deleted on exit. A host that offers a simulator queue sets AMPER_SIM_WRAPPER to a command prefix.
set -euo pipefail
cd "$(dirname "$0")/.."
out=$PWD/ios-sim
rm -rf "$out"; mkdir -p "$out"
[ -f "$HOME/.cargo/env" ] && . "$HOME/.cargo/env"
rustup target add aarch64-apple-ios-sim >/dev/null
# rustup may be installed without its cargo proxies on PATH.
command -v cargo >/dev/null || PATH="$(dirname "$(rustup which cargo)"):$PATH"
xcodebuild -version | tee "$out/xcode.txt"

export CARGO_TARGET_DIR=${CARGO_TARGET_DIR:-$HOME/.cache/amper-ios-target}
nice -n 19 scripts/ios-app hello_window | tee "$out/build.txt"
app=$(tail -1 "$out/build.txt")

runtime=$(xcrun simctl list runtimes available -j | python3 -c '
import json, sys
rs = [r for r in json.load(sys.stdin)["runtimes"] if r["platform"] == "iOS"]
print(max(rs, key=lambda r: [int(p) for p in r["version"].split(".")])["identifier"])')
device=$(xcrun simctl list devicetypes -j | python3 -c '
import json, sys
names = [t["identifier"] for t in json.load(sys.stdin)["devicetypes"] if t["name"].startswith("iPhone")]
print(names[-1])')
udid=$(xcrun simctl create "amper-ci-$$" "$device" "$runtime")
cleanup() {
  xcrun simctl shutdown "$udid" >/dev/null 2>&1 || true
  xcrun simctl delete "$udid" >/dev/null 2>&1 || true
}
trap cleanup EXIT
echo "simulator $udid ($device, $runtime)" | tee "$out/device.txt"

run_sim() {
  set -euo pipefail
  xcrun simctl boot "$udid"
  xcrun simctl bootstatus "$udid" -b >/dev/null
  xcrun simctl install "$udid" "$app"
  xcrun simctl launch --terminate-running-process \
    --stdout="$out/stdout.txt" --stderr="$out/stderr.txt" "$udid" dev.amper.hello-window
  sleep 20
  xcrun simctl io "$udid" screenshot "$out/launch.png"
  xcrun simctl spawn "$udid" launchctl list | grep -q dev.amper.hello-window ||
    { echo "hello_window is no longer running" >&2; cat "$out/stderr.txt" >&2; return 1; }
  # Rotate and background, then bring it back: the surface must survive both.
  xcrun simctl ui "$udid" appearance dark >/dev/null 2>&1 || true
  xcrun simctl launch "$udid" com.apple.Preferences >/dev/null
  sleep 5
  xcrun simctl launch "$udid" dev.amper.hello-window >/dev/null
  sleep 8
  xcrun simctl io "$udid" screenshot "$out/resumed.png"
  xcrun simctl spawn "$udid" launchctl list | grep -q dev.amper.hello-window ||
    { echo "hello_window did not survive background and resume" >&2; cat "$out/stderr.txt" >&2; return 1; }
}
export -f run_sim; export udid app out
${AMPER_SIM_WRAPPER:-} bash -c run_sim
echo "ios-sim: launched, resumed, screenshots in $out"
