# iOS

The `hello_window` example builds as a native Rust executable for an arm64
iOS simulator or device. Its font and UI are embedded in the executable.

## Build

Use the repository's Rust toolchain. Install the targets with
`rustup target add aarch64-apple-ios-sim aarch64-apple-ios`. The packaging
job needs a Mac with Xcode selected and the corresponding iOS SDK installed.
Run these commands through Gitboy CI on the Mac with the `xcode-build` resource:

```sh
scripts/ios-app hello_window
scripts/ios-app touch_controls
scripts/ios-app hello_window --device --release
```

The script generates Info.plist and writes the bundle under
`target/ios/<sdk>/<profile>/hello_window.app`. It honors `CARGO_TARGET_DIR`
and defaults to a minimum iOS version of 14.0. The simulator bundle is
ad-hoc signed. The device build requires development signing and a matching
provisioning profile before installation.

In a Gitboy `sim-ui` job with a booted arm64 simulator, install and launch with:

```sh
xcrun simctl install booted target/ios/iphonesimulator/debug/hello_window.app
xcrun simctl launch booted dev.amper.hello-window
```

## Type-checking on Linux

With the Rust targets installed, check the library with
`cargo check -p amper_client --lib --target aarch64-apple-ios`. Repeat with
`aarch64-apple-ios-sim` for the simulator. Add `--features net` for networking,
or replace `--lib` with `--example hello_window` for the starter. This workspace
also enables networking through a dev-dependency when checking examples.

The native TLS dependency, `ring`, compiles C and assembly during these
checks. On the GPU test host the cross-check used the NDK's Clang and llvm-ar as the
target-specific `CC` and `AR`, and a temporary `SDKROOT` whose `usr/include`
pointed to Zig's `lib/libc/include/any-darwin-any`. Set
`IPHONEOS_DEPLOYMENT_TARGET=14.0` for this check. Linking the app requires
the Apple SDK on a Mac.

## Game entry point

Call `amper_client::app::run(config, make)` from Rust's `fn main()` on the
main thread, as in `crates/amper_client/examples/hello_window.rs`. Winit
enters UIApplicationMain and creates the window when UIKit activates the
app. The shell selects Metal, releases the surface and pauses audio on
suspend, then recreates the surface and resumes the game on activation.
Use the game's suspend hook to save progress.

The clipboard stays in the app. Settings and the pipeline cache resolve
their root through `dirs` to the app container's `Library/Application Support`.
Use `DataPath::from_bytes` for embedded startup assets as in the starter.

Linking, bundle installation, first-frame rendering, touch, audio, storage
and suspend/resume still need verification on the Mac simulator or a device.
Device signing and provisioning also need verification.
