# Feature tour

Run `cargo run -p amper_client --example feature_tour` from the workspace root.
Watch the robot step off the raised disc and follow the orb with its eyes.
The orb cycles through five impact presets. Watch the robot pause on heavier hits while the orb keeps moving.

## Where to look

Open `crates/amper_client/examples/feature_tour/`. The frame hooks are in `main.rs`.

| Feature | Code to copy |
| --- | --- |
| 2D blend and root motion | `motion.json` nests speed blends under direction. `robot.rs` builds the skeleton and three clips. `present` applies the previous frame’s `root_motion().translation` once. |
| Foot IK and look-at | The graph enables terrain and defines the look chain. `ground_height` samples the step under each foot. `present` aims at the orb’s centre. |
| Rim, Fresnel and outline | `Tour::new` combines `set_character_shading` with the stock fragment shader and a three-pixel `with_screen_outline` pass. |
| Shadows and grain | `Tour::new` registers the shadow and sets film grain. `present` places two `ground_shadow` discs and fades the orb’s as it rises. |
| Impact | `Tour::impact` selects one of five [impact presets](feel.md). `impact.json` defines the sparks and the softer ring. Call `prepare_meshes` after loading recipes. |
| HUD | `hud.json` styles the title with glow and gradient, pops the count and shakes and drains the bar. `ui` updates the bindings. `present` puts the same charge in a world bar. |
| Sound and transition | `ui` pushes and pops `toast.json`. The impact preset plays the bank cue registered in `Tour::new`. Click the canvas to enable browser audio. |

## Try it

- Append `-- --capture` to the run command to save patrol, impact and drain PNGs under
  `~/Pictures/amper/feature-tour/` with one GPU client. Run the GPU smoke test with
  `cargo test -p amper_client --example feature_tour`.
- For native debug [hot reload](hot-reload.md), append `--features dev -- --watch`.
  The `motion` helper calls `cx.watch_assets` and loads the graph from disk.
  Change `half_life` to `0.5` and save to slow the head turn. Edit `kick` in
  `feel.json` to change the shake on the next matching landing.
- For WebGPU, follow [Building for the browser](browser.md) with `feature_tour` in
  place of `lit_scene`, including the example’s own `index.html`.
