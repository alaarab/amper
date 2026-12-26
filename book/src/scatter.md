# Scatter, wind and water

## Paint a stroke

1. Open a scene in the desktop editor. Select a prop to copy. Choose a
   separate model or terrain as the surface. Leave terrain editing off.
   Press **F4** to add a Scatter brush to the prop inspector. Set the
   radius, density, yaw range, scale range and seed there. The initial
   hit locks the surface until release. A stroke allows 8,192 attempts.
2. Hold **B** over the surface. Move the green ring, then release B to
   place the copies. Use the bracket keys to resize the disk and minus or
   equals to change density for this stroke. Escape cancels the stroke.
   A short tap paints one disk. Leave space around
   cliffs. Each sample searches one brush radius above and below the disk.
3. Hold **Shift** before pressing **B** to erase with the orange ring.
   This removes visible, unlocked copies from the same prop and surface
   within the radius. The source and surface paths identify the layer.
   Renaming either breaks the link. Undo or redo a whole
   stroke with the usual scene commands. Save the scene.
4. For props without inspector settings, put `scatter.json` in the first directory
   under `scene_roots`. Use metres, attempts per square metre and radians.
   Omitted fields take the defaults shown here.

   ```json
   {
     "radius": 2,
     "density": 1,
     "scale": [0.8, 1.2],
     "yaw": [0, 6.283185],
     "align": true,
     "collision": false,
     "seed": 1
   }
   ```

5. Set `collision` to true to copy the source's `Collision` component.
   Set `align` to false to keep the original up axis. To replay a layout,
   pass the same ordered contacts and projection to
   `amper_edit::scatter::Brush::paint`. A different mouse path changes
   the contacts. Missed samples leave gaps.

## Draw many copies

1. Group copies by mesh and material. Convert each transform to an
   `amper_render::multimesh::Placement` with linear RGBA and four custom
   floats. The editor stores individual entities and groups painted
   models for drawing. Use `MultiMesh::submit` to keep registered
   materials with the scene renderer. Keep the same `Arc<MultiMesh>`
   between frames. Call `group.submit(&mut scene, model, [0., 0.02, 0.1], None)`
   each frame. Replace the example errors with the local deviations of
   the three authored levels. The renderer bounds the error in pixels on
   both axes for each cell, including the effect of depth changes near
   the screen edges. Missing levels use the nearest available
   mesh. Each rigid mesh keeps one packed GPU stream. Replacing the Arc
   rebuilds it. Loading models does not. The two payload vectors hold colour
   and custom data. Use the main camera for this path. Budget 116 bytes
   per placement per rigid mesh, including meshes in other detail levels.
   For example, 10,000 placements across three one-mesh levels use
   3,480,000 bytes for the streams. Shadow views reuse the buffers but
   draw the base level for each view. Check draw counts with shadows on.
   Flip placements at random if you like: an opaque or cutout material
   draws a mirrored group with two draws where an ordinary one takes one.
   Where a mirrored placement partly overlaps another at exactly the same
   depth, it can show on top. Blended materials, stencil and shaders that
   read the instance index keep the order within a cell, with one draw for
   each change of side.
   For static batches with a dedicated
   position-only shader, follow the steps below.
2. Call `MultiMesh::new` with a cell size, a local radius around the
   origin and extra world space for wind or waves. Try 16 metre cells.
   Smaller cells improve culling and increase draw calls. Budget 80 bytes
   per copy for the dedicated pipeline.
3. Call `index_levels` with the base indices and the generated levels
   mapped to `(level.error, level.indices.as_slice())`. Use an empty
   iterator for one level. Upload the returned u32 indices once.
   Call `bake` with the device and returned levels. Keep the batch.
4. Create a single-sample `pipeline`. Bind packed xyz positions at slot
   zero and your index buffer. Bind `Environment` at group 0 binding 0.
   Set its matrix to the current view projection in column order.
   Call `Batch::draw` with the same matrix, target height and preset.
   Pass `|chunk| depth.hidden(chunk)` with an `Occlusion` grid from this
   camera's opaque pass. To build a CPU grid, create
   `DepthTiles::new([64, 36], vp)` and add solid opaque world triangles
   with `triangle`. Pass `Some(&tiles.grid())` to `submit`. Exclude
   transparent, cutout and one-sided surfaces unless you check facing.
   Use the same camera and geometry for the grid and the render.
   Use the maximum depth per tile, including clear
   samples. Use `|_| false` without a current grid.
5. Choose `Surface::Wind` for plants rooted at local Y zero. Supply plant
   height, phase, sway and flutter in the custom floats. Share wind XZ,
   speed and gust strength across batches. Update the first water float
   with elapsed seconds each frame.
6. For `Surface::Water`, use a subdivided XZ grid. Set the water floats
   to elapsed seconds, amplitude, absorption distance and foam width.
   Bind separate opaque colour and linear depth textures at bindings 1
   and 2. Match the output size. Depth is positive view distance for a
   perspective camera. On Mobile and WebGL2, omit these textures and set
   custom W to water depth and custom XY to the local XZ depth gradient. This path skips refraction.
7. To use wind on a textured rigid model, wrap its material with
   `wind_material(module, max_displacement)` before registration.
   Reserve group 0 binding 2 for wind. Call `scene.set_game_uniform`
   each frame with four packed floats for XZ direction, speed and gusts.
   Keep the stock mesh and shadow vertex entry points. Set the batch
   padding to cover the maximum displacement.
8. To put water into the main renderer, create a `SceneBatch` with
   the baked batch, position buffer, index buffer and `Surface::Water`.
   Supply it in `SceneOverlays::vfx`. The renderer supplies resolved
   opaque colour and depth on High and Medium. Mobile and WebGL2 use
   the baked depth gradient. The contributor occupies the VFX slot.
9. See `crates/amper_render/tests/scatter.rs` for the pipeline bindings
   and a 100,000-copy frame benchmark.
