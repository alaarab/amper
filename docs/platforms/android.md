# Android

For APK and AAB export from a game, see the book chapter **Export an Android game**.
The instructions below cover the older standalone starter script.

The Android starter packages the same **Hello, Amper** UI as the desktop
`hello_window` example. The `hello_window_android` Cargo target builds the
shared library for NativeActivity. The package uses no Gradle or Java source.

## Build

Install JDK, Android SDK platform 35 and build-tools 35.0.0, Android NDK
27.2.12479018, cargo-ndk 4.1.2, and `zip`. Add the
`aarch64-linux-android` and `x86_64-linux-android` targets to the repository's
Rust toolchain. With the tools installed under `~/Android`, run:

```sh
export JAVA_HOME="$HOME/Android/jdk"
export ANDROID_HOME="$HOME/Android/Sdk"
export ANDROID_NDK_HOME="$ANDROID_HOME/ndk/27.2.12479018"
scripts/android-apk hello_window --abi arm64-v8a
scripts/android-apk hello_window --abi x86_64
```

Each invocation writes one APK under `target/android/`. The default ABI is
`arm64-v8a`. Pass `--release` for an optimized Rust build of the same
debug-signed app. The script creates and reuses `target/android/debug.keystore`.
Android 8.0 (API 26) is the minimum, matching the AAudio API used by CPAL.
The manifest targets API 34 to keep the platform's default window insets for
this starter.

Use `aapt2 dump badging APK` to inspect the package and ABI,
`aapt2 dump xmltree --file AndroidManifest.xml APK` to inspect the activity's
`android.app.lib_name`, and `unzip -l APK` to list the packaged library.

## Game entry point

Build the game as a `cdylib`. Export
`#[unsafe(no_mangle)] pub fn android_main(activity: amper_client::app::AndroidApp)`
with Rust ABI and call `app::run_android(activity, config, make)` inside it.
Set the manifest's `android.app.lib_name` to the shared library basename
without the `lib` prefix or `.so` suffix. The shell supplies the activity to
winit, reuses its mobile Vulkan selection with a GL fallback, and drops and
recreates the surface across suspend and resume. Audio uses the native Kira
and CPAL path. Settings use the activity's private files directory, which is part
of the player's backup. The pipeline cache goes to `settings::cache_dir()`, the
private `no_backup` directory beside it. Put your own caches there too: when
the files in the backup come to more than 25 MB, Android backs up none of them.

The starter embeds its data with `include_bytes!` and
`DataPath::from_bytes`. APK assets are not mapped into `DataRoot` in this
version. Games can embed startup data the same way or provide their own
ordinary files in a readable directory. Clipboard operations stay within
the app. The proof covers building, packaging and signing for both ABIs.
Rendering, audio and lifecycle behavior on an emulator or device still need
runtime verification.

## Changes of the device

By default Android restarts an activity when a keyboard or controller connects,
dark mode switches on, the window is split or folded, or the text size,
language or wallpaper colors change. A game does not survive that: winit
permits one event loop per process. The exporter and the starter script
therefore name these changes in `android:configChanges`, and the game keeps
running. In a manifest of your own, use the same list on the activity:

```xml
android:configChanges="assetsPaths|colorMode|density|fontScale|fontWeightAdjustment|grammaticalGender|keyboard|keyboardHidden|layoutDirection|locale|mcc|mnc|navigation|orientation|screenLayout|screenSize|smallestScreenSize|touchscreen|uiMode"
```

`assetsPaths` stands for the wallpaper colors and needs SDK platform 36 to build.
Without it the starter script still restarts on that change.

The shell follows a new window size. It does not read the system's
language, text size, bold text or dark mode, so the game keeps its own settings.

Android can still destroy the activity on its own, for example with "Don't keep
activities" in the developer options. The game then stops responding, and
Android ends it or offers to close it. What the game saved in
`Game::suspended` is kept. A process that Android ends in the background is
no problem: the next start is a new one. After the game quits by itself, a
start in the same process, if Android kept it, fails.

## Back

Android's Back button and gesture press and release `Escape` in the action map.
Bind `Escape` to the action that opens and closes the game's menu. Back does
not leave the app by itself, so give the menu a way out. While the on-screen
keyboard is open, Android offers Back to the keyboard first, which closes it.

For an app that targets API 36, Android 16 no longer sends this key unless the
manifest sets `android:enableOnBackInvokedCallback="false"` on the activity.
The exporter and the starter script do. Add it to a manifest of your own.

## Controllers

There is no controller support on Android yet.
