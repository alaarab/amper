# Client platform

Call `amper_platform::default_platform(steam_app_id)` before creating the window
or graphics device. Pass the game's assigned ID as `Some(id)` to enable Steam in
a native build with the `steam` feature. The SDK requests a relaunch through
Steam when required. Exit when `default_platform` returns `None`. A missing ID
or a failed Steam initialization selects `Desktop`.

Call `platform.poll(&mut events)` every frame. Steam emits
`PlatformEvent::Overlay` from the overlay callback and updates
`overlay_active()`. Keep presenting while the overlay is open. Suspend
gameplay input and release cursor confinement. On the web, `Web` emits
`PlatformEvent::Visibility` from the browser's visibility changes. Keep the
network session alive and have it recover with a keyframe on visibility.

Use `unlock`, `clear_achievement`, and `set_stat` to update Steam's local
values. Steam batches changed values through `poll` and attempts an automatic
store at most once a second. Call `store_stats` at match end to flush pending
changes immediately. `achievement` and `stat` read back current values.
`set_presence` uses an empty value to clear a key. `user` returns the current
Steam ID and persona name.

## Steam packaging

| Target | Redistributable from the Steamworks SDK | Destination |
| --- | --- | --- |
| Windows x64 | `redistributable_bin/win64/steam_api64.dll` | Beside the game executable |
| Linux x64 | `redistributable_bin/linux64/libsteam_api.so` | Beside the game executable |

Use the SDK selected by `STEAM_SDK_LOCATION` or the bundled SDK under
`steamworks-sys-0.13.0/lib/steam` in the Cargo registry. For Linux, configure
the launcher to include the executable directory in `LD_LIBRARY_PATH` or link
with a runpath of `$ORIGIN`. The Steam-enabled executable needs the
redistributable even when the Steam client is stopped. Include `data/` and
`assets/*.zpak` in the game package. Include a file named `steam_appid.txt`
containing `480` in development packages that explicitly pass `Some(480)` and
launch from that directory.

## Manual check on a Steam host

1. In `crates/amper_client/src/app.rs`, replace the `Box::new(Desktop)` platform
   initializer with `crate::platform::default_platform(Some(480))` and exit if
   it requests a relaunch. Remove the unused
   `Desktop` import. Run platform polling before input sampling and wire
   `self.input.set_gameplay_suspended(self.platform.overlay_active());` there.
   Start Steam, sign in, enable the overlay, and connect a controller.
2. Build with `cargo build --offline -p amper_client --example practice --features steam,net`.
   Stage the example executable, the matching redistributable, and
   `steam_appid.txt` containing `480` in one directory. From that directory run
   `LD_LIBRARY_PATH="$PWD${LD_LIBRARY_PATH:+:$LD_LIBRARY_PATH}" ./practice`
   on Linux or `.\practice.exe` in PowerShell on Windows.
3. From the practice game's `InitCx`, print `cx.platform.kind()` and
   `cx.platform.user()`. Expect `Steam` and the signed-in Steam ID and
   persona. In the practice game's `UiCx`, invoke
   `cx.platform.open_overlay(OverlayPage::Achievements)` once, a few seconds
   after startup. Observe the overlay and then dismiss it with Shift+Tab.
   Print `cx.platform.overlay_active()` when it changes and expect `true`
   followed by `false`. Confirm presentation continues and the cursor is
   visible while the overlay is open.
4. After the overlay closes, call `unlock("ACH_WIN_ONE_GAME")` and `store_stats()`
   through `UiCx::platform`. Wait for the log `Steam stats stored: Ok(())` and
   check `achievement("ACH_WIN_ONE_GAME") == Some(true)`. Repeat with
   `clear_achievement` and expect `Some(false)`. If the test account started
   with the achievement unlocked, restore it at the end. Enable an info-level
   log sink to see the callback. Repeat with `set_stat("NumGames", value)` and
   `stat("NumGames")`, restoring the original count after the check.
5. Set `set_presence("status", "Amper Steam smoke test")` and verify from a
   second Steam friend account with app 480 running, then clear the key with
   an empty value. The test app has limited presence display. Verify custom
   `steam_display` tokens against the assigned app and its localization file.
6. Move both sticks, press and release the triggers, unplug the pad while
   a control is held, and reconnect. Expect the stick actions to move and
   aim, the right trigger to cast, and unplugging to release held input.
   Quit Steam and relaunch the same package. Expect `Desktop`, no user,
   and normal practice input.
