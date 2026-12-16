# Build an editor tool

1. Run `amper plugin install examples/editor crates/amper_plugin/samples/script_tools`. Run `amper plugin enable examples/editor script_tools`. Open the studio scene.
2. Select a node. Click **Lift** in Placement or press F10. Undo once. Open the installed `addons/script_tools/plugin.json`. Change 250 to 500 and save. Try Lift again. The editor checks for changes once a second.
3. Add a tool with a `Script` action. The string is one [Amper script](scripting.md). It runs one tick per selected node in a temporary scene. Use `translate`, `actor.get` and `actor.set`. Export `Placement__step` to create or update the step field on Placement. Spawned nodes and runtime effects stay outside the edit. The manifest registers the dock, menu item and property label. Click **Double** on the integer Placement step created by Lift.
4. For a native package, follow [Extend the editor](editor-plugins.md). Rebuild and copy the library into the installed folder. Approve each changed binary with `amper plugin trust examples/editor NAME`. The editor checks for approval changes and keeps the previous version on failure. Keep dock titles and widget names stable. The editor remembers the package and tab title, and retains widget JSON state by package and name. F9 is reserved for the sequencer.

## Draw a widget

1. In a linked Rust extension implement `amper_client::editor::EditorWidget`. Register the instance with `editor.add_widget(Dock::Bottom, 80., widget)`. Use Left or Right for a side panel. Use `editor.property_widget("Light".into(), "power".into(), widget)` for a field.
2. Read pointer, wheel and keys in `update`. Set `*cx.focused = true` to take keyboard input. Use `cx.editor.history` with `cx.scene` for edits. In `paint`, use the full `amper_ui::Ui`. Multiply logical bounds by `theme.scale` for physical pixels. Use `theme.ink`, `theme.accent` and `theme.axes`.
3. For a native library, include `"widgets":[{"name":"meter","side":"Right","extent":180,"action":"Center X"}]` in its registration. Define the named tool too. Add `"property":["Light","power"]` to replace a field. The field supplies its own bounds.
4. Handle an @ request with event `widget`. Read `selected`, `theme`, `state` and the ordered `events`. Pass the request, a mutable `amper_ui::Widget` and its model to `amper_client::editor::widget_reply` with the dev feature. The helper calls input, measure and draw. It returns local RGB quads and activates the tool when input returns an action. Read action indices, values and pointer positions from the returned `actions`. For text add `"labels":[[[8,4],"Power",[1,1,1,1]]]`. The helper forwards navigation keys. Read typed text from each event’s `keys`. Set the reply's `state` to JSON for the next request. The host clips up to 4096 quads. It batches input changes. Use a linked widget for continuous animation or direct UI access.

## Edit several nodes together

1. Register a tool with `"action":{"Transaction":"organize"}`. Read the @ event `transaction`. The request includes `tool`, the whole `scene` and the `selected` document.
2. Return one object like this. Supply scene-format entities to Create and typed field values to Set.

   ```json
   {"operations":[{"Reparent":["lamp","stage"]},{"Set":["stage/lamp","Light","power",{"Number":2}]},{"Delete":"old"}],"drag":false}
   ```

3. Use `{"Create":["lamp",ENTITY]}` with a fresh path. Delete removes a branch. Reparent accepts null for the root. Operations run in order. One undo restores the batch. Consecutive drag samples with matching nodes merge. End a linked drag with `history.end_drag()`.
4. For callbacks across frames, start each operations list with `{"Sample":"slider-1"}` and use the same changed nodes in each sample. Pick a fresh ID per gesture. Send only `{"Finish":"slider-1"}` on release or `{"Cancel":"slider-1"}` to restore the original values. An intervening edit ends the gesture.
5. Add `"handle":["Light","power"]` to a line gizmo without a click action. Drag a segment midpoint horizontally. Hold Ctrl to snap or Shift for fine control. Press Escape to cancel. For separate controls add `"handles":[{"id":"power","segment":0,"property":["Light","power"]}]`. Drag the endpoint along the projected line. Set secondary to true to use the opposite endpoint.

## Import assets

1. Enable a native importer that registers `"imports":["xyz"]`. Put a source under the project folder. Keep it outside addons, build folders and hidden directories. JSON is reserved for editor documents.
2. Click the source line in **Import** to cycle files. Adjust scale. A legacy XYZ importer receives a path. The editor scales the returned translations. It writes `point.xyz.scene.json` and a matching `point.xyz.import.json` beside `point.xyz`. Keep the pair together. External edits to the generated scene block replacement.
3. For dependencies, register `"import_options":true`. Handle the @ event `import`. Read `source` and `scale`. Apply scale yourself. Register `"options":{"quality":["Draft","Final"]}` beside import_options. Click the option name to change fields and its value to cycle choices. Read `settings.quality` in the request. Return `{"scene":DOCUMENT,"dependencies":["palette.txt"]}`. A new dependency list triggers a second pass to verify input stability. Paths start at the source folder and must stay in the project. Use an empty list for independent inputs.
4. Edit the source or a dependency. The editor checks content digests and updates the output. Reopen an already open scene to see the disk version.

## Try the widget examples

1. Open `crates/amper_plugin/samples/script_tools/plugin.json`. The counter replaces Appearance copies. It keeps its exports between frames. Selecting a different node resets the widget. Click **Add copy** to update the integer and undo once.
2. Set `script` to a Rhai program. Read local coordinates with `input("x")` and `input("y")`. Other inputs are width, height, pressed, held, released and wheel. Edit the temporary actor and call `emit("apply")` on a click. For a drag, emit `sample` on movement and `finish` or `cancel` on release. Each selected node receives the gesture. Draw a label with `emit("text|12|2|Add copy")`. Draw a box with `emit("rect|0|0|32|18|255|80|40")`. The numbers give x, y, width, height and RGB.
3. Build the native diamond example from [Extend the editor](editor-plugins.md). This package demonstrates an alternative Appearance editor. Enable just one of the two examples. Choose **Add point** to create a scene node with a transaction. Click minus or plus in the Copies row to set the count across selected nodes.
4. Add a file named `point.xyz` containing `1 2 3`. Create `point.factor` containing `2`. Inspect the generated point. Change the factor to 3 and check for coordinates 3, 6 and 9. Choose **Z up** in Import to swap the last two coordinates.
5. To connect your own native widget, return a `transaction` object with your drawing response. The widget request includes the active node's `id`. For a separate native tool, set `activate` and read `actions` in the tool request. The two paths are exclusive. State should be small. The helper limits each response to 4 MiB and each callback to two seconds.
