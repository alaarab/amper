# Block out a level

1. Run `amper editor blockout yard.json`. A new file starts with a doorway,
   a tiled floor and a curve. Turn the mouse wheel to orbit. Use the bottom buttons to
   pan and zoom. **Home** resets the view.
2. Open **Solids**. Choose **Child 1** to edit the box that cuts the door.
   Switch between **Subtract**, **Union** and **Intersect**. Move the box
   with the axis buttons. Each click moves it a quarter metre. **Tint**
   changes the surface ID, including the inside faces of a cut.
   **Enter** opens a child for nested operations. **Parent** goes back.
   Use **Earlier** and **Later** to change operation order. The size
   buttons scale the selected shape. For cylinders, Y changes height.
   X and Z change radius.
   Select a child at its white marker. Drag a colored axis end to move it.
   The gold outline shows the operand before any cuts.
3. Add a shape. **+ Mesh** uses the current GridMap palette item.
   **Add to palette** stores the selected shape at the cell origin.
   **Next** cycles through the root's children. **Bake to mesh** writes
   the solid tree to `yard.mesh.json`. **Collision** writes the fixed
   bodies for the whole blockout to `yard.collision.json`.
   Keep the source to edit it later.
4. Open **GridMap**. Select a tile and click **Rotate** for a quarter turn.
   **Up** and **Down** change floors. Drag to paint, drag between opposite
   corners to fill, or drag with **Erase**. Cells are one metre apart.
   Use **Change axis** to step through the six signed planes. The camera
   follows the plane. Rotation turns the brush about the plane normal.
   To import a palette, put a scene named `yard.glb` beside `yard.json`.
   Give each static mesh a unique name. Choose **Import library GLB**.
   Matching names replace old tiles. Each tile uses its local pivot.
5. Open **Path**. Drag a white point to move it on its horizontal plane.
   Select **Drag height** to move points and handles vertically.
   Drag a gold handle to change the bend. Turn on **Sweep profile** to
   preview a strip along the curve. Pick **Pipe** for a round section.
   **Close** connects the last point to the first. Select **Loop** and
   **Play** to preview a follower. Set its starting distance with the
   metre buttons. Select a point before inserting or deleting one.
   Use **Reset selected handles** to pull collapsed handles out again.
6. Use **Undo** or **Redo** to review changes. Click **Save** before
   closing. Reopen the same file to continue.

## Use the resource in a game

1. Read the JSON with `serde_json::from_slice::<amper_blockout::Blockout>`.
   Call `root.bake()` for the solid and `sweep()` for the strip. Vertices
   use metres. Each triangle has one material ID.
2. Build a custom palette with `MeshLibrary::from_scene`. Pass named
   solids in cell-local coordinates. Use closed meshes with outward winding.
   For nested cuts, add an operation and a solid to a child's `children`.
3. Call `grid.chunks(&library, None)` to build the initial meshes.
   For later edits, keep the set returned by `grid.fill`. Remove those
   chunks and their colliders. Replace them with the meshes from
   `grid.chunks(&library, Some(&dirty))`. Empty chunks stay removed.
   Use `mesh.collision()` to build a static triangle collider for
   `amper_physics`.
4. Call `route().bake(32)` on the resource after edits. Increase the subdivision count for
   tight turns. Advance `PathFollow.distance` in metres and call
   `pose(&baked)` for position and rotation. Local positive Z faces
   along the path. For a pipe, use a circular profile with `Shape::Sweep`.

## Read a bake

1. Load the mesh JSON as `amper_blockout::Mesh`. Each entry in `corners`
   holds three normals and UVs in triangle order. Use the corner data
   when splitting vertices for rendering. Procedural faces use planar UVs.
2. Look up a triangle's material in `resources`. Keep the referenced GLB
   beside the scene for its original textures. The workspace previews
   base colors. IDs zero through three use the built-in palette.
3. To build physics from source, call `collision_world()` on the resource.
   To load an exported world, deserialize it as `CollisionScene`.
   Set each surface’s layer and mask bits, then call `world()`.
4. Work near the origin with closed, consistently wound solids. Avoid
   tiny features and overlapping sweep sections. Check the result before
   exporting collision. Save before closing or close twice to discard edits.

## Recover after an external edit

1. If a save fails, check the source and exported files for changes made by another program.
2. Copy the changed file to a safe location. Restore the version you opened to retry the save, or close and reopen to use the external version. Closing twice discards local edits.
