# Check transparent instances and reflections

1. Register a model with an alpha-blended material. Put two placements in
   one `MultiMesh` cell. Submit the nearer one first.
2. Draw the same model once with `Scene::mesh`. Move the camera past the
   group. Each placement should stay in place as the blend order changes.
   Try a mesh offset from its pivot. Both paths sort by the transformed
   centre of each primitive.
   Supply the camera view matrix to sort meshes, alpha quads and GPU
   effects in the same world units. With only an orthographic projection,
   all three use projected depth.
3. Follow [Reflections](reflections.md) to set up a probe. Enable screen
   tracing. Put a glossy PBR tile next to a rough one. Give both tiles
   subsurface scattering and reflect a bright stripe across the join.
4. Choose High. Move the camera slowly so the join crosses a pixel.
   The glossy side should keep a sharp stripe. The rough side should show
   the blurred probe. Check the join again with scattering disabled.

High stores four roughness values per pixel in one RGBA8 texture during
screen tracing. That costs about 7.9 MiB at 1920 × 1080. Medium uses one
sample and keeps roughness in the opaque snapshot. Mobile skips the
extra texture. WebGL2 uses the environment path.

When High combines diffusion and screen tracing, scattering surfaces
store 64 roughness levels and 56 scattering strengths. Call
`renderer.ssr_texture_bytes()` after drawing to check the memory used by
the snapshot, receiver tags and depth pyramid.
