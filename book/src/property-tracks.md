# Animate scene properties

1. Open the sample from the workspace root.

   ```sh
   cargo run -p amper_tools --bin amper -- editor examples/editor/project.json studio.json
   ```

2. Select **block**. Press **F8** to replace the browser with the animation timeline. Use a window at least 1280 pixels wide. The preview starts from a copy of the scene. Press **F8** again to return to the original scene.
3. Click the key beside **Position**. Click frame 30 on the ruler. Change X in the inspector and press Enter. Click the key again. Drag on the ruler or press **Play** to see the block move.
4. Key **Rotation** in XYZ degrees or **Scale** the same way. You can also key numbers, vectors, colours and switches. Add components and save the scene before opening the timeline. Switches hold their last value.
5. Click a diamond to select it. Ctrl-click to toggle individual keys. Drag from empty space around several diamonds to select a group. Drag the selection to move it. A key replaces any key it lands on. Click **Snap 1f** to allow fractional frames.
6. With the timeline focused, press Ctrl+C, click the ruler and press Ctrl+V. Use Ctrl+X to cut. Ctrl+Left and Ctrl+Right nudge selected keys a frame. Press Delete to remove the selected keys. Use Ctrl+Z and Ctrl+Y to undo and redo. Use the arrow keys to step one frame. Space toggles playback. Home and End seek to the first and last frames.
7. Type a node, component or property name in **Filter tracks**. Press Enter. Scroll over the lanes to see more tracks. Clear the filter with Backspace.
8. Click a lane name. Click **Linear** to cycle through cubic, nearest and linear interpolation. Nearest holds the preceding key. Select a key and click **Ease 1** to cycle through ease in, ease out and constant speed for the outgoing segment.
9. Choose **Cubic** and click **Curve**. Opening the curve limits selection to this lane. Select a diamond. Drag a diamond vertically to adjust the channel value. Drag a white handle to change the timing and slope. Click the channel letter to cycle through axes or colour channels. Click **Back to tracks**.
10. Check `examples/editor/scenes/studio.anim.json`. Each key edit saves immediately. A new **Scene** clip lasts 120 frames at 30 fps. Click **Length**, type a frame count and press Enter. Move or remove keys beyond a shorter end first. Only keyed values persist. Version 1 files open with no property tracks. The first property edit writes version 2.

## Use the keys in a game

1. Load the sidecar with `AnimSidecar::from_json`. Get the **Scene** entry from `clips`. Keep a fractional frame counter.
2. Call `amper_anim::properties::advance(clip, fps, frame, dt)` each tick. The **loop** field controls wrapping. Otherwise playback holds the final frame.
3. Call `amper_anim::properties::sample(clip, frame, bind)`. In the callback, use the node path, optional component and property to write the channel slice to your game. Stage the updates until all bindings succeed. Keep node paths and field types stable.
4. The desktop sample displays **Appearance** tint and alpha, visibility, up to 128 copies, copy offset and light power. Other game fields update in the inspector. Your renderer decides how to display them.
5. Colours use RGBA channels clamped to 0–1. The viewport skips fully transparent meshes. Scale magnitudes below 0.000001 use that minimum in the preview to keep transforms invertible. Integers round to the closest value. Rotations interpolate XYZ degrees. For a turn across 180 degrees, add intermediate keys to specify the direction.
6. If another program changes the sidecar, close the animation panel and open it again. A missing node or incompatible property prevents the clip from opening. Restore the binding or correct its path in the sidecar.
