# Arrange sprites in XY

1. Put a PNG in an asset root. Open a scene. To try the example, open `sprites.json` in `examples/editor`.
2. Select an entity. Choose **Add component** and pick **Sprite2D**. Click **…** beside `texture` and select the PNG. Leave `region_size` at zero to use the full image.
3. Set `region_origin` and `region_size` in texels. For example, use `[16, 0]` and `[16, 16]` for the second square in a row of 16-pixel tiles. Set `size` to `[2, 2]` to cover two grid units on each axis.
4. Set `pivot` to `[0.5, 1]` to anchor the bottom edge at its center. Toggle `flip_h` or `flip_v` to mirror the picture. Use `modulate` to tint it.
5. Choose **2D**. Drag the picture to move it. A child follows its parent's transform. Increase `z_index` to move it in front. Click again where pictures overlap to cycle through them.
6. Drag **X** or **Y** to move along one axis. Drag **R** or **S** sideways to rotate or scale. Choose **Frame** to center the picture. Press Escape to return to 3D.
7. Step a value with **-** and **+** at the bottom of the left column. For a Local entity, X and Y change its own coordinates, not the grid's.

The XY grid uses world units with positive Y up. Sprite pixels run from top to bottom. Entities without artwork keep their origin markers.
