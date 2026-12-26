# Light a room with real-time probes

1. Add **GI Volume** to a node at the centre of the room. Set **Half size**
   to half the room dimensions in metres. Start at 1 m **Spacing**.
2. Add a static mesh and a point light. The lit viewport voxelizes rigid
   asset meshes and terrain triangles. It samples available RGBA8 base
   colour, alpha and emission textures at triangle centres. Split large
   faces for finer detail. Compressed textures use material factors.
   Posed characters and material overrides are omitted.
3. Move the light towards a red wall. Choose **Debug → Irradiance**.
   Look for red on the floor. Choose **Probes** to project sample locations
   onto surfaces. Return to **Off** for normal shading.
4. Set **Sky** to zero in a sealed room. Outdoors, raise it to add light
   along rays that escape upwards. Reduce ambient fill if shadows look flat.
5. Pick **Low**, **Medium**, **High** or **Ultra** for 16, 32, 64 or 128
   rays per full update. Start with **Update budget** at 1 ms. The range
   is 0 to 8 ms per volume. Zero disables updates and shading. Smaller
   budgets take longer to settle. Adjust **Gain** for indirect brightness.
6. Add a **GI Box** for a thin partition if light leaks through. Give it
   thickness and match the visible surface. Up to 24 axis-aligned boxes
   can block interpolation between a surface and a probe. Boxes past
   the 24th are left out, as are those without thickness, and the log
   says so once. Two 16³
   visibility grids reject paths across intervening mesh cells. The
   inner grid uses full voxel resolution. The outer grid uses half.
   Two surfaces in one cell can still leak.

## Cover a larger scene

1. Enable **Open world** on the first volume for unlimited camera travel.
   Four 4 × 4 × 4 grids snap to world cells at 1, 3, 9 and 27 times the
   spacing. The far pair uses a second voxel grid and one third of the
   budget. At 1 m spacing the outer grid fades between 27 and 40.5 m.
   A budget below two microseconds disables the far pair.
2. Add a second volume for a room. It replaces the automatic far pair. Its contribution fades over one of its
   probe spacings at the boundary. Scene traversal order chooses the primary
   volume. It controls debug display, sky and ray quality for both grids.
   Each volume has its own spacing, bounds, gain and budget.
   If a room volume is invalid, the previous room or automatic far pair
   keeps its coverage and blends as before. Both volumes share the same
   GI boxes, even when only the second volume runs.
3. Profile a moving camera. The 32³ voxel grid has half a probe spacing
   per cell. Moving a rigid instance rebuilds its layer. Scrolling preserves overlapping cells and fills
   exposed strips. A changed terrain submission rebuilds its layer.
   Changes repack the grid and upload the range of modified cells. Fast motion can expose
   empty probes before the next update.
4. Check `Renderer::gi_update_ns()` on a device with timestamp queries.
   The soft budget covers compute. Measure CPU voxelization and surface
   shading separately. Each active volume uses about 273 KiB of GPU buffers.
   Each view reserves another 13,440 bytes for both caches.

## Submit geometry from a game

1. Set `scene.gi_volume = Some((Volume::default(), DebugView::Off))` after
   clearing the scene. Import the types from `amper_render::gi`. Submit
   lights as usual. The sun and first eight point or spot lights contribute.
2. Submit asset meshes as usual. For generated models, keep an Arc of
   the model. Push a `StaticMesh` with that model, its revision and its
   world transform into `scene.gi_meshes` each frame. Increase the revision
   when geometry changes.
3. Call `Landscape::submit_gi(&mut scene, &field, eye)` for a height field.
   Use `scene.gi_open_world = true` for scrolling terrain.
4. Set `scene.gi_secondary` to a second volume if needed. Set `scene.gi_sky`
   to linear sky colour. Custom materials can call `gi_sample(world, normal)`
   with a unit world normal. Use reflection probes for indirect specular.
