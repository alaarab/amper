# Accessibility

## Make a menu usable without a mouse

1. Give each button a short label. Set `accessible_name` and `accessible_description` for an icon, field or custom control. Both accept a localised string such as `@menu.play`. Amper uses the id when there is no caption. Password values stay out of the tree.
2. Set `default_focus` on the screen. Put controls in reading order. Use `"nav":{"right":"apply","next":"apply","previous":"cancel"}` to override directional and sequential moves. If the named control is hidden or disabled, the move goes to the nearest control that way, or to the next one in order.
3. Create `MenuActions::new(input)` once. Call `set_contexts` when editing changes. Call `ui.clear_actions()` and then `dispatch` before gameplay handles input. If you handle input yourself, call `ui.dispatch_accessibility()` after clearing the old actions. Bind the menu actions to both keys and pad buttons.
4. Test Tab, Shift+Tab, directional moves, accept and back. Open a modal and check that focus stays inside. Close it and check the previous screen.
5. After layout, inspect `ui.accessibility_tree()` in a test. The client connects it to AccessKit on Windows, macOS and Linux. The browser exposes HTML controls and ARIA states. A custom host can use `accessibility::Bridge` before showing its window, forward events and call `sync` after layout.

AccessKit core 0.24.1 offers MIT or Apache 2.0. The winit adapter 0.33.2 uses Apache 2.0. Include the Apache licence and applicable notices when distributing them.

## Offer display options

1. Set the saved UI scale or use `ui.set_scale_override(Some(1.5))`. This enlarges text and targets together. Test long labels at the largest scale.
2. Call `ui.set_reduce_motion(true)` to suppress motion. Apply `ui.set_palette(Palette::HighContrast)` for white text on black and yellow focus.
3. Try `Deuteranopia`, `Protanopia` and `Tritanopia` from `amper_ui::accessibility::Palette`. The focus border uses the first colour. Use `palette.inks()` for accent and warning colours in your own art. Include a symbol or word with each warning.

## Add subtitles and captions

1. Load a font. Call `let mut track = amper_ui::prefabs::Captions::load(ui)?;` and push `track.screen`.
2. Make a list of `Cue` values with start and end times in seconds, speaker, text and a sound flag.
3. Call `track.update(ui, &cues, playback_seconds, closed_captions)` before layout. Speech appears in both modes. Sound descriptions appear in brackets with closed captions. Pass an empty slice to clear the track.

## Let players change controls

1. Resolve the action with `input.action("jump")`. Collect allowed keyboard and pad bindings in a vector.
2. Call `let picker = amper_ui::prefabs::Remap::load(ui, "Jump", action, 0, choices)?;` and push `picker.screen`.
3. Call `picker.apply(ui, input)` before clearing UI actions. Show any conflict and let the player choose again. Save the input settings after success.

## Use the editor

1. Open the Scene tree. Activate an item to select it. Use its checkboxes to expand a branch, add to the selection, hide the item or lock it.
2. Inspect the selection. Set a transform or scalar field, or change a vector axis. Toggle a Boolean or cycle a choice. The editor validates changes through its normal history path.
3. Expand a component or group. Read each axis separately. A mixed axis says “Mixed”. Set that axis and undo to check both objects.
4. Select one object to edit a collection. Use the page buttons to find an item. Set its value or enter a zero-based index to move it. Use Add key for a dictionary.
5. Open Add component. Activate a template, then try Remove and undo.

## Connect a custom control

1. Register a `Widget` and make the node interactive. Import `Action` and `Role` from `amper_ui::accesskit`.
2. Implement `Widget::accessibility`. Set a label, role and current value. Use `set_min_numeric_value`, `set_max_numeric_value` and `set_numeric_value_step` to match your range. For a dial, call `node.add_action(Action::Increment)` and advertise Decrement too.
3. Implement `Widget::accessibility_action`. Check `request.action`, update the dial and return true. Return false for default handling. Keep the hook free of side effects when it only describes the control.
4. Inspect `ui.accessibility_tree()` again. Check the new value and focus. In the browser, use Right or Up to increase the dial and Left or Down to decrease it. Test Tab and Shift+Tab from the canvas and from an input.

## Check a build

1. Enable a screen reader before opening the game. Try Narrator on Windows, VoiceOver on macOS or Orca on Linux.
2. Move through the menu. Verify the label, role and value at each stop. Change a value and check the game state.
3. In a browser, inspect the accessibility tree and Tab through the controls. Use Page Up and Page Down on a scroll region. Verify that closing a modal removes its controls.
4. Try a password field. Check that the tree never reports the secret. Test captions with overlapping cues, seek backwards and switch sound descriptions off.
5. On Linux, start Accerciser and open the editor. Expand the application, window and Inspector. Select Position Y. Move down once and check that Position Z receives focus. Open a Boolean field and check its reported state before and after activation.

## Check browser focus and undo

1. Install the Rust target `wasm32-unknown-unknown` and the matching wasm-bindgen CLI.
2. Run `cargo build -p amper_ui --example aria_probe --features dev,webgpu --target wasm32-unknown-unknown`.
3. Run `wasm-bindgen --target web --out-dir probe target/wasm32-unknown-unknown/debug/examples/aria_probe.wasm`. Adjust the path if you set a different Cargo target directory.
4. Put `<body><script type="module">import init from "./aria_probe.js"; await init()</script>` in `probe/index.html`. Serve that directory over local HTTP and open the page.
5. Inspect the body in the browser. Its `data-test` attribute should read `CancelApplyCancelApplyOutside10FreshUndo`. This checks focus, arrow keys, an unrelated page button, a custom dial and draft replacement.
6. In the editor, set an array item from 10 to 11. Start a new draft and undo the first edit. Confirm the field reads 10. Leave the field and check that the draft does not return.
