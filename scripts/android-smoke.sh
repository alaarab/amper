#!/usr/bin/env bash
# Run from the engine root with a dedicated x86_64 AVD.
set -euo pipefail
: "${ANDROID_HOME:?Set ANDROID_HOME}"
apk=${1:-target/android/dev.amper.hello_window-x86_64-debug.apk}
avd=${AMPER_AVD:-amper-smoke}
port=${AMPER_EMULATOR_PORT:-5584}
serial=emulator-$port
out=${AMPER_SMOKE_OUT:-.scratch/android}
mkdir -p "$out"
[[ -f "$apk" ]] || { echo "Missing $apk" >&2; exit 1; }
command -v magick >/dev/null
adb="$ANDROID_HOME/platform-tools/adb"
device() { timeout 180 "$adb" -s "$serial" "$@"; }
javac --release 8 -Xlint:-options -cp "$ANDROID_HOME/platforms/android-36/android.jar" \
  -d "$out" scripts/AndroidPinch.java
"$ANDROID_HOME/build-tools/36.0.0/d8" --min-api 26 --output "$out" "$out/AndroidPinch.class"
if [[ ${AMPER_USE_RUNNING_AVD:-0} == 1 ]]; then
  device emu avd name | tr -d '\r' | grep -Fx "$avd" >/dev/null
  pid=
elif "$adb" devices | grep -q "^$serial[[:space:]]"; then
  echo "$serial already in use" >&2
  exit 1
else
  "$ANDROID_HOME/emulator/emulator" -avd "$avd" -port "$port" -no-window -no-audio -no-boot-anim \
    -no-snapshot -read-only -gpu swiftshader -skin 960x640 >"$out/emulator.log" 2>&1 &
  pid=$!
fi
cleanup() {
  if (( $? != 0 )); then sleep 5; fi # Allow crash_dump to finish.
  timeout 25 "$adb" -s "$serial" logcat -d >"$out/logcat.txt" || true
  if [[ -n "$pid" ]] && kill -0 "$pid" 2>/dev/null; then
    kill "$pid" || true
    timeout 20 tail --pid="$pid" -f /dev/null || kill -KILL "$pid" 2>/dev/null || true
    wait "$pid" || true
  fi
}
trap cleanup EXIT
deadline=$((SECONDS+900))
until [[ $(device shell getprop sys.boot_completed 2>/dev/null || true) == 1 ]]; do
  if [[ -n "$pid" ]] && ! kill -0 "$pid"; then tail "$out/emulator.log"; exit 1; fi
  (( SECONDS < deadline )) || { echo "Timed out waiting for Android boot" >&2; exit 1; }
  sleep 2
done
[[ $(device shell getprop ro.product.cpu.abi) == x86_64 ]]
# On a clean API 35 image the first wallpaper overlay lands after boot_completed.
# Its resource change relaunches any foreground activity, even during input.
if [[ -n "$pid" ]]; then
  until device shell cmd overlay list android | grep -F '[x] com.android.systemui:dynamic' >/dev/null; do
    (( SECONDS < deadline )) || { echo "Timed out waiting for the system theme" >&2; exit 1; }
    sleep 2
  done
fi
device shell input keyevent KEYCODE_WAKEUP
device shell wm dismiss-keyguard
if [[ $apk == *.aab ]]; then
  : "${BUNDLETOOL:?Set BUNDLETOOL to test the starter debug bundle}"
  timeout 240 java -jar "$BUNDLETOOL" build-apks --bundle="$apk" --output="$out/game.apks" \
    --overwrite --connected-device --device-id="$serial" --adb="$adb" \
    --ks="$HOME/.android/amper-debug.keystore" --ks-key-alias=androiddebugkey --ks-pass=pass:android
  timeout 240 java -jar "$BUNDLETOOL" install-apks --apks="$out/game.apks" \
    --device-id="$serial" --adb="$adb"
else
  device install -r "$apk"
fi
package=dev.amper.hello_window
launch() { device shell am start -W -a android.intent.action.MAIN -c android.intent.category.LAUNCHER -f 0x10200000 -n "$package/android.app.NativeActivity"; }
device logcat -c
launch
app=$(device shell pidof "$package")
expect_log() {
  local until_time=$((SECONDS+180))
  until device logcat --pid="$app" -d | grep -F "$1" >/dev/null; do
    if (( SECONDS >= until_time )) || [[ $(device shell pidof "$package") != "$app" ]]; then
      echo "Missing $1, see $out/logcat.txt" >&2
      return 1
    fi
    sleep 1
  done
}
frame() {
  local until_time=$((SECONDS+120))
  while (( SECONDS < until_time )); do
    if ! device shell dumpsys window | grep -F mCurrentFocus | grep -F "$package/" >/dev/null; then
      sleep 1
      continue
    fi
    device exec-out screencap -p >"$out/$1.png"
    # Check the blue-grey clear and bright text in the centre, away from system bars.
    if magick "$out/$1.png" -gravity center -crop '80%x40%+0+0' -depth 8 rgb:- |
      python3 -c '
import sys
data = sys.stdin.buffer.read()
pixels = list(zip(data[::3], data[1::3], data[2::3]))
clear = sum(10 < r < g < b < 150 and b-r > 10 for r,g,b in pixels)
text = sum(min(pixel) > 190 for pixel in pixels)
sys.exit(not (clear > len(pixels)*0.6 and text > 200))'; then
      return
    fi
    sleep 1
  done
  echo "No greeting in $out/$1.png" >&2
  return 1
}
expect_log 'Loaded Inter-Regular.ttf'
expect_log 'Amper adapter Vulkan'
expect_log 'Amper presented on new surface'
frame boot
for _ in 1 2 3; do device shell input tap 200 200; done
expect_log 'Hello gesture Tap'
device shell input swipe 120 200 480 300 1100
expect_log 'Hello gesture Drag'
device shell rm -f /data/local/tmp/amper-pinch.dex
device push "$out/classes.dex" /data/local/tmp/amper-pinch.dex
device shell chmod 444 /data/local/tmp/amper-pinch.dex
device shell CLASSPATH=/data/local/tmp/amper-pinch.dex app_process /system/bin AndroidPinch
expect_log 'Hello gesture Pinch'
device logcat --pid="$app" -d >"$out/boot.txt"
device logcat -c
device shell input keyevent KEYCODE_HOME
expect_log 'Hello suspended'
launch
expect_log 'Hello resumed'
expect_log 'Amper presented on new surface'
frame resumed
echo "Android smoke passed. See $out"
