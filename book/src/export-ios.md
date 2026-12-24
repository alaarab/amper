# Export an iOS app (experimental)

You can prepare the project on Linux. **Still to verify on a Mac** are Xcode
generation and linking, simulator boot, install and launch, device signing and launch,
version and orientation settings, archive creation and validation, and the
runtime checks below. The export creates an XcodeGen spec for iPhone and
iPad. It needs the Rust sources at build time.

## Prepare the game

1. Run the game from a normal Rust `fn main()` with
   `amper_client::app::run`. Use the main thread. If your package has
   several binaries, set `default-run` in its `[package]` table.
2. From the engine root, check the platform and export the starter.

   ```sh
   rustup target add aarch64-apple-ios
   cargo check -p amper_platform -p amper_client --lib --target aarch64-apple-ios
   cargo run -p amper_tools --bin amper -- export ios
   ```

   This selects `hello_window`. For your own game, run the built `amper`
   binary from the directory containing the game's Cargo.toml.

   ```sh
   amper export ios --release --out build/ios
   ```

3. Keep the output directory intact, including its hidden `.amper-ios` marker.
   XcodeGen reads `project.yml`. The build phase reads `game.txt` and runs `build.sh`.
   The defaults are `build/ios` and Debug. `--release` selects Release for
   Run. Archive always uses Release. Re-exporting replaces the spec,
   build script and game path. It preserves `Game.xcconfig`. Set
   `AMPER_DISPLAY_NAME` there. Use `AMPER_DEVICE_FAMILY = 1` for iPhone,
   `2` for iPad or `1,2` for both.
   Set `MARKETING_VERSION` and `CURRENT_PROJECT_VERSION` in the same file.
   For portrait only, set `INFOPLIST_KEY_UISupportedInterfaceOrientations = UIInterfaceOrientationPortrait`.
   These target settings override project defaults. Run XcodeGen again after export.
   Copy the checkout and output to the Mac with the same relative paths.
   Include local dependencies. No signing keys go in the export.
4. Embed startup files with `include_bytes!` or put resources under
   `assets/` in the package. The build copies that directory into the app.
   Relative `assets` and `data` roots in `AppConfig` are taken from the bundle.
   Resolve other files relative to `std::env::current_exe()?.parent().unwrap()`.
   Save progress under `amper_client::settings::config_dir()`, outside the
   read-only bundle.

## Build on a Mac

1. Install full Xcode, its iOS SDK and an iOS simulator runtime. Open
   Xcode once to finish setup. Install Rust with rustup and install
   XcodeGen with Homebrew. From the checkout run the following commands.

   ```sh
   sudo xcode-select --switch /Applications/Xcode.app/Contents/Developer
   xcrun --sdk iphoneos --show-sdk-path
   brew install xcodegen
   rustup target add aarch64-apple-ios aarch64-apple-ios-sim
   cd build/ios
   xcodegen generate
   open Amper.xcodeproj
   ```

   On an Intel Mac substitute `x86_64-apple-ios` for `aarch64-apple-ios-sim`.
   In shared CI use a Mac build runner for compilation and reserve a
   simulator runner for launch.
2. Select the **Amper** scheme and one iPhone simulator running iOS 15 or
   later. Choose **Product → Run** to boot and install. The build phase
   runs Cargo for the selected architecture. The starter should show
   “Hello, Amper” on a blue background.

   To repeat this in CI, list the installed simulators and set `UDID` to
   one available iPhone identifier. Run the build in the Mac build job
   and pass the resulting app to the simulator job.

   ```sh
   xcrun simctl list devices available
   xcodebuild -project Amper.xcodeproj -scheme Amper -configuration Debug \
     -destination "platform=iOS Simulator,id=$UDID" -derivedDataPath DerivedData build
   APP=DerivedData/Build/Products/Debug-iphonesimulator/Amper.app
   xcrun simctl bootstatus "$UDID" -b
   xcrun simctl install "$UDID" "$APP"
   xcrun simctl launch "$UDID" org.example.amper
   ```
3. For a device, sign into Xcode under **Settings → Accounts**. Select
   the Amper target and open **Signing & Capabilities**. Enable automatic
   signing, choose your team and replace `org.example.amper` with your
   unique bundle identifier. Connect and trust the phone, enable Developer
   Mode and choose it as the destination. Run again. To keep the settings
   across exports, set `DEVELOPMENT_TEAM` and `AMPER_BUNDLE_ID` in
   `Game.xcconfig`. Use that identifier in the simulator launch command too.
4. For distribution, add your app icons and required privacy declarations,
   set the version and build number, select a device destination and use
   **Product → Archive**. Validate the archive in Organizer before upload.

## Check a game on the phone

1. Confirm the first Metal frame fills the screen. Rotate both ways.
   Check that the HUD stays clear of the cutout and home indicator.
   `Ui::safe_area()` returns logical insets.
2. Hold two fingers down and lift one. Check `touches()` for separate IDs
   and `touches_ended()` for the released finger. The first finger also
   emulates a mouse unless you call `set_touch_mouse_emulation(false)`.
3. Background the game during a drag. Check your `suspended` save hook,
   paused audio and stopped rendering. Return to the game. Check that the
   surface returns, audio resumes and no finger stays down. The starter
   has no interactive controls or audio, so use your game for these checks.

## Launch background

The generated project includes a universal sRGB color asset named
`LaunchBackground`. The `UILaunchScreen` dictionary selects it with
`UIColorName`. The example bundler compiles the same catalog with `actool`.
Keep the catalog in the application target when customizing the project.
The default is coal (`#120f0e`), even with the intro disabled. Set a custom
sRGB color with `amper export ios --launch-background '#203040'`.
Only the [optional publisher intro](startup-intro.md) sets the runtime UIKit
window, view and layer backgrounds to coal. Check cold launch on a device
in both appearance modes after changing the catalog.
