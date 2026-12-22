# Inspect a browser game

1. Serve the wasm game over HTTP on localhost or 127.0.0.1.
   Build it with debug assertions, or turn on `amper_client`'s `debug-link`
   feature for an optimized build. Never publish a build with that feature.
   Open the [debugger](editor-debugger.md) in the native editor.
2. Click **Web**. Copy the query shown at the bottom into the game URL.
   For example, if the editor shows `?amper_debug=49152`, open
   `http://localhost:8000/?amper_debug=49152`. Use `&` instead of `?`
   if the URL already has options. Open it within 90 seconds.
   Use trusted local pages only. The listener accepts one connection.
3. Choose **Remote**. Expand a component and click an axis. Type a number
   and press Enter. Click a color swatch and choose **Apply** or **Cancel**.
   Remote edits go to `Game::debug_edit` without local undo.
   Export a numeric array of two to four elements for a vector.
   Use three or four channels from zero to one for a field named
   `color`, `colour`, `tint`, `rgba` or `albedo`.
4. Supply choices beside a field in your component JSON.
   For example, use `{"mode":"Solid","$choices":{"mode":["Solid","Wire"]}}`.
   Validate the selected value in the game. The editor sends the field path
   and the selected value. It sends the whole array for a color.
5. Open **Profiler**. Roll the wheel over the graph or use **+** and **−**
   to zoom. Use **«** and **»** to move half a view. **Latest** resets zoom.
   Click a header to sort. Click again to reverse it. Each row combines
   calls with the same name across threads in one frame. Self time excludes
   nested work. Dropped scopes can make self time too high.
6. Pause the game. Open **Stack trace**. Select a frame to filter its locals.
   Have `Game::debug_stack` return frames from the innermost call out.
   Use objects like `{"name":"tick","source":"world:42","locals":{"dt":0.016}}`.
   These are game-supplied frames. Rust locals are unavailable automatically.
7. For a native Vulkan or D3D12 game, open **Video RAM**.
   Click **Snapshot** to refresh the allocator totals and up to 64 largest
   resources. The report excludes allocations outside the allocator.
   Browser games do not expose this report.
8. Click **End** to detach the browser. To reconnect, click **Web** again
   and reload the page with the new port. Keep `?amper_debug=1` for the
   same-origin iframe debugger.
9. Use a decimal such as `0.5` for an axis even if its old value was `0`.
   The game decides which fields require whole numbers.
   A suspended browser may stop sending data. If a reply stays overdue,
   disconnect and reconnect before retrying an edit.
10. Drag the blue strip below a zoomed graph to pan. **Monitors** resets
    the zoom. GPU samples can arrive late or be lost during readback.
    A snapshot must fit in one packet under 4 MiB. Check **Errors & log**
    if a stack is too large. A WebSocket with unacknowledged messages
    detaches after 30 seconds without an acknowledgement.
