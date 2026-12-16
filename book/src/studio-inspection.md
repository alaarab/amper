# Inspect the studio

1. Run `amper editor examples/editor/project.json studio.json`. Select **block**. Hover over a transform axis to read its full value.
2. Double-click the copper material in the asset browser. Choose **PBR**. Adjust **Base color** and **Surface** in the inspector. Hold Ctrl for smaller steps. Use **Save** in the preview dock to write the file.
3. Close the preview. Click **+** in the hierarchy. Page through the menu to **Add Terrain**. Create a field or attach an existing one.
4. Select the terrain. Adjust radius, strength and falloff on the right. Choose **Next layer** to paint. Press F8 to show or hide assets.
5. Select **block** again. Press F8 to open animation tracks. Click a key icon next to a property. Press F8 again to return to the scene.
6. Press F7 to compare the sample menu across devices. Desktop and 4K use separate card sizes. Keep the phone and tablet layouts independent.

## Work at higher precision

1. Click an axis to edit its value across the inspector. A mixed selection shows **Mix** when the values differ.
2. Click a material factor or brush value. Type the new number, then press Enter. Escape cancels. Click the coloured strip below a channel to set its value. **R** restores the saved factor. **Undo** and **Redo** step through material edits.
3. In the UI preview, click a device heading to enlarge it. Click the heading again to compare all devices.
4. In the scene timeline, scroll over the frame numbers to zoom at the pointer. Use the arrows beside **Fit** to pan. Click **Fit** to see the whole clip again.
5. Click a group heading in the material or terrain inspector to fold it. Click **Filter** and type a field name. Press Escape in the filter to clear it.
6. To compare saved layouts, run `amper editor examples/editor/project.json studio.json --screenshot ui-4k layout.png`. Use `ui-desktop` for the enlarged desktop or `ui-native` for all four devices on a 3840 × 2160 canvas.

## Keep edits separate

1. Check **Transform values** for long signed decimals as you scrub. The inspector repeats those values at full width below the fields.
2. Save the material draft before switching assets. If another editor changed the file, compare that file with your draft before reverting. Revert discards the draft.
3. Use the timeline's undo and redo controls for track edits. Key a property before closing the preview. F8 restores the scene and its separate edit history.
4. Zoom the ruler before dragging neighboring keys. Drag a curve key vertically to change its value. Drag a tangent handle to adjust the transition.
