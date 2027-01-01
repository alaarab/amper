# Video options

Use the stock Video modal to edit the player's display settings.

Call `amper_client::settings::reduced_motion()` before creating settings to read
the system's `MotionPreference`. With `Reduce`, `accessibility.reduce_motion`
starts on and screen shake starts Off. With `NoPreference` or `Unknown`
(the query failed or is unavailable), reduced motion starts off and shake
starts Full. A saved value overrides its own default.

**Screen shake** cycles through Off, Low and Full. It takes effect and saves
immediately, without a countdown. Low halves the movement.
Even at Full, camera shake moves at most
0.0036 view units and UI elements move at most two pixels. Neither rotates.
A burst fades within 150 ms, even with repeated hits.

With [menu-first startup](the-frame.md#show-a-menu-while-desktop-shaders-compile),
you can edit the draft while shaders compile. Apply, Keep and Revert unlock
after the first scene presents. No trial or rollback runs during startup.
The same deadline covers stage A through that first scene.

The game sees one pending value in `cx.settings.display`. Edits change
it immediately. Window and presentation requests update it as each callback
returns. Game Keep remembers the current value. Game Revert restores the
last kept value, initially the startup display. Neither starts a timer.
For example, after keeping Borderless, the game can switch back to Windowed
and keep that instead. Only Windowed survives.

The first scene uses the startup profile. After it presents, the shell
applies the final change once, without replaying intermediate edits.
A kept value is confirmed. An unkept change starts the usual game trial.
The normal rules for unavailable monitors and rejected quality changes apply.

`Settings::save` writes the supplied settings immediately, including the
display in a saved clone, and returns errors directly. The shell's
`save_settings` request uses the last kept display. On close, the game
receives `CloseRequested` before `allow_close`. A veto leaves saves in
that order. Closing before the first scene leaves direct saves on disk.
A veto before the renderer is live keeps the window open, but the game
cannot draw a confirmation until the renderer is ready.

1. Load a font in your startup function. Use the desktop UI's default
   `UiScale::Reference` policy. Load the page once and store it on your game.

   ```rust,ignore
   use amper_client::video::{Video, THEME};

   let video = Video::load(cx, THEME)?;
   ```

2. Give your game a `video_open: bool` field. Set it to true when the player
   chooses Video. Call `show` before dispatching other menus in `Game::ui`.
   Keep calling it every frame during confirmation so the player can see
   the countdown and choose Keep or Revert. Back returns false.

   ```rust,ignore
   if self.video_open {
       self.video_open = self.video.show(cx);
       return;
   }
   ```

3. Bind the menu directions, `ui_accept` and `ui_back` to keys and pad buttons
   as described in [UI](ui.md). Bind Tab to `ui_tab_next` and Shift+Tab to
   `ui_tab_prev`. Move to a value and select it to cycle. The custom cap
   buttons adjust the limit by one frame per second, from 1 to 1,000 FPS.
   From uncapped, minus selects 59 FPS and plus selects 61 FPS.

4. On desktop, pick Exclusive fullscreen to choose a listed refresh rate.
   Borderless uses the desktop mode. Windowed offers sizes that fit the
   desktop when the platform lists modes. On Wayland there are no listed
   window sizes to choose from. A windowed game reopens with the size, position and
   maximized state the player left, on a connected output, unless the settings have since
   chosen another size or output. The engine keeps this in `window.json` next to the
   settings, so `resolution` still holds what the player chose, not what they dragged to.
   If a start has to use another monitor, a smaller window or borderless instead of exclusive,
   the page and `settings.display` show what is in use, and the file keeps the player's choice.
   The shell remembers the choice even if you replace `cx.settings` with a new value
   containing the same display. A direct save from a callback using the same key
   updates the choice for each window setting you change. A fresh `Settings::load`
   reads the saved choice. Monitors with the same name use the saved index as a
   tie-breaker and keep the name for later starts.
   To keep a fallback, cycle the control back to Auto or Borderless and select Apply.
   Reset also selects the defaults for these controls where the page lets you edit them.
   When a larger window fits again it opens at the chosen size, unless you dragged it
   to another size in the meantime.
   A maximized window follows the new monitor's scale without requesting its old pixel size.
   Only a new window mode, resolution or monitor moves or resizes a window. Every other
   change leaves it as it is.
   A game does not have to save dragged sizes itself. On Wayland the window system controls placement and
   may restrict fullscreen modes. On Steam Deck, the page checks the compositor's output and mode
   list. Native phones and tablets omit the window, monitor and resolution
   rows. Browsers also omit VSync, frame latency and the unfocused cap.
   After Escape leaves browser fullscreen, changing graphics settings leaves the page windowed.
   Both still offer frame caps and graphics options.
   With VSync on, Vulkan on Windows always queues two frames, whatever
   the frame latency setting says: with one, some drivers stop presenting
   after the first frame.

5. Select Apply to try changes. Keep becomes available after the new frame
   presents and any window resize settles. Revert or Back cancels a trial
   started on this page. During a game trial, Keep and Revert are disabled.
   Back closes the page without changing the game trial.
   The 15-second countdown starts after the renderer rebuild and display
   change finish.
   The first settled frame can restart a running countdown.
   If no frame appears or the window keeps resizing, the original deadline
   still applies. A late frame cannot restart an expired countdown.
   Reset stages the platform defaults while preserving the startup backend,
   game-managed particle budget and system-managed window choices. Apply to preview the reset.
   On a software renderer, Reset does not bring back the Low preset that a first launch
   picks there; choose Low yourself.
   If the latest output list lacks the trial monitor for a full second,
   the shell cancels the trial. A list containing it resets the timer.
   Moving the window updates Auto's output without cancelling the trial.
   The shell does not poll for monitors. If a disconnect produces no event,
   the countdown still reverts an unkept trial.
   If restoring the window fails, the shell tries a default window on the
   primary display. This can also fail. Select Retry restore or Reset to
   try again. If the previous monitor is gone and the fallback succeeds,
   use that window to start another trial.
   If the renderer fails to rebuild, the previous renderer
   keeps drawing. Select Retry restore or Reset to try restoring both again.
   Neither failure replaces your confirmed settings. If your game requests
   a display change during recovery, the shell tries to finish restoring
   first. If that fails, the preview stays private and the game request is
   rejected. The game can submit it again after recovery.
   If a save fails, check storage and select Retry save.

6. To restyle the page, copy `crates/amper_client/src/video-theme.json`.
   Pass the contents of your copy as the second argument to `Video::load`.
   Keep the style names. The page loads these styles separately from other menus.

## Mixing Video with game controls

Use the page for its built-in confirmation countdown. Only its Keep button
accepts a Video trial. Loading the page alone changes no display behaviour.

You can keep your own controls for any of the same fields. Edit the live
`cx.settings.display` and use `cx.shell.confirm_display` for your own changes.
A game edit first asks the shell to restore any active Video trial.
After restoration the shell fits the game's request to the available outputs.
A game confirmation alone cannot
accept a Video preview or its fallback window.

During a game trial, your menu reads its pending display in `cx.settings.display`.
Calling `Settings::save()` writes that pending display too. Revert and expiry
restore the live settings but usually leave the file alone. Use the shell's
save request to save other preferences with the confirmed display.

A new preset, shadow size or filter, MSAA, HDR, bloom, ambient occlusion or SSGI needs a new
renderer, and building it stops the picture for a moment. The shell waits until these
values have not changed for a quarter of a second, so a slider that writes every frame
causes one rebuild. All other fields of the same edit wait with them, including render scale.
If you change the preset again during the wait, the shell uses the latest selection.
The countdown in `confirm_remaining` starts once a picture was drawn with the new quality.
You can confirm earlier, in the frame of the edit or during the wait. The edit is then saved
after that picture. A quality that the device cannot draw therefore never reaches
the settings file. Another edit during the wait needs its own confirmation.
Lights, scale or VSync can change before that picture without losing the confirmation, but need
one of their own. A confirmed quality that has not been drawn within 15 seconds is taken back.
That time stands still while the window is minimized or hidden. The point
light budget needs no new renderer and changes with the next frame.
For a slider, send `confirm_display` when the player releases it, not for each step:
each confirmation can write the settings file.

Game requests can retain the confirmed manual scale and range while changing
other fields. Only Video can submit a new scale or range above 100%.
Calling `set_preset` in game controls replaces a Video manual scale with Auto
and the preset's range. Confirm to save the preset. Revert or let the trial
expire to restore the previous manual scale and exact custom quality.
Even when a custom profile matches another preset, rollback preserves
its values and original preset name. This also applies to game menus
that never load Video.
If the system refuses a game rollback, the countdown ends and your menu
sees the display still in use. You can make another request immediately.
Changing presets on the Video page preserves manual scale.

During initialization the renderer adopts the game's preset and quality.
Calling `set_preset` here also returns a saved Video manual scale to Auto.
Window and presentation changes still go through the normal game trial.

## After a start without a picture

If a quality takes the graphics device down, every start would end the same way. The shell
therefore marks each start before it builds the device, and takes the mark away once the GPU
has finished the first picture of the scene. A mark that is left over tells the next start that
the one before crashed, was killed in the foreground or lost its device.

That next start uses, in this order, the first quality that is not known to fail:

1. The stored one, if it drew a picture on this computer before. It gets one more try, because
   a single crash says little about it.
2. The last qualities that drew a picture on this computer, newest first.
3. The Low preset, or Mobile on a phone or tablet. This is what a computer uses on which no
   quality ever drew a picture.

If all of these failed too, the quality is not the reason, and the start uses the stored one.

Only `preset`, `quality` and `render_scale` fall back. The game sees the quality in use in
`cx.settings.display` from the startup function on. `cx.display.error` says why it is another
one, as it does for a rejected change, and the Video page shows it. The settings file keeps the
player's quality until the other one has drawn a picture. Then the shell writes the new quality
to the file, and nothing else. If the player or another running copy saved another quality since
the start read the file, that one stays.

A game that loads its settings again in its startup function still gets the fallback. If it
sets a quality of its own there, that one is used.

These ends are not failures: closing the window, quitting, `SIGTERM`, `SIGINT` or `SIGHUP`,
`std::process::exit` on Linux and macOS, the end of a Windows session, closing a browser tab,
and errors that have nothing to do with the device, such as missing data. An app in the
background, a hidden browser tab, and a desktop window that is minimized or that the system
reports as covered can be killed without one. On Windows, end the game with
`cx.shell.quit` while it loads; `std::process::exit` there looks like a crash. A window that does not
answer because the program or the driver is busy, and is then killed, also counts as a crash. So
can a power cut or a hard reboot before the first picture: a driver that stops the whole computer
ends the same way.

Each running copy has its own mark. A start waits up to a quarter of a second to be sure that
the mark of another copy, which is loading at that moment, is not a dead one. The marks and the
qualities that worked are in the folder `start` of the game's local data, so a settings file from
another computer does not bring them along.
A browser keeps them in local storage and needs Web Locks for them, which only pages with a
secure origin have. On other pages no start is marked. A folder that cannot be written
costs the mark, never the start.

## Saved settings

On native platforms a damaged `settings.json` can be recovered from `settings.json.bak`.
This includes invalid UTF-8 inside a string. Before replacing the file the shell
checks that it still contains the same damaged bytes and keeps them in `settings.json.bad`.
If storage is temporarily unwritable, the next save can still use the recovered
Video profile, including a manual scale above 100%.

If a save names a `display.preset` and omits `display.quality`, both
`Settings::load` and direct Serde deserialization use that preset's options.
For a partial block, `Settings::load` fills gaps from the preset, while
direct deserialization fills them from `Quality::default()`.

During a Video trial or recovery, `cx.settings.display` in both `Game::ui`
and `Game::shell_event` holds the last confirmed preferences. The preview
and any fallback window stay private to the shell. Read `cx.display.applied`
for the fitted monitor, mode and framebuffer. The monitor is the output
chosen by the fitter. The window system may place the window elsewhere.
You can save audio or input changes with `cx.settings.save(key)` during a trial.
A smaller monitor in a preview leaves the saved resolution alone, even on timeout.
After Keep, the next callback sees the new confirmed preferences.
Save the live settings your callback receives. Saving a copy kept from an earlier frame overwrites newer
choices, including a display the player has since kept.

Only keeping a change made on this page creates `"video": 1` inside `display`.
An ordinary `Settings::save()` preserves an existing marker.
Opening the page, cancelling a trial or saving unrelated settings does not
opt a game in. Files without this marker keep the 0.3.1 preset rules.
They ignore saved AO and SSGI overrides and scale values above 100%.
Marked files can restore those overrides and the extended scale range.

## Graphics

The preset reads Custom when the quality details differ from the preset.
The comparison ignores manual scale, the entire scale range and
game-managed particles.
Select the preset to restore its quality details.
A game without a scene renderer gets disabled graphics rows. Bloom needs
a scene bloom pass. HDR means internal scene rendering with 4x MSAA on
a supported adapter. It does not switch the monitor to HDR.
Editing scale overrides the preset limits used in 0.3.1. Manual scale runs
from 50% to 200%. Supersampling stops at the device texture limit or
16.4 million pixels. GL stops at 100%. Auto follows the preset.

A game can add detail of its own where the player left the scale on Auto or at 100%:

```rust
// In present: supersample while frames have time to spare.
cx.render.set_supersampling(if spare { 1.5 } else { 1.0 });
```

`RenderStatus::set_supersampling` takes 1 to 1.5 and counts only on High at full size, within the
same limits. At 1.5 the scene has 2.25 times the pixels, so measure the frame time first. A smaller
scale, or a scale the player kept on this page above the preset's limits, wins.

`RenderSetup::mobile_msaa` gives the Mobile preset four samples per pixel where the device can
resolve them. WebGL2 keeps one. It is set in `Game::init`, is off by default, and leaves the other
presets alone. A
custom pass that draws into the scene must build its pipeline with `SceneGpu::samples`, not with
`Preset::samples`. With four samples, `DisplaySettings::render_scale` counts up to 1 on Mobile
instead of up to 0.7. The size stays at 0.7 until the game or the player sets it. A phone that
cannot hold its frame rate with a larger scene goes back to 0.7 after about four seconds and stays
there until the app ends. Time spent loading does not count. Only if that is not enough does it
drop to 30 frames per second. A scale
the player kept on this page above the preset's limits is left alone.

The default particle row reads Game managed. To enable it, call
`.with_particle_budget()` on the loaded page. The normal desktop status line
then says the particle budget is editable. Trials, errors and platform
limitations can replace that message. Use
`cx.settings.display.quality.particles` as the budget in your emitter logic.
