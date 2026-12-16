# Edit 2D transforms and collision shapes

1. Run `amper editor examples/editor/project.json physics2d.json`.
2. Select Ball in the scene tree. Check its name above Transform.
3. Click Position X. Type `-32` and press Enter. Press Escape to cancel an edit instead.
4. Click Simulate to watch the ball fall. Click Reset or press Escape to return to the starting pose. Painting pauses during preview. A map beside the project supplies tile collisions.
5. Select Landing. Use the One-way checkbox to change which side stops the ball.
6. Press Z to undo or Y to redo. Press S to save.

Sprites and tile layers use the same transform fields. Rotation is in degrees.
Physics bodies need unit scale. Use the shape handles to resize their colliders.

## Work in the XY canvas

1. Open a Scene2D JSON file. Put its PNG atlas beside it with the same base name.
   Each sprite uses a region in pixels. To flip a 16-pixel frame horizontally, change `[[0,0],[16,16]]` to `[[16,0],[-16,16]]`.
   Press K over the canvas to freeze or resume the preview. Press L to inspect the first frame. The editor also loads the project's `tilemap.json`.
2. Click a sprite or collider outline. Drag the blue center to move it.
   Drag the green handle to rotate it. Drag with the middle button to pan.
   Roll the wheel over the canvas to zoom around the pointer.
3. With the pointer over the canvas, press G to cycle through free, pixel and grid movement.
   Grid spacing follows the tile size. Press J for 5, 15, 45 or 90 degree steps, then free rotation.
4. Drag from the left ruler for a vertical guide or from the top ruler for a horizontal one.
   Enable pixel or grid snapping to align the center to a nearby guide.
   Drag its cyan ruler tick to move it. Release outside to remove it. Press H to clear all guides.
   Scenes with nodes save guides under `editor_guides`. Standalone maps keep them for the session.
5. Select Add physics in the inspector. Click Shape to cycle through the six shapes.
   Press C over the canvas to hide or show colliders. Drag orange handles to change rectangle extents, circle radius, capsule radius or height,
   segment ends or polygon vertices.
6. For a convex shape, point outside the hull and press I. Keep all vertices on the hull.
   For a concave shape, press I near an edge to split it. Press U over a vertex to remove it.
   Joined edges move together. Invalid shapes keep their last valid dimensions.
7. Press Z to undo, Y to redo and S to save. Reopen the file to check the result.

To make a tile layer scroll at half speed horizontally, add `"scroll": [0.5, 1.0]`
to that layer in `tilemap.json`. Leave it out for normal movement.

Parallax affects drawing only. Disable collision on decorative backgrounds.
Grid snap marks cell centers with dots. Move at least two pixels to start dragging.

For a looping four-frame strip, add this field to a node beside its transform.

```json
"animation": {
  "sprite": {
    "region": [[0,0],[16,16]], "size": [16,16], "pivot": [0.5,0.5],
    "tint": [1,1,1,1], "normals": false
  },
  "columns": 4, "frames": 4, "fps": 8, "looping": true
}
```
