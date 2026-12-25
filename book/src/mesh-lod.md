# Automatic mesh detail

1. Import a glTF model with a rigid mesh. Use at least 64 triangles per
   primitive. Leave off the `_LOD0` and `_LOD1` suffixes. Authored levels
   take priority for the whole model. Skinned meshes keep their authored
   geometry because animation can change the error.
2. Repack the asset. The importer locks open borders and considers normals,
   texture coordinates and the first vertex colour set. It tries four
   successive triangle budgets,
   starting at half the original count. A primitive can keep full detail
   when simplification would lose too much shape. Each generated level
   shares the vertex buffer. Together the extra indices take at most as
   much GPU memory as the original indices. Packs and CPU models store
   the generated indices as 32-bit values even with a 16-bit base.
3. Draw with `scene.mesh` as usual. Set `scene.set_debug_view(DebugView::Lod)`
   or open the web build with `?view=lod`. Move away from the model.
   Green means level 0, blue 1, yellow 2, orange 3 and purple 4 or higher.
   Switch back with `DebugView::Off`.
4. Zoom in and out. Both WebGPU and WebGL2 use the CPU to project each
   primitive's local error into render pixels. High allows 1 pixel, Medium
   1.5 and Mobile 2. Detail drops below 80% of the budget and returns above
   the full budget. Keep instance submission order stable so the main
   camera can reuse its last choice. Preview cameras choose independently
   without history. Shadow draws and motion vectors use the camera's
   level. Changing detail keeps the object's motion history.
5. Inspect `model.lods.get(&(0, 0))` for the first mesh's first primitive.
   Each entry has an error in local units and an index list. Divide its
   length by three to count triangles. Clear `model.lods` before upload to
   compare against full detail or before replacing geometry.
   When splitting authored levels with `write_zpak_lod`, use the original mesh
   ordinals in `model.lods`. Each pack renumbers the entries with its meshes.
