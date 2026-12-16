# Blend two glTF animations

1. From the checkout, run `cargo run -p amper_client --example skinned_character`.
   Watch the robot raise its arm, wave and lower it. The sequence repeats every eight seconds.

2. Open `crates/amper_client/examples/skinned_character/main.rs`. In `imported`,
   `include_bytes!` embeds `robot.glb`, a binary glTF file. The mesh, skin and both
   clips travel together. The resolver reports an error if a replacement file
   asks for an external buffer or image.

3. Open `motion.json` beside the model. The base layer loops a single state.
   Its `blend1d` points give `idle` full weight at zero and `wave` full weight
   at one. To use your own model, change the two names to match its clips.

4. Follow `SkinnedCharacter::new`. Register the model once with
   `register_skinned_model`. Bind the graph to that same model with `add_rig`.
   Check `binding_error` before drawing. A typo in a clip name will surface here.

5. In `present`, follow `wave_weight` through `set_param` to the rig.
   Pass that rig to `scene.skinned`. The mesh and shadow passes now use
   the same pose. Try returning `0.5` from `wave_weight` to hold an equal mix
   while both clips keep playing.

6. Compare three poses at the same point in each two-second clip.
   Restore the original weight function first. These commands need a graphics adapter.

   ```sh
   mkdir -p .scratch
   cargo run -p amper_client --example skinned_character -- --at 1 --screenshot .scratch/blend.png
   cargo run -p amper_client --example skinned_character -- --at 3 --screenshot .scratch/wave.png
   cargo run -p amper_client --example skinned_character -- --at 7 --screenshot .scratch/idle.png
   ```

To build a model from shapes instead, follow [Animated characters](animated-characters.md).
