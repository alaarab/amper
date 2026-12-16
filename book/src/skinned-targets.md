# Switch a skinned preview between views

1. Create one render target. Add the skinned model to a preview scene with
   `Scene::skinned_at`. Keep its rig ID.
2. Call `PaletteArena::begin_frame`. Write the current joint transforms
   through `rig_mut` with that ID.
3. For a batch, put the arena in the main frame. Pass the preview as a
   `TargetBatchItem` to `Renderer::encode_with_targets`. Submit the commands.
4. For a standalone frame, update the pose. Put the arena in a
   `TargetFrame` and call `Renderer::encode_target` with the same target.
   Submit again.
5. Move a joint and repeat steps 2 and 3. Check that the preview follows
   the new pose even if you changed the baked lighting in step 4.

A batch shares the main palette. A standalone preview keeps its own GPU
palette after first use. Keep previews batched when they share a pose to
avoid extra uploads.
