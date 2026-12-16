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
   Use a separate model ID for each independent blend. This API takes
   packed vertices directly. The glTF importer rejects
   files containing morph targets.
4. Give each moving entity a stable ID. For example, call
   `scene.with_motion_id(42, |s| s.skinned(model, lod, rig, &look))`.
   Use the ID once per frame. Keep draws within each entity in order.
   Untagged draws use their submission slot. Reset history on a cut or
   when reordering untagged draws with `renderer.reset_camera_history()`.
5. Swing an arm with the camera still. The arm should blur along its path
   while the chest stays sharp. WebGL2 uses FXAA and skips motion vectors.
