# Controllers and remapping

## Bind a key

In a client game, load an action map once in the constructor. Use physical
key names such as `ArrowLeft`, `KeyR` and `Space`. Keep the returned
`amper_client::input::ActionId` on your game.

```rust,ignore
use amper_client::DataPath;
const ACTIONS: &[u8] = br#"{"contexts":{"play":{"actions":{
    "jump":{"kind":"button","bindings":[{"device":"keyboard_mouse","control":"Space"}]}
}}}}"#;
cx.input.load_actions(&DataPath::from_bytes("actions.json", ACTIONS, 0))?;
let jump = cx.input.action("jump");
```

The client samples input before `Game::simulate`. For one update per frame,
`cx.input.state().get(self.jump).edges.pressed` counts presses and
`cx.input.state().held(self.jump)` reports the current hold. For a fixed
tick, [consume the latch](the-frame.md#read-input-on-a-local-tick) instead.
See [Play four local games](local-games.md) for a complete action map and tests.

## Sticks, drag pads and ties

An on-screen stick measures displacement from its centre. A drag pad starts
at zero wherever the finger lands and measures travel from that point.

When several shortcuts match a press, the chord with the most modifiers wins.
Ties go to the first action in file order, then the first matching binding
in that action. The same rule applies when a context takes over a held key.

## Give each player a pad

1. Create an `amper_input::Input` for each player. Load the same actions into each one.
2. On native platforms create `amper_input::controllers::NativePads::new()?`. It reads the same devices as single-player input and needs no feature. For gyro and trigger motors use SDL instead: enable the `sdl2` feature on `amper_input`, install CMake and a C compiler, and create `controllers::Controllers::new()?` on the main thread. It owns the SDL event pump.
3. Call `let frames = driver.poll();` once per frame. Each key is a connected `PadId`. On the web use `BrowserPads::new()` and `driver.frames()` after a user gesture. The browser supplies standard mappings.
4. Keep a `Seats::default()`. When a player joins, call `seats.assign(0, Some(id))` for the first player. A pad can control one seat. On native platforms call `driver.route(&mut seats, &mut players)` after polling. This delivers short presses between frames. Read `driver.transitions()` before routing for brief join and capture presses. New seats start from the current snapshot. On the web call `seats.route(&mut players, &frames)`. Call `set_external_gamepads(true)` on the client’s global input before joining. This suppresses both automatic hardware polling and platform actions. Seats enable this mode on routed players. Switching sources clears button interceptions from the previous source. Call `set_external_gamepads(false)` when returning to single player. Route empty frames too. Unplugging a pad releases its actions and frees the seat.
5. Call `input.controller_family()` for single player or `driver.family(id)` and fall back to `Family::Generic`. Draw `family.glyph(PadControl::South)` inside a button. Select a font with geometric symbols. Name detection is a hint. Let players override the family.
6. With `NativePads`, call `driver.rumble(id, [strong, weak], duration)`. It returns false for a pad that cannot rumble. With SDL, read `driver.gyro(id)` in radians per second. Use `driver.rumble(id, [30000, 8000], [0, 12000], Duration::from_millis(90))`. The pairs are low and high body motors, then left and right triggers. Check each returned flag separately. Send zeros on pause. On the web, `driver.rumble` returns an optional completion promise. Handle rejection. Browser trigger support depends on the actuator.

The [SDL controller database](https://github.com/mdqinc/SDL_GameControllerDB) ships offline under the zlib licence. Keep `gamecontrollerdb.LICENSE` with it. To update, replace both files from the same upstream revision and run the mapping tests. For local SDL overrides read a text file and call `driver.update_mappings(&text)`. Include the target platform on each line. Check the added, updated and skipped counts. Later mappings override earlier ones. Updates rescan connected controllers. Restart to discard local overrides.

A native frame can look like this. Keep polling during focus changes. Ignore join presses while unfocused. Require a fresh join after a disconnect.

```rust,ignore
for player in &mut players {
    player.set_focused(focused);
}
let frames = driver.poll();
if focused && let Some(id) = join_request(frames) {
    seats.assign(free_seat, Some(id));
}
driver.route(&mut seats, &mut players);
for player in &mut players {
    player.sample(time);
}
```

Use a lobby action context for joining. Switch to gameplay after the join button lifts. If browser permissions block polling, the empty frame releases all seats. Offer keyboard input. With SDL, `driver.device(id)` exposes the name, mapping, sensor rate and rumble capabilities. Scale feedback by the player's intensity preference. Send zero for disabled feedback.

## Open the controls screen

1. Keep one `amper_ui::remap::Profiles` in your saved settings. Deserialize it with serde. Start with its default if there is no save. Call `profiles.restore(1, &mut input)?` after loading the action map. Review any warnings.
2. Load a font with `ui.load_font`. Pass the player number and display labels to the modal.

```rust,ignore
let mut panel = amper_ui::remap::Remap::new(1, vec![
    (input.action("jump"), "Jump".into()),
    (input.action("run"), "Run".into()),
]).unwrap();
let screen = panel.load(&mut ui, &input)?;
ui.push(screen);
```

3. Resolve each UI action with `ui.action_name(action.name)`. Pass it to `panel.activate(name, &mut input, &mut profiles)?`. When it returns true, serialize profiles into your settings store and pop the screen.
4. Defaults may intentionally use both signals from a trigger. Rebinding treats its button and axis as one control. Dispatch UI Back before raw capture. Consume that press. Call `panel.cancel_capture()` on focus loss or pad removal. While `panel.listening()`, route new physical presses to `panel.key(code, &mut input)` or `panel.pad(button, &mut input)`. Set `panel.family` from the assigned device. Call `panel.snapshot(&current, &previous, &mut input)` for that player only. It captures sticks and triggers when they cross half travel. Use Axis direction before binding a scalar key to a movement axis. Skip the press that opened capture. Use `panel.capture` for mouse buttons and chords. Escape cancels capture. Conflicts leave the previous binding intact.
5. Call `panel.refresh(&mut ui, &input)` after changes. Cycle slots to add an alternative binding. Restore defaults resets this player's map. Discard or Back restores the settings from when the panel opened. Save and close commits them. Keep the panel open if writing to storage fails.

When an update takes all of an action's saved keys, restoring the profile gives the action its
free keyboard and mouse defaults back even if it still has a gamepad button. Gamepad bindings
recover the same way. A device class the player cleared stays empty.

## Recognize touches

Call `input.set_touch_controls(None)` to remove the on-screen controls. This releases their held
actions and stops checking the action map for touch controls each frame. Free touches still produce gestures.

1. Choose one gesture API for each interaction. The frame list from `Input::gestures` also reports single taps and pinches. Keep an `amper_input::gestures::Recognizer::default()`. Forward free touches to `feed(id, phase, logical_position, seconds, emit)`. Use logical pixels and a monotonic clock.
2. Call `advance(seconds, emit)` each frame for stationary long presses. Call `cancel()` on focus loss.
3. The first tap fires immediately. A second tap within 320 ms and 24 pixels emits a double tap. A swipe travels at least 48 pixels within half a second. Pinch and clockwise rotation share the pair's starting vector. Apply both to the original transform.
