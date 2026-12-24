# Animated motion

1. Enable TAA and set the shutter angle to 180 degrees as in
   [Focus, motion and scaling](camera-effects.md).
2. Publish the joints before each frame. Submit the character with
   `Scene::skinned_at`. Use model-space joints for a shared pose with
   separate instance roots. World-space joints already include placement.
3. For a morph, blend the positions in bind space. Call
   `renderer.set_morph_vertices(device, model, mesh, primitive, &vertices)`
   before encoding. Check that it returns true. Keep vertex order, joint
   weights and topology fixed. Set bounds large enough for every pose.
   All draws of a model share its blend. For an instance with its own, call
   `renderer.copy_model(model, copy)` once with an unused ID, submit the
   instance as `copy` and morph that ID. Copies share buffers and textures, so
   each costs only the primitives you morph. Capture classes and other setup
   made for the first ID do not follow. Free a copy with
   `renderer.remove_model_copy(copy)`. This API takes
   packed vertices directly. The glTF importer rejects
   files containing morph targets.
4. Give each moving entity a stable ID. For example, call
   `scene.with_motion_id(42, |s| s.skinned(model, lod, rig, &look))`.
   Use the ID once per frame. Keep draws within each entity in order.
   An untagged draw is matched by where it stands, so a still one never blurs
   when others join, leave or change order. Untagged draws that move pair in
   order. They get no motion in a frame where the number of moving draws of
   their model changes, and one leaving as another joins looks like one jump.
   With `object_blur_only`, untagged draws never blur.
   Reset history on a cut with `renderer.reset_camera_history()`.
5. Swing an arm with the camera still. The arm should blur along its path
   while the chest stays sharp. WebGL2 uses FXAA and skips motion vectors.
