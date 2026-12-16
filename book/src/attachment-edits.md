# Edit an attachment during play

This example uses [Local (experimental in 0.3)](editor.md#arrange-a-group). World space is the default.

1. Place a lamp at X = 10 and its child bulb at world X = 14.
2. Start playback. Let the lamp turn.
3. Select the bulb and Ctrl-click **Transform**. The bulb stays where it is. The scene stores local X = 4 using the original lamp pose. During play the inspector shows the live offset.
4. Press Z to undo. The bulb keeps its live position and stops following the lamp.
5. For a linked prefab, enable **Editable Children**. Match the source’s Local or World setting before you apply or revert a transform axis. This keeps other copies in place when you switch modes.
6. Move a local bulb during play. Change only its rotation or scale. Its live position stays put.
7. Switch the bulb to **World**. Turn the lamp again. The bulb now turns only when you rotate it or its own simulation turns it.

When you open a 0.2 scene, an explicit child link keeps its source coordinates unless the scene supplies an override. For example, a bulb at X = 4 stays at X = 4 when the linked lamp loads at X = 10.
