# Preview a MultiMesh

1. Register a rigid model with an opaque material in your render setup.
2. Build a `MultiMesh` from its placements. Wrap it in an `Arc` and keep it
   across frames. Include any wind displacement in the bounds.
3. Call `group.submit(&mut preview, model, [0.0, 0.01, 0.03], None)` on the
   preview scene. Replace the example errors with your model's LOD errors.
4. Create a render target. Set its camera to face the group. Pass the scene
   and camera to `Renderer::encode_target`.
5. For several previews, pass one `TargetBatchItem` per target to
   `Renderer::encode_with_targets`. Submit the group to the main scene too
   if it should appear there.

The main view checks draw distance against the closest point of each
padded cell. Cells beyond that distance can still cast shadows.
On Mobile the distance is 60 m for perspective cameras. An orthographic
camera has none unless the game sets `RenderSetup::draw_distance`.

Each camera selects visible cells at its own target size. All presets use
the same opaque path, including WebGL2. Previews skip shadows and blended
passes. For a quick check, move one preview camera away from the group.
The other preview and the main view should stay unchanged.
