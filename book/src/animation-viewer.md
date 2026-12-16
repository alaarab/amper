# Preview an animation graph

1. From the workspace root, run the following command to open the sample model and graph.

   ```sh
   cargo run -p amper_tools --bin amper -- editor tests/art/bobbin/export/bobbin.glb examples/editor/bobbin.graph.json
   ```

2. Press **Space** to play. Click **alert** or drag its slider to the right. The green outline moves to **Alert**. The sample plays the same clip twice as fast. Drag back to return to **Idle**.
3. Click **Layer** to inspect another layer. Scroll over the graph to browse states. Click the transition name below the graph to cycle through its edges.
4. Click **If** to edit the selected condition. Use Backspace to erase text. Type a [condition](anim-graph.md#conditions) and press Enter. The viewer checks the graph before saving and restarts it on success. Escape cancels text entry.
5. Click **Inputs** to page through the parameters. Drag a slider or click a number and type an exact value. Press Enter. A blend slider marks its sample positions in gold. The weights above it show which clips contribute to the pose. For a nested blend with a common second axis, drag the green point in the grid over the viewport.
6. Scroll over the model to orbit. Click **1x** to change speed. Click **Loop** to change how the preview handles the end of the clip. Graph transitions still apply.

## Edit tracks

1. Pause. Click **Clip** to inspect a different source clip in a blend. Drag along the ruler to see that clip in isolation. Playback returns to the live graph.
2. Use the arrow keys to step one frame. Click **Snap 1f** to allow fractional frames. The frame rate comes from the animation sidecar.
3. Turn on **Onion** to compare the source skeleton three frames earlier in amber and three frames later in blue.
4. Click **+ Event**, type a marker name and press Enter. You can also use **+ Marker** or **+ Hit**. Drag a gold event key and release to save. Select a row to distinguish overlapping events. Scroll the list for more rows. Click **Rename** to change a selected name.
5. Click **+ Track** and type a contact name. Press Enter to create its first interval on the lower lane. Drag either end to adjust it. Click the name to cycle tracks. **+ Span** inserts another interval.
6. Select an event or an interval endpoint and press Delete to remove the event or interval. Removing the last interval removes its track.
7. Check your changes with `git diff -- tests/art/bobbin/export/bobbin.anim.json`. Each edit saves immediately. Press Ctrl+Z or Ctrl+Y to undo or redo a track edit. Reopen the model to load saved markers into the running graph.
8. Open your own model with `amper editor MODEL.glb GRAPH.json`. The first edit creates `MODEL.anim.json` if needed. Reopen after external changes.

## Capture a frame

1. Append `--screenshot anim preview.png` to the first command. The capture starts 40 percent into the initial clip. Use `--screenshot anim-onion preview.png` with a model and graph to include the skeleton overlays.
2. Set `AMPER_EDITOR_PRESET` to `low`, `medium` or `high` before launching. Medium is the default. Low uses the mobile preset. The desktop editor uses the engine's native GPU backend. The editor is off in WebGL2 builds.

## Line up keys on long clips

1. Use a window at least 840 by 696 pixels. The lower left shows four named lanes on one frame ruler. E marks events. C marks contacts. Click + beside a lane to insert at the playhead. Drag a key in its lane. Press Escape to cancel a drag. Scroll there for more lanes. Click a lane name repeatedly to select overlapping keys or both ends of a short interval.
2. Click **Move**. Type a frame number and press Enter. Click the ruler away from a key to clear selection. **Seek** then accepts a frame without moving anything.
3. Check **Source** or **Graph** beside the frame control. Graph playback follows the dominant clip. A change of clip clears selection. A new sidecar uses 30 frames per second.
4. Use **Undo** and **Redo** for the last 32 track edits. Condition changes save separately. Click a state to travel by the shortest directed path. The preview ignores conditions during travel and pauses at the destination. Press Space to resume normal graph playback. The first outgoing edge is gold. Travel counts edges and waits for each blend to settle. An unreachable state leaves the graph in place.
