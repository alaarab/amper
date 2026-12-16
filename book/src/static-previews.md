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
