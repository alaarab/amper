# Paint a tilemap

1. Put a color PNG called `floor.png` beside your project file. Use two 16 by 16 tiles side by side.
2. Save this as `tilemap.json` in the same folder.

```json
{
  "set": {
    "grid": "Square",
    "size": [16, 16],
    "atlases": {"0": "floor.png"},
    "tiles": {
      "0": {"atlas": 0, "region": [0, 0, 16, 16], "data": {"cost": 1}},
      "1": {"atlas": 0, "region": [16, 0, 16, 16],
            "collision": [[[-8,-8],[8,-8],[8,8],[-8,8]]]}
    },
    "terrains": {}
  },
  "layers": [{"name": "Ground", "chunks": [[0, 0, 0]]}]
}
```

3. Open the project in the editor. Choose a tile in the bottom dock. Drag Paint, Line or Rect in the main 2D viewport. Right-drag to erase. Bucket fills a connected region. Enclose empty cells first. Pick samples a cell. Erase clears cells.
4. Drag Copy over a group. Click to stamp it elsewhere. Save keeps the clipboard with the map. Use Z and Y to undo and redo with the dock focused. Press S to save. Press R to reload a clean map. Escape cancels a drag. Use the arrows to pan and the wheel to zoom. Scroll over the palette to change pages.
5. Add another layer to the file before opening the editor. Layer cycles through the list. Each cell record holds x, y and tile ID. Coordinates can be negative. Use `Isometric` for diamonds or `Hex` for pointy axial hexagons. Use transparent corners in the art.
6. To animate a tile, add `"animation": [{"region":[0,0,16,16],"ms":120},{"region":[16,0,16,16],"ms":120}]` inside its definition. Regions give left, top, width and height in pixels.
7. For roads, set `terrains` to `{"Road":{"fallback":0,"variants":{"5":1}}}`. Select Terrain and paint three cells across. The middle uses tile 1. Each connected side adds a bit, starting at 1 on the right and doubling clockwise. Square and diamond maps use four sides. Hex maps use six. Give each terrain its own tile IDs. Click Terrain again to cycle sets. Open [TileSet](tileset.md) to edit the shapes and connections.
8. Load the JSON as `amper_2d::tilemap::TileMap`. Clear a reusable vector and call `map.render(camera, viewport, elapsed_ms, &mut quads)` each frame. Each quad maps a centered unit square into viewport pixels. The layer node controls its transform and draw order.
9. Call `world.attach_tiles(layer, &map.set, [0,0], [32,32], 16.0)` on an `amper_physics::dim2::World` for the first chunk at 16 pixels per metre. Collision vertices are relative to the cell center. Use separate convex polygons for complex shapes. Remove the returned body before rebuilding or unloading that chunk.

For the shared WebGPU canvas, call `map.draw(&mut canvas, elapsed_ms, &origins, &mut quads)` instead of calling `render` yourself. Supply a `BTreeMap` from atlas IDs to pixel offsets in your packed texture. For one texture use ID 0 and `Vec2::ZERO`. Tiles of an atlas without an origin are not drawn. The engine logs each such ID once, and `canvas.missing_atlases()` lists them. High uses the exact animation time. Medium updates at 20 Hz. Pick Low on WebGL2 to hold the first frame.

Call `map.validate()` after deserializing. Give each terrain distinct IDs. For corner variants on square and diamond grids, add 16 for the lower right, 32 for the lower left, 64 for the upper left and 128 for the upper right. A missing corner combination falls back to the side mask. Terrain and Erase update neighbors. The other tools preserve the exact tile you select. Bucket stops at 65,536 cells. Click Stamp again to cycle saved patterns.

Set `disable_collision` on a layer to skip its shapes. A tile can specify `"groups": [1, 3]` for membership and filter bits, `"material": [0.5, 0.1]` for friction and restitution, or `"one_way": true` for platforms. To make only some polygons one-way, list their indices in `collision`: `"one_way_polygons": [0]`.

For art that extends above its cell, give the tile a `visual_size` in pixels and a signed `visual_offset` from its center. A 16 by 32 tree on a 16 by 16 grid uses `[16,32]` and `[0,-8]`. Collision stays relative to the cell. At distant zoom, tiles smaller than one pixel that share the same screen pixel use the tile whose center is nearest the center of that pixel. The first in chunk order wins a tie. This applies to square grids without rotation or skew whose tiles have no `visual_size` or `visual_offset`. All other maps draw every visible tile at any zoom. The shared projection tables use 24 KiB. Draw memory grows with the number of visible tiles.

For a shoreline, define a second terrain called `Water`. Add `"transitions": [{"tile": 7, "peers": {"0": "Water"}}]` to the land terrain. Give tile 7 a shore on its right. Peer indices start at zero and follow mask order. Use an empty string for an empty cell. The first matching transition takes priority over the mask.

## Edit a live collision layer

1. Create one `amper_physics::dim2::TileCollisions::new(&mut layer, &set, 16.)` for the layer. Use the same physics world for its lifetime.
2. Call `live.load(&mut world, [0, 0])?` for each initial chunk. Chunk coordinates count groups of 32 cells.
3. Call `live.paint(&mut world, [31, 0], Some(1))?` or pass `None` to erase. The edit rebuilds loaded chunks including any retiled neighbors. Draw from `live.layer()`. Unload each chunk with `live.unload(&mut world, chunk)` before dropping the handle.

## Paint from the keyboard

1. Press F4 to cycle docks. In the tilemap dock, press P to cycle tiles and T to cycle tools.
2. Move the center cell with the arrows. Press Enter to apply the tool there. For Line, Rect and Copy, press Enter at each end. Escape cancels the selection. Press V to cycle terrain or stamp variants. Use Z and Y for undo and redo. Press S to save.
3. Keep rectangles and copied patterns within 65,536 cells.
