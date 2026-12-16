# Inspect a running game

1. [Launch the hot example](hot-reload.md) and press F5. Expand **stage**
   and select **mini**. Under **Live 102 v1**, set **Speed % [0]** to 50.
   Hold D. The player moves at half speed.
2. Change SPEED in the Rust file and save. Watch the revision advance.
   Select mini again. The multiplier stays at 50. Select a pickup under
   **Runtime** and edit **Points [0]** before collecting it.
3. Edit an authored field such as the stage tint. Save the scene to keep
   that change on disk. Live bytes belong to the running session. F4
   clears them and the live undo stack.
   Undo preserves unrelated movement. Change scale, move the player, then
   undo the scale edit. The player stays at the new position. Translation
   and scale track each axis separately. Rotation is a single edit.
   If gameplay replaces the entity or changes the same field, undo or redo
   reports the skipped edit. Press again to continue through history.
   Pause before copying, adding or removing entities.
4. Label a byte during migration with
   `g.call(FIELD, request(0, PICKUP).bytes(b"Points")?)?`.
   The first argument to request is the byte offset. Unlabelled bytes
   appear by index. Keep offsets stable when extending a layout.
5. To copy a group, call PREFAB on the root. Call PREFAB_MEMBER once
   per additional entity with the same key. INSTANCE translates the group
   by the root displacement. Use MEMBER with the returned root and a
   zero-based index to find a copy. Moving the root moves its descendants. Use GROUP_OFFSETS with XYZ
   radians in a and scale in b to transform member offsets. Mesh geometry
   keeps its size. Removing
   the root removes its remaining members. Joints and rigs stay behind.
6. Edit actions.json beside Cargo.toml and restart the editor. Use the
   engine input map format. Reserve menu, pick, orbit and context for
   the editor. Try the left stick and South button. Read a named action
   with `g.call(ACTION, request(0, key("move")))?`. The result holds
   button state in value, axes in a[0..2] and press and release counts
   in b[0..2]. F4 and F5 belong to the editor.
