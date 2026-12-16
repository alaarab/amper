# Sculpt terrain in 3D

1. Open the desktop editor. Click **+** in Hierarchy and choose **Add Terrain**.
   Click Size to cycle through side lengths in metres. Size ranges from 16 to 256 m. Click Grid to choose the
   number of samples on each side, from 33 to 513. Click Create. For a 32 m side and a 65 × 65
   grid, each sample is half a metre apart.
2. If the project already has a `terrain.json`, choose Attach. One field is
   shared by the project. For custom tiles, follow [Paint a terrain](terrain.md).
   Keep the manifest next to `project.json`. Set `"periods": [2, 6]` to repeat
   the first tile every two metres and the second every six.
3. Select the terrain in the tree. Press S with the scene focused to save
   the node. Select another node to hide the terrain tools. Keep the terrain
   visible and unlocked to edit it.
4. Choose Raise and drag in the viewport. Hold still to build height.
   Power sets strength per dab at 20 dabs per second. Press [ or ] to change radius in samples.
   Gold marks the edge. Cyan marks where the falloff starts. Hold Shift
   to swap Raise and Lower or Cut and Fill. Hold Ctrl to smooth.
   Flatten uses the first height in the stroke.
5. Click a tile to paint its layer. Scroll over the tiles to find more.
   The sphere shows the colour under directional light. Shift paints the
   base layer. Cut opens holes and Fill closes them. Holes are binary.
6. Use the overview to find your position. Right is +X and down is +Z.
   Gold shows the selected layer. Scroll to zoom. Drag on the map to navigate
   without painting. In a compact dock, click Map or Tiles to switch views.
   Click Brush to return from the map. Pick a tile to return from the palette. F8 toggles assets. The mesh preview samples
   blended tile colours from the four strongest layers in each cell. A cyan rectangle marks the
   active area on large maps. High shows 96 × 96 full-resolution cells,
   Medium shows 64 × 64 and Mobile shows 32 × 32. Drag the map to move it.
   Load the terrain in your game to see the full material.
7. Click Undo or Redo to step through strokes. Changing modifiers can split
   a drag into strokes. Click Save to write terrain changes to the manifest.
   The source PNGs stay intact. After a viewport stroke or panel click, Z, Y and S run
   these commands. Press Escape to return shortcuts to the scene.
   Closing with edits leaves a local `terrain.amper-terrain-draft`.
   Reopen to recover if the source has not changed. Save to clear it.
   Undo caches eight recent strokes. Older or oversized strokes replay
   the manifest.
8. For larger worlds, call `Landscape::register_region` with the same
   arguments as `register` and a final pair of chunk ranges such as
   `[2..6, 0..4]`. Only those meshes are built. Textures and the CPU
   height field still cover the whole map. Rebuild to change regions.
9. Call `field.walkable_cells([2, 0], 0.5)` for a 32 by 32 grid in chunk
   (2, 0). Each true cell rises at most half a metre per metre on both
   triangles. Holes are blocked. Recompute after each sculpt or cut.
   Supply this mask to your grid pathfinder.
