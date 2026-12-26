# Preview a separate static world

1. Call `RenderSetup::build_static_world` once for each layout. Keep the
   returned IDs. The layouts can use the same model at different positions.
2. Create a render target for each preview. Reuse it across frames.
3. Call `Scene::set_world` on each preview scene with its own ID. Set the
   main scene's world separately.
4. Pass the previews to `Renderer::encode_with_targets` with the main view.
   Submit once. Each target keeps its own static transforms.
5. To check the result, place a cube on the left in one layout and on the
   right in another. Use the same camera for both. Swap the IDs next frame
   and check that the cubes trade places.

The main view reuses its static instance buffer across texture streaming,
morph poses and uploads of unrelated models. Replacing a model the layout
uses refreshes its bounds and draws.

After `Scene::set_world`, use `Scene::set_world_look` with a placement's
index to change its look for one frame. The renderer batches these overrides
separately so the other placements can still share a draw.

A layout can mix mirrored and ordinary copies of a model freely. Copies of
one winding share draws. Copies at one point keep the order of the layout.
Where others partly overlap at exactly the same depth, do not count on which
one shows. Move one of them a little instead.
