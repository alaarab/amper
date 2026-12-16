# Bake probes for Mobile and WebGL2

1. Open a scene with a [GI volume](realtime-gi.md) in a compute-capable
   editor preview. Place the camera in the room. Choose **High**, set a
   positive **Update budget** and wait for the light to settle.
2. Turn on **Bake probes** on the primary volume. The editor updates
   every probe and saves a numbered file such as `studio-1.gi.json` in
   the first project asset folder. Toggle off and on to save a new version.
   Choose the file for the room you want to ship.
3. Load the file once and assign it to the scene. The bake survives
   `scene.clear()`. Set it to `None` when leaving the room.

```rust
let bake = amper_render::gi::Bake::from_json(include_str!("studio-1.gi.json"))?;
scene.gi_bake = Some(bake.into());
```

4. Run the Mobile preset or a WebGL2 build. Both sample the saved grid
   without compute. The snapshot covers the primary grid at the camera
   position used for baking. It does not scroll or relight. Bake again
   after moving a wall or changing a light. Avoid adding the same indirect
   light through lightmaps.

## Check a browser build

1. From the workspace root, create `.scratch/web`. Set `AMPER_GI_CAPTURE`
   to the absolute path of `.scratch`. Run `cargo test -p amper_render
   --lib gi::tests::gameplay` on a Vulkan or Metal machine.
2. Run `cargo build -p amper_render --example gi_web --features webgl2
   --target wasm32-unknown-unknown`. Use the matching wasm-bindgen CLI
   with `--target web --out-dir .scratch/web` on the resulting `gi_web.wasm`.
3. Install Playwright Core for Node. Set `AMPER_CHROME` to Chromium.
   Run `node crates/amper_render/examples/gi_web/capture.cjs`. The test
   subtracts direct lighting on each platform and checks the mean error
   of the remaining RGB values against five levels out of 255.
