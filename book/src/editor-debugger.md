# Debug a game in the editor

1. Build your native game with the current client. Save the scene.
   Run `amper editor examples/editor/project.json studio.json` with your
   own project and scene names. Click **Debugger** above the asset grid.
2. Click the path field. Type the path to the executable and press Enter.
   Relative paths start in the directory where you started the editor.
   You can also set `AMPER_GAME` before starting the editor.
   Click **Run**. The game starts in the project directory. Read
   `AMPER_SCENE` in your game to load the absolute path of the saved scene.
   Otherwise the game opens its usual starting scene.
3. Choose **Remote** below the hierarchy. Click a node to see its latest
   components. Expand a section. Click an axis or value and press Enter.
   Use decimals for fractional axes. Quote strings. Click a checkbox, choice or color to edit it.
   Escape cancels a pending edit. Check **Errors & log** for rejected edits.
   The game must [export editable nodes](debug-protocol.md). Choose **Local**
   to return to your scene. Remote edits stay in the game.
4. Click **Pause**, then **Step** to advance one frame. Click **Resume**
   to continue. **End** terminates the launched process.
5. Open **Profiler**. Click or drag on the CPU time graph to inspect a
   frame. Use the arrows for nearby frames or **Latest** to follow play.
   The interval includes pauses. Search filters scopes and passes.
   Scroll over each list for more rows. **Stop recording** freezes frame
   collection in the editor. **Record** starts collecting again.
6. Open **Visual profiler**. Compare pass durations in milliseconds.
   Green bars show GPU timestamps. Orange bars show CPU encoding time.
   Late results appear on the frame that submitted the work.
7. Open **Monitors**. Click a metric to hide or show its chart.
   Network bytes are cumulative. Heap bytes need the heap wrapper.
   Open **Errors & log** for the latest 2,000 output lines. Standard
   error and debugger failures appear under **Errors only**.
8. To save a recording, use [amper profile](debug-protocol.md).
   End the live session, enter the NDJSON path and click **Open**.
   The editor retains the latest 4,096 frames or 500,000 scopes,
   whichever fills first. The remote tree shows the last snapshot.

9. Read the blue CPU graph and green GPU graph on separate scales.
   Search to graph matching GPU passes. Red marks missing data. Grey
   marks a recording break. An expired selection stays marked until
   you select another frame. The inspector always shows the latest tree.
10. If the file ends mid-packet, inspect the readable prefix and check
    the log. If a reply is overdue, wait for it before sending another
    command. The editor keeps the game alive. A disconnected game
    needs a new launch to reconnect. Use **Refresh** to request a tree.
11. If a reply never arrives, choose **Disconnect** to release the
    game without repeating a command. An unsent property stays in its
    field. Press Enter to retry after a refresh or Escape to cancel.
    Click a spike to select the highest sample in that graph column.
    Use the arrows to check individual frames around it.
12. Gold property names mark unsent drafts. Click the value to return
    to a draft after changing tabs. A new session clears drafts.
    If a write fails, delivery is uncertain. The editor disconnects
    the stream. Check the game before repeating the edit.

13. Roll the wheel to zoom around the pointer. Drag the blue strip under
    the graph to pan without moving the selected frame. Click **Latest**
    to reset. Sort by calls, self time or total time. Self time excludes
    nested scopes. The visual profiler sums matching CPU encoding passes.
14. Click a log line for details. A project-relative file and line such as
    `scene.txt:18` opens source context for files up to 1 MiB. Click **Back**.
15. Follow the [browser guide](debug-browser.md) to connect a wasm game
    or inspect stack frames and GPU allocations.
16. Compare CPU encoding and GPU execution for the same render passes.
    GPU timing requires timestamp queries. Results may arrive later.
    The blue history covers CPU encoding even when GPU timing is unavailable.
    The green history covers GPU work. Each graph uses its own scale.
17. Pause or step with **Stack trace** open. Wait for the next snapshot.
    Resume clears it. A normal pause lets you step a whole frame.

## Stop inside a native Rhai script

1. Build the game with the `client` feature of `amper_script`. Run the
   script runtime in the game loop. Save the script and the scene.
2. Open Script with F3. Click a line number beside a statement in the
   scene script. Close Script. Launch the game with **Run** in Debugger.
3. Open **Stack trace**. When the statement runs, the game waits before
   executing it. Select the entity to see the current scope. Select a
   function to inspect its call arguments and saved scope.
4. Click **Step** to stop at the next statement or **Resume** to continue.
   Click **Over** to skip nested calls or **Out** to return to the caller.
   In Stack trace, type `=score * 2` in Search and press Enter. Read
   `$result` in the selected frame. Select a Boolean expression in the
   script and press Ctrl+B to condition a breakpoint.
   Click the line number again to remove the breakpoint.

A stop expires after five minutes. While stopped, resume before editing
the remote scene. Watch lists belong to editor trials. Browser
games use frame stepping.
