# Reference studies

A stepped wall of twenty paired finish samples, a processional hall cut by
concentric brass arches, and a winding chain of lights between forested banks.
Compare the silhouettes and highlight separation across quality settings. Frame at 1920 × 1080. Aim for 200 px
samples, 5 m bays and a 400 m valley. Keep reusable meshes under 10k triangles.

## Rebuild from the repository root

1. Run `python3 examples/editor/finishes/build.py` with NumPy installed.
   Back up edited materials first. The generator overwrites the sample finishes.
   Add new texture paths to the resolver in `models.rs` before rebuilding the viewer.
2. Run `mkdir -p .scratch` and
   `blender -b -t 2 --python-exit-code 1 -P crates/amper_client/examples/reference/build.py`.
   Inspect `.scratch/forms.png`. Meshes contain a little-endian u32 vertex count,
   twelve f32 values per vertex (position, normal, tangent with sign, UV)
   and triangle indices as u16.
3. Follow [the benchmark tutorial](../../../../book/src/reference-scenes.md).
