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
scripts/ios-app sign_in
scripts/ios-app hello_window --device --release
```

The script generates Info.plist and writes the bundle under
`target/ios/<sdk>/<profile>/hello_window.app`. It honors `CARGO_TARGET_DIR`
and defaults to a minimum iOS version of 14.0. The bundle identifier is
`dev.amper.` followed by the example name with `-` for `_`. The simulator bundle is
ad-hoc signed. The device build requires development signing and a matching
provisioning profile before installation.

In a Gitboy `sim-ui` job with a booted arm64 simulator, install and launch with:

```sh
xcrun simctl install booted target/ios/iphonesimulator/debug/hello_window.app
xcrun simctl launch booted dev.amper.hello-window
```

To run the samples on a fresh simulator, start the `ios` lane by hand:
`gitboy ci run OWNER/amper --lane ios --ref BRANCH`. The `ios-sim` job
(`ci/ios-sim.sh`) builds `hello_window`, `touch_controls` and `sign_in`,
launches each one, backgrounds and resumes it, and keeps screenshots and logs
as the `ios-sim` artifact. It also closes `touch_controls` in the background and
checks that what it saved in its suspend hook is there on the next start. A host with a
shared simulator queue sets `AMPER_SIM_WRAPPER` to its command prefix.

In the intro pass the simulator opens Settings as soon as the first frame
appears. The app reports when it actually suspends. The check fails separately
if the 2.6 second window closes first. After resume the original process must
finish the same intro and show one Metal layer before the screenshot.

The same script runs each sample a second time in landscape. It sets
`AMPER_IOS_ORIENTATION=landscape`, which asks the scene to turn once the
window shows (iOS 16 or later), and `AMPER_IOS_GEOMETRY=1`, which prints the
window, view, safe-area and Metal layer geometry to stderr on every resize and
resume. After a resume the view should hold one Metal layer, as large as the
view.

## Background and resume

While the app is inactive or in the background the client stops drawing but
keeps its surface and Metal layer. On every resize and resume it keeps exactly
one Metal layer under the view, sized to the view's bounds, so a rotation or a
trip to the app switcher cannot leave an old frame around the game.

iOS does not let an app exit. After an error the client cannot recover from,
such as a lost graphics device, it calls `Game::shell_failed` once, stops
drawing and sound, and shows an alert that asks the player to close the app and
open it again.

## Touch

`touch_controls` places a virtual stick and a button with
`amper_input::TouchControls` and re-places them when the window turns. A
finger a control captures drives its action like a gamepad stick or key.
Fingers no control captures arrive as `touches()` and `gestures()`: taps,
long presses, drags and pinches. A pinch starts at scale 1 whenever
either finger is replaced, even between frames.

## Still menus

With the automatic frame cap on, a phone or tablet draws a menu in which nothing
moves at 30 frames per second. This saves battery and heat, on Android and in
mobile browsers too. It starts after two still seconds and ends with the first
touch, key or change on the screen: that frame is drawn at once.

The game has to say when a match runs. Call `cx.input.set_in_match(false)` in
menus and `set_in_match(true)` in a match; the engine assumes a match until told
otherwise and then keeps the full rate. A frame that draws a scene, a render
target or an effect is never still, and neither is one with a running UI
animation, an edited text field or a controller in use. The scene keeps its static world between
frames, so call `cx.scene.clear_world()` when a menu no longer shows it. Return
false from `Game::slow_still_menus` to keep the full rate everywhere.

## On-screen keyboard

A text field that takes focus raises the keyboard. While it is up,
`amper_platform::ios::safe_area` adds the part of the window the keyboard covers
to the bottom inset, so a screen laid out in the safe rectangle moves its fields
above the keys. When the keyboard goes, the inset returns to the home
indicator's. A screen whose content is taller than what is left above the
keyboard keeps its focused field visible only if the field sits in that space,
so keep sign-in and chat forms short.

The keyboard stays only while a game field is being edited. When the field's
screen goes, or iOS gives the keyboard back after a system sheet or a pause,
the client closes it on the next frame, and tries again if iOS refuses.

## Paste and password AutoFill

While a game field is edited, a UIKit text field with clear text and caret
sits over it and holds the keyboard. The player gets what a native field
offers: Paste from the edit menu on a long press, the QuickType bar,
dictation, autocorrection for ordinary text, and password AutoFill from
iCloud Keychain and installed password managers. The client mirrors text and
selection both ways each frame, so typing, a paste or an AutoFill lands in the
game's field and its bound slot, and a field the game clears empties the
native one. The client imports edits before it handles a tap or submission
in the same frame. Return taps Enter into the action map, as Accept.

Each native field's content type comes from the game field's `autofill`
property (`username`, `password`, `new_password`), and a masked field uses
secure entry. When the edited field has a partner on the same screen (the
password beside a username, or the username beside a password), a second
native field sits over the partner without taking touches, so an AutoFill
that fills both reaches both game fields. Both lie beside the game's view in its
window: inside a view that takes typed text itself, as the game's does, iOS fills
only the edited field. Name the fields this way on any
sign-in or create-account screen; the account and online screens do.

A native field keeps its role. Moving between a form's two fields moves only
the keyboard, and each new form gets new native fields. A password manager's
sheet may take the keyboard away: editing goes on when it comes back, and a
login that arrives late goes to the username and password fields it was meant
for, whichever one is edited. `ci/ios-autofill.sh` checks this on a simulator
with a stand-in password manager.

For the app's own site's logins to be suggested first, give the app the
Associated Domains entitlement `webcredentials:` plus the site's domain, and
serve the matching `apple-app-site-association` file. Without it the
QuickType bar still offers the key button that opens the saved passwords and
password managers. The `sign_in` sample focuses a password field at launch.

The general pasteboard backs the text-entry clipboard. Reading it from code
may make iOS ask the player to allow the paste; the edit menu's Paste does not.

## Audio session

Before it opens audio output the client sets the Ambient audio session
category, on the thread that opens the device, because the system can take
seconds for both. If the game has chosen a session by then, that one stays.
A game that chooses one from its init hook still waits for the system there.
With Ambient the game mixes with music from other apps and goes quiet with the
silent switch. A game whose sound carries the play calls
`amper_platform::ios::set_audio_session(AudioSession::Playback)` from its
init hook. An interruption such as a phone call stops the output stream. The
stream starts again when iOS reports the end of the interruption and says that
the app should resume. If iOS reports no end, or says not to resume, the stream
waits until the player returns to the app and starts then. While something else
still holds the session, the game stays silent. After activation the client
checks that the mixer gets fresh output callbacks. If the stream stalls it
retries up to three times, at least half a second apart. Returning to the
foreground allows another set of retries.

## Networking

Name servers by hostname where you can. The native transport resolves a
hostname through the system resolver, which on an IPv6-only network returns
NAT64 addresses for an IPv4-only server, and binds its socket to the family of
the address it dials. When a name has several addresses, the next one is dialled
beside the last after a quarter of a second without an answer, or sooner when
there are many, on both transports, with IPv6 and IPv4 addresses in turn, so an IPv6 address that leads nowhere does not hide an IPv4 one.

Match connections and `amper_net` downloads also reach a server given as an
IPv4 literal there, such as the second address of `set_fallback_host`. Without
an IPv4 route they look up the network's NAT64 prefix (RFC 7050) and dial the
literal behind it. The certificate is still checked against the literal. The
HTTP clients of `amper_accounts`, `amper_lobby`, `amper_update` and
`amper_crash` do not do this, so give those a hostname.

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
app. On suspend the shell stops drawing and pauses audio. It keeps the
Metal surface for activation. Once game initialization succeeds, the game
can still save on suspend if renderer setup fails before the first frame.
Use the game's suspend hook to save progress. `cx.shell.save_settings = true` saves the
settings before the hook's caller returns to iOS, which may end a suspended app without
another event.

## Files

`settings::config_dir()` and `settings::data_local_dir()` are both the app
container's `Library/Application Support`, which iOS backs up. Settings go there.
Files you can make again belong in `settings::cache_dir()`, the container's
`Library/Caches`: iOS does not back it up and may empty it. None of the folders
need exist on a first start, so create them before you write.
Put saves there too: give `amper_save::Slots::open` a folder under `config_dir()`,
since it writes wherever it is told. The engine writes no pipeline cache on iOS,
because Metal keeps its own.

`amper export ios` copies the package's `assets/` folder into the app bundle.
Relative `assets` and `data` roots in `AppConfig` are taken from the bundle, so
the default finds that folder. The bundle is read-only, and an app's working
directory is not the bundle. For a file you open yourself, start from
`std::env::current_exe()`. `scripts/ios-app` packs no assets. Its samples use
`DataPath::from_bytes` for embedded startup assets.

The `ios` CI lane links the samples with the iOS 27 SDK, installs them on an
iPhone simulator, checks the first Metal frame and the safe-area insets, and
sends each one to the background and back. Device signing, provisioning,
rotation and audio output still need a check on a phone.

## Scene life cycle

UIKit refuses to launch an app built with a current SDK unless it adopts the
UIScene life cycle. The Info.plist declares one window scene whose delegate
class is `AmperSceneDelegate`. `scripts/ios-app` and `amper export ios` both
write it. The client registers that class before UIKit starts and puts each
window into the scene once both exist. Keep the declaration in a game's own
Info.plist.

## Controllers

There is no controller support on iOS yet.
