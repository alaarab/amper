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
examples=(hello_window touch_controls)
for example in "${examples[@]}"; do
  nice -n 19 scripts/ios-app "$example" | tee "$out/build-$example.txt"
done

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
  xcrun simctl spawn "$udid" launchctl list | grep -q "$2" && return
  echo "$1 stopped after $3" >&2
  cat "$out/$1-stderr.txt" >&2
  return 1
}
run_sim() {
  set -euo pipefail
  xcrun simctl boot "$udid"
  xcrun simctl bootstatus "$udid" -b >/dev/null
  for example in "$@"; do run_one "$example"; done
}
export -f run_sim run_one alive; export udid out CARGO_TARGET_DIR
${AMPER_SIM_WRAPPER:-} bash -c 'run_sim "$@"' run_sim "${examples[@]}"
echo "ios-sim: ${examples[*]} launched and resumed; screenshots in $out"
