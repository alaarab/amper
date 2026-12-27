# Export an Android game

Build an APK for a phone and an Android App Bundle (AAB) for distribution
in one command. Both use NativeActivity and the same Rust library and
install-time assets. You do not need Gradle or Android Studio.

## 1. Install the tools

Use a Linux host with Bash, Python 3.9 or newer, a JDK (tested with 21),
Rust and the Android SDK command-line tools. Set `JAVA_HOME` to the JDK.
Download the **all** jar from the
[bundletool releases](https://github.com/google/bundletool/releases)
(tested with 1.18.2). Point `BUNDLETOOL` at that file.

```sh
export ANDROID_HOME="$HOME/Android/Sdk"
export ANDROID_NDK_HOME="$ANDROID_HOME/ndk/28.2.13676358"
export BUNDLETOOL="$HOME/Android/bundletool-all-1.18.2.jar"
export PATH="$ANDROID_HOME/cmdline-tools/latest/bin:$ANDROID_HOME/platform-tools:$PATH"
sdkmanager 'platforms;android-36' 'build-tools;36.0.0' 'ndk;28.2.13676358' platform-tools
rustup target add aarch64-linux-android x86_64-linux-android
cargo install cargo-ndk --version 4.1.2 --locked
```

From the engine root, install the CLI and export the starter.

```sh
cargo install --path crates/amper_tools --bin amper --locked
amper export android
adb install -r target/android/dev.amper.hello_window-both-debug.apk
```

Open **Hello, Amper**. The greeting uses Inter from the APK. The exporter
also writes `dev.amper.hello_window-both-debug.aab` in the same directory.
Use `--abi arm64-v8a` for a phone or `--abi x86_64` for the emulator to
build only that library. Use `--out DIR` to choose another directory.
The minimum is Android 8 (API 26). The target is API 36.

## 2. Connect your game

Add a library to your game package. Keep your desktop binary.

```toml
[lib]
crate-type = ["cdylib", "rlib"]
```

In the library, export the Android entry point. Use your existing game
constructor and config. Add `amper_platform` alongside `amper_client`
to read assets. Here `MyGame::new` takes a font as its second argument.

```rust,ignore
#[cfg(target_os = "android")]
#[unsafe(no_mangle)]
pub fn android_main(activity: amper_client::app::AndroidApp) {
    let font = amper_platform::android::read_asset(&activity, "fonts/ui.ttf")
        .expect("package fonts/ui.ttf");
    let result = amper_client::app::run_android(activity, config(), move |cx| {
        MyGame::new(cx, amper_client::DataPath::from_bytes("ui.ttf", font, 0))
    });
    if let Err(error) = result {
        eprintln!("{error}");
    }
}
```

Put `fonts/ui.ttf` and any other shipping files (including baked `.zpak`
files) under `assets/`. Paths are case sensitive. The exporter copies
non-hidden files into the base module. It rejects symlinks and common
keystore extensions. Keep source files and secrets outside this directory.
Read assets by relative name. They are not ordinary filesystem paths.

`read_asset` returns all bytes of a file, and a `DataPath` made from them holds them for as long as the
game runs. That suits fonts and other small files. For models, use `android_asset` instead:

```rust,ignore
let hero = amper_client::app::android_asset(&activity, "models/hero.zpak")?;
let id = cx.assets.request_path(hero, None, false)?;
```

It copies the file to the app's private storage the first time each installed version asks for it, and
returns an ordinary path from which the model is unpacked piece by piece. Later starts find the copy
there. An update deletes the copies of the version before, also those of files the game no longer asks
for. The copies take storage a second time, are not part of the user's backup, and make the first start
after an install longer. When the storage is full, the bytes stay in memory as with `read_asset`.

That first copy can take seconds for large packs, and Android waits for the thread that runs `android_main`: if the
player touches the screen or switches away meanwhile, Android can report that the app is not responding. Copy large
packs on a thread of your own with a clone of the activity, show a loading screen, and request each model once its
path is there.

For later reads, clone the activity before passing it to the shell.

From your game workspace with a current Cargo.lock, run:

```sh
amper export android --package my-game --id org.example.mygame \
  --label 'My Game' --assets assets --abi arm64-v8a
```

Use `--manifest path/to/Cargo.toml` for another workspace. Paths are
relative to the command's working directory. The library defaults to the
package name with hyphens changed to underscores. Pass `--lib NAME` if
your library has a different name. The template provides a launcher
activity. Add `--icon icon.png` for a launcher image (192 × 192) and
`--internet` for network access. Set
`--orientation sensorLandscape` or `--orientation sensorPortrait` to
request a specific layout. By default the system chooses. Link native
dependencies statically. Only the named library is bundled for each ABI.
Store services and on-demand delivery are separate.

For WebTransport with a pinned certificate, supply the server's certificate hash as usual.
WebTransport with the Android system trust store also needs the Kotlin component of
`rustls-platform-verifier`. The native-only exporter does not bundle it. For that setup, use
an Android application that includes the component matching `rustls-platform-verifier-android`
in your Cargo lockfile. See the [Android setup](https://github.com/rustls/rustls-platform-verifier#android).

## 3. Sign a release

Debug builds reuse `~/.android/amper-debug.keystore`. Never distribute
that key. Create a private upload key once, outside the repository. Back
it up securely. Keep the key and passwords out of version control.

```sh
mkdir -p "$HOME/.android"
export AMPER_KEYSTORE="$HOME/.android/my-game-upload.p12"
export AMPER_KEY_ALIAS=upload
keytool -genkeypair -keystore "$AMPER_KEYSTORE" -storetype PKCS12 \
  -alias "$AMPER_KEY_ALIAS" -keyalg RSA -keysize 3072 -validity 10000
```

Use a secret manager in CI. In Bash, read the password without echoing it.
For a JKS with a different key password, also set `AMPER_KEY_PASS`.

```sh
read -rsp 'Store password: ' AMPER_STORE_PASS
export AMPER_STORE_PASS
amper export android --package my-game --id org.example.mygame \
  --label 'My Game' --assets assets --version-code 2 --version-name 1.1 --release
unset AMPER_STORE_PASS AMPER_KEY_PASS
```

Increase the version code on each upload. Release builds require a key.
The exporter checks APK signing and 16 KiB alignment, signs the bundle
with jarsigner and validates it with bundletool. A self-signed certificate
warning is normal for an upload key. Install the APK directly. Upload
the AAB to your distribution service. Android rejects an update signed
by a different key. Use a separate debug application ID to keep both.

## 4. Check a frame and input

On a Linux host with KVM and ImageMagick 7, create a dedicated AVD once.
Run these commands from the engine root.

```sh
sdkmanager emulator 'system-images;android-35;default;x86_64'
echo no | avdmanager create avd -n amper-smoke -k 'system-images;android-35;default;x86_64'
amper export android --abi x86_64
bash scripts/android-smoke.sh
```

Use the API 35 default image above. The API 36.1 Google APIs x86_64
image with emulator 37.1.11 and SwiftShader crashed in the guest Vulkan
driver during queue submission. The API 35 test covers software Vulkan.
Check frame pacing and memory on a physical device before shipping.

The test boots a headless emulator, checks the packaged font and wgpu
Vulkan adapter in logcat, and checks the background and text pixels.
It injects a tap, drag and two-finger pinch, presses Home and checks a
new presentation on the restored surface. The Java input helper runs only
in the emulator test. The game contains no Java code.
Look in `.scratch/android/` for captures and logs. Set `AMPER_AVD` or
`AMPER_EMULATOR_PORT` to change the AVD or port (default 5584). For a dedicated, already running smoke
AVD, set `AMPER_USE_RUNNING_AVD=1`. The test installs the app and clears
logcat. First boot may take several minutes.

To check split delivery, pass the debug bundle to the same test.

```sh
bash scripts/android-smoke.sh target/android/dev.amper.hello_window-x86_64-debug.aab
```

Use `apksigner verify --print-certs FILE.apk` and `aapt2 dump badging FILE.apk`
from the SDK build-tools directory to inspect the signing certificate and
manifest. For a native crash, inspect `adb logcat -b crash` or the saved
logcat file.

In a game, read `cx.input.gestures()` in `simulate`. Match
`Gesture::Tap`, `Gesture::Drag` and `Gesture::Pinch` from `amper_input`.
Try moving two fingers apart on a phone. The starter logs the gestures
to `adb logcat`. The first finger also drives the mouse unless you call
`set_touch_mouse_emulation(false)`. Use `Game::suspended` to save and
pause network play. The shell pauses its clock and audio, releases the
surface and restores it before `Game::resumed`. The automatic backend
allows Vulkan with a GL fallback. The smoke test requires Vulkan.
