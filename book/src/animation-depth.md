# Plant feet and switch to physics

1. Run `cargo run -p amper_anim --example uneven`. This headless example prints
   the knee angle as a biped crosses steps. After four seconds it prints the
   pelvis height during a fall and recovery. Open `crates/amper_anim/examples/uneven.rs`
   to change the stride, step heights or transition time.
2. Set `"root_motion": true` on a locomotion state. Author travel and yaw on
   bone zero. The engine removes that travel from the sampled pose. After each
   update, call `anim.rig(id).apply_root_motion(layer)` once. Copy the returned
   transform to the entity. For collision-controlled movement, read
   `anim.layer_view(id, layer).unwrap().local_root_motion()`, call `delta.apply(&mut root)`,
   resolve collisions and pass the result to `set_root`. The local delta follows each turn
   across loop boundaries, including in reverse. Use `root_motion()` for the
   original authored-axis measurements. A seek gives zero. Applying a layer
   twice in one update returns `None` on the second call.
3. Store one `amper_anim::modifiers::Modifiers` workspace per worker. Resolve
   bone names once with `Skeleton::find`. In `PoseHooks::edit_pose`, start a
   pass on the blended sample. Use world-space targets and a rigid root.

   ```rust,ignore
   let skeleton = edit.skeleton;
   let root = edit.root.into();
   let mut pass = self.work.begin(skeleton, edit.pose_mut(), root);
   pass.look_at(self.head, Vec3::Z, self.target, 0.7, 0.8);
   pass.solve(&self.arm, self.grip, Solver::Fabrik, 12, 1.0);
   ```

4. List each bone from base through tip. Use `Solver::TwoBone(Vec3::Z)` for
   three bones whose elbow or knee should bend toward world +Z. Try
   `Solver::Ccd` for a longer chain. The iteration budget stops at 64.
   The return value is the remaining distance in metres. Zero weight leaves
   the pose unchanged. An invalid chain or a segment at most 0.1 mm long returns `None`.
   Straight chains get a small initial bend for targets inside their reach.
   Iteration stops within 0.1 mm or at the budget.
5. Keep the default `physics` feature on. Step `amper_physics::World` or call `sync_queries` after placing terrain.
   Call `pass.plant` with a query filter that excludes the character.
   Set `range` to the distance to check above and below the ankle and
   `sole` to its height over the floor. The foot's local +Y follows the
   normal. Fade weight toward zero during swing. A miss leaves the leg alone.
   Disable the graph's terrain placement on legs you control yourself.
6. Use the rig's spring preset for secondary motion after foot placement.
   For manual ordering, deserialize a `SpringPreset`, bind it once, and
   call `pass.springs` with the bound chain, acceleration in local axes,
   elapsed seconds and influence. Zero influence pauses the spring state.
   Set the preset's bend cap in degrees. Start a new modifier pass after editing a pose externally.
7. Call `Ragdoll::spawn` at the transition. Use a rigid root and a unit-scale
   skeleton without helper bones. Each bone gets a dynamic body with a capsule
   toward the longest child or a ball for short bones. Each foot (`foot_l`,
   `LeftFoot`, `ankle_r`) identifies a leg. Name its knee explicitly, for
   example `front_knee_l`, on rigs with more than two legs or extra joints
   such as hocks. On a plain two-bone leg the foot's parent is the knee.
   The toes show which way the knee bends. Without toes, the pose at the
   start of the fall must show a clear bend. Unclear knees keep the same
   limits as other joints, about 90 degrees in each direction. Limits always
   allow the starting pose. Bones that overlap at the start ignore each other,
   while bones that just touch can still collide. Inspect the handles through
   `bodies()` to set initial velocity. Step the world at its fixed tick.
   Call `blend` on a fresh animation pose each frame. Ramp weight from zero
   to one for a fall. For recovery, align the animation root to the pelvis,
   ramp back to zero and call `remove`. Avoid later procedural edits on
   simulated bones.

## Map a humanoid

1. Open `amper editor runner.glb runner.graph.json` with a skinned model and
   a clip. Choose **Bone map** beside the preview.
2. Select a canonical slot, then a rig bone. Scroll each column separately.
   Clear a slot before reusing its bone. **Auto map** restores name and
   hierarchy matching. **Undo** steps back through the draft.
3. Hover a row to read its full name. Choose **Save**. Fix missing required
   slots or hierarchy errors. If the saved file no longer matches the rig,
   the panel opens an automatic draft with a warning. Saving replaces the
   old profile. Reopen the model if the file changed externally.
   The editor writes `runner.bones.json` beside the model. Repeat for the
   target and pass the files as `--source-profile` and `--target-profile`
   when [retargeting clips](retarget.md).

## Check distant characters

1. Reimport a skinned mesh without authored levels. Automatic levels reuse
   the same vertex data and palette. The importer locks triangles across
   changes of bone or steep changes of weight. Smooth regions use weight gradients in the error estimate.
2. Check the LOD debug view while moving away. Test extreme poses too.
   The error estimate uses the bind pose. Supply authored levels when the
   deformation needs tighter control.
