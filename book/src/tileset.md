# Edit a TileSet

1. Make the [two-tile map](tilemaps.md). Open it and click TileSet below the viewport. Click a region on the atlas. The cyan outline marks your selection. Zoom with the wheel and pan with the middle button. Click + Tile and then unused pixels to create a cell-sized region.
2. Click three or more points around the enlarged tile. Work around the edge in order. Click Finish shape to close a convex polygon. Use Remove to back up one point or remove the last shape. If validation fails, correct the remaining points and try again.
3. Click Collision to switch to Terrain bits. If the map has no terrain, select the base tile and click New terrain. Select another tile. Click the sides or corners it connects to. Cyan marks a connection. Each mask needs a separate tile. If an intermediate mask is taken, keep clicking until the combination is free.
4. Click the mode to cycle through Sides, Corners and Connect. Sides makes an orthogonal path. Corners checks diagonals. Connect checks both. Hex maps use six sides. Click the terrain name to change sets. Return to TileMap. Click Terrain: Connect to switch to Path. Path links consecutive cells. Start at an existing endpoint to extend a path. Side-by-side paths stay separate after saving or erasing. Connect joins neighboring cells painted with Connect. Paint over a path with Connect to replace its explicit links.
5. Click Data. Replace the JSON object with `{"cost":2}` and press Enter. Escape cancels the edit.
6. Click Frames + and choose a region from the same atlas. Include the first frame too. Use the time buttons to adjust the last frame by 10 milliseconds. Remove last deletes it.
7. Change Weight to store the tile's probability. Return to TileMap. Turn Random on to sample all tiles by weight for Paint, Line, Rect and Bucket. Zero excludes a tile. With Random off you place the selected tile.
8. Press Z to undo or Y to redo. Click Save to write the map. Click TileMap to return to the palette.

## Work in the 2D viewport

1. Open a project with `tilemap.json` beside the manifest. Click a layer in the inspector. Use the wheel to zoom at the pointer. Hold the middle mouse button to pan.
2. Click Select. Click a painted tile to pick its layer. Drag the blue handle to move it, green to rotate it or red to scale it. Escape cancels a drag.
3. Choose Paint to resume painting. Drag with the right mouse button to erase. Click 3D to return to the 3D scene. Click 2D to resume.
4. For a native 2D scene, save `{"nodes":[{"name":"Marker","transform":{"position":[32,16]}}]}` as `scenes/level.json`. Open it with `amper editor project.json level.json`. Select Marker in the hierarchy. Move the handle and click the viewport before pressing S. Children keep their local transforms. Center frames the selected node. Reopen a native scene to reload it.
5. Use atlas 0 for scene sprites. Without a tilemap, put the sprite sheet beside the scene with the same base name, such as `level.png`.

## Try two separate roads

1. Set the terrain mode to Sides and switch Connect to Path in the palette.
2. Drag from cell (0, 0) to (4, 0). Release and repeat one row lower. Erase the middle of the first road. The second road stays straight.
3. Copy both rows and stamp them elsewhere. The clipboard keeps path links. Copy and Rect accept up to 65,536 cells.
4. Choose Corners and drag diagonally for tiles that match only at their corners. Use Connect as the matching mode to check both sides and corners.
