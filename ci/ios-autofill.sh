#!/usr/bin/env bash
# Fill the sign_in sample's form from a stand-in password manager, with its sheet, on a fresh iPhone
# simulator, and turn it to check the safe area. Needs a Mac with Xcode and XcodeGen. Results,
# pictures and logs go to ios-autofill/.
# Usage: ci/ios-autofill.sh [REV ...]   checks this checkout, then the same sample on each older REV
# for comparison, where a failure is only reported. AUTOFILL_TESTS names the tests to run.
set -euo pipefail
cd "$(dirname "$0")/.."
root=$PWD out=$PWD/ios-autofill
rm -rf "$out"; mkdir -p "$out"
[ -f "$HOME/.cargo/env" ] && . "$HOME/.cargo/env"
rustup target add aarch64-apple-ios-sim >/dev/null
PATH="$(dirname "$(rustup which cargo)"):$PATH:/opt/homebrew/bin"
RUSTC=$(rustup which rustc)
export PATH RUSTC CARGO_TARGET_DIR=${CARGO_TARGET_DIR:-$HOME/.cache/amper-ios-target}
work=$(mktemp -d)
udid=
cleanup() {
  if [ -n "$udid" ]; then
    xcrun simctl shutdown "$udid" >/dev/null 2>&1 || true
    xcrun simctl delete "$udid" >/dev/null 2>&1 || true
  fi
  git worktree remove --force "$work/old" 2>/dev/null || true
  rm -rf "$work"
}
trap cleanup EXIT

sample() {
  (cd "$1" && nice -n 19 scripts/ios-app sign_in) > "$out/build-$2.txt" 2>&1 || { tail -40 "$out/build-$2.txt"; return 1; }
  cp -R "$CARGO_TARGET_DIR/ios/iphonesimulator/debug/sign_in.app" "$work/$2.app"
}
names=(this)
sample "$root" this
for rev in "$@"; do
  git worktree add --detach "$work/old" "$rev"
  cp crates/amper_client/examples/sign_in.rs "$work/old/crates/amper_client/examples/"
  sample "$work/old" "$rev"
  names+=("$rev")
  git worktree remove --force "$work/old"
done

cp -R ci/ios-autofill "$work/check"
(cd "$work/check" && xcodegen generate --quiet)
read -r runtime device < <(xcrun simctl list runtimes available -j | python3 -c '
import json, re, sys
rs = [r for r in json.load(sys.stdin)["runtimes"] if r["platform"] == "iOS"]
r = max(rs, key=lambda r: [int(p) for p in r["version"].split(".")])
phones = sorted((t["identifier"] for t in r["supportedDeviceTypes"] if t["productFamily"] == "iPhone"), key=lambda i: [int(n) for n in re.findall(r"\d+", i)] or [0])
print(r["identifier"], phones[-1])')
udid=$(xcrun simctl create "amper-autofill-$$" "$device" "$runtime")
echo "simulator $udid ($device, $runtime)" | tee "$out/device.txt"
xcrun simctl bootstatus "$udid" -b >/dev/null
nice -n 19 xcodebuild build-for-testing -project "$work/check/AutofillCheck.xcodeproj" -scheme AutofillCheck \
  -destination "id=$udid" -derivedDataPath "$work/derived" > "$out/build-vault.txt" 2>&1 || { grep -E 'error:|FAILED' "$out/build-vault.txt" | head -20; exit 1; }
check() {
  TEST_RUNNER_AUTOFILL_OUT=$2 xcodebuild test-without-building -project "$work/check/AutofillCheck.xcodeproj" \
    -scheme AutofillCheck -destination "id=$udid" -derivedDataPath "$work/derived" \
    -parallel-testing-enabled NO "-only-testing:AutofillUITests/AutofillTests/$1" >> "$2/test.txt" 2>&1
}
mkdir -p "$out/turn-on"
check testTurnOn "$out/turn-on" || tail -20 "$out/turn-on/test.txt"
cat "$out/turn-on/result.txt" || true
failed=0
for name in "${names[@]}"; do
  mkdir -p "$out/$name"
  xcrun simctl install "$udid" "$work/$name.app"
  for test in ${AUTOFILL_TESTS:-testMargins testFillFromTheUsername testFillFromThePassword testFillNewAccount testTapBesideKeyboard}; do
    if ! check "$test" "$out/$name"; then
      echo "$name $test: FAILED"
      [ "$name" != this ] || failed=1
    fi
  done
  echo "== $name"; cat "$out/$name/result.txt" 2>/dev/null || tail -30 "$out/$name/test.txt"
done
exit $failed
