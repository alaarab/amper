# Inspect a selection

1. Open the studio example and select a block. Drag a colored axis label to scrub. Click its number to type a replacement. Press Enter to commit. Escape or clicking elsewhere discards the text. Hover over the number to read the full value below.
2. Add Appearance if it is missing. Fold it and type `Appearance/light` in the filter. Clear the filter with × to restore your folds.
3. Click **Diff** to show changed rows. Hover over a reset arrow to preview the target. Click it to restore the whole row. Each selected instance uses its own inherited value. Plain objects use the component template or the default transform. Click **Diff** again to show everything.
4. Drag a slider or use its arrows. Hold Shift for a finer label drag. Press Escape during a drag to cancel.
5. Right-click a value and choose **Copy**. The menu names the source object for a multi-selection. Position and scale copy one axis. Rotation copies the quaternion. Component vectors copy all axes. Choose **Paste value** on a compatible property. **Copy JSON Pointer** copies a path relative to the entity.
6. Try a component that exposes a boolean or enum in your own scene. Select several objects. A dash in a checkbox means the values differ. Click once to enable all of them. Click an enum, type part of a name, and use the arrow keys and Enter to choose it.
7. Click a component band or nested heading to fold it. A red count shows how many fields fail validation. Hover over a red label to see the property and object below. Undo a completed edit with Ctrl+Z.

## Edit two objects together

1. Run `amper editor examples/editor/project.json studio.json`.
2. Expand **stage**. Click **block**, then Ctrl-click **upright**. Press F to frame both models.
3. Find Position in the Inspector. The two X values differ. Replace the X value with `2` and press Enter. Both models now have the same X coordinate.
4. Press Ctrl+Z to restore both positions. Click **block** to inspect it alone.
5. Click **upright**, then use the Inspector’s back arrow to return to **block**. Check the active row in the [scene tree](tree-selection.md).

See [Inspector controls](inspector-controls.md) for pinned properties and asset copies.
