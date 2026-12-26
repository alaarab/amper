# Compare rendering paths

Use the [first scene](your-first-scene.md) for diffuse lighting, shadows and screen effects. Its custom shader does not sample PBR reflections.

Every preset copies depth from the opaque pass in frames in which something reads it, for example fog, ambient
occlusion, a ground decal or a material that names `scene_depth`. Existing materials can keep
their `SceneDepth` entries. The renderer skips those entries when building
pipelines. A separate `DepthNormals` pass can still supply surface normals.

1. Work in a disposable copy of the source tree. In `crates/amper_client/examples/lit_scene/main.rs`, replace the orbiting `let eye = ...;` with `let eye = Vec3::new(0.0, 4.6, 9.5);`. Leave the target and projection alone.
2. Set `cx.render.preset = Preset::High;` in the constructor. Add `cx.render.post.ao = amper_render::Ao::Off;` below it for the baseline. Change `Off` to `Gtao` for the second run. Leave other settings unchanged.
3. At the start of `LitScene::present`, add this temporary diagnostic. It counts calls after warmup. A present call measures submission, not display refresh. The browser build below enables console output through `load-profile`.

```rust,ignore
use std::sync::atomic::{AtomicUsize, Ordering};
static COUNT: AtomicUsize = AtomicUsize::new(0);
if let Some(tier) = cx.render.preset() {
    if cx.render.pipelines_warm() {
        let n = COUNT.fetch_add(1, Ordering::Relaxed) + 1;
        if matches!(n, 1 | 60 | 61 | 360) {
            let line = format!("present {n} {tier:?} {:?}", cx.size);
            #[cfg(target_arch = "wasm32")]
            web_sys::console::log_1(&line.into());
            #[cfg(not(target_arch = "wasm32"))]
            eprintln!("{line}");
        }
    }
}
```

4. Save a native reference with `cargo run -p amper_client --example lit_scene -- --screenshot frame.png`. Use a new name for each run. This records the fourth simulation step at 960 × 540.
5. Follow [Building for the browser](browser.md#build-and-serve-the-lit-scene) to install the target and matching wasm-bindgen. Run the commands below from the workspace root. Set `backend=webgl2` and `simd=()` for the second build. Stop the server before repeating.

```sh
backend=webgpu
simd=(--config .cargo/simd.toml)
out=.scratch/lit-$backend
cargo build --release --target wasm32-unknown-unknown -p amper_client --features "$backend,load-profile" --example lit_scene "${simd[@]}"
mkdir -p "$out"
wasm-bindgen --target web --out-dir "$out" "${CARGO_TARGET_DIR:-target}/wasm32-unknown-unknown/release/examples/lit_scene.wasm"
cp crates/amper_client/examples/lit_scene/index.html "$out/"
# Insert the following HTML before the module script in the copied page first.
timeout 300 python3 -m http.server 8000 --bind 127.0.0.1 --directory "$out"
```

6. In the copied index.html, before the module script, insert this capture gate. It lets the current animation callback finish and blocks subsequent app animation callbacks. Two unwrapped browser callbacks give the compositor time to paint. Use this only for stills.

```html
<style>
  #amper { width: 960px; height: 540px; border: none; }
</style>
<script>
  const nextPaint = window.requestAnimationFrame.bind(window)
  const log = console.log.bind(console)
  let frozen = false
  window.requestAnimationFrame = fn => nextPaint(t => { if (!frozen) fn(t) })
  console.log = (...args) => {
    log(...args)
    if (String(args[0]).startsWith("present 60 ")) {
      frozen = true
      nextPaint(() => nextPaint(() => log("capture ready")))
    }
  }
</script>
```

Set the viewport to 1200 × 800 and device scale to one **before** navigating to <http://localhost:8000>. Disable cache. Do not resize during the run. Read the effective preset from `present 60`. Require the logged size and canvas backing dimensions to be 960 × 540. After `capture ready`, use developer tools to capture the canvas node. Discard runs with a `present 61` message, missing markers or a different size. This freezes an animation-driven loop. It cannot prove GPU completion or capture an application driven by an independent timer. Reserve strict frame comparisons for instrumented GPU readback. Reload for each run.

7. Repeat steps 2–6 with `Preset::Medium` and `Preset::Mobile`. Record both the requested and effective presets. Check adapter support before interpreting a missing effect.

| Requested | WebGPU with storage | WebGL2 | Expected explicit GTAO request |
|---|---|---|---|
| High | High | Medium | GTAO on WebGPU, SSAO on GL |
| Medium | Medium | Medium | GTAO on WebGPU, SSAO on GL |
| Mobile | Mobile | Mobile | AO off on both |

8. Check stock materials separately on Linux or macOS. Both suites are compiled only on these platforms. Linux requests a fallback adapter, typically software Vulkan. Treat it as a software check. On macOS record the Metal device before claiming hardware coverage. Run `cargo test -p amper_render --test scene_pixels pbr_ -- --nocapture`. Expect five PBR tests. Inspect the packed-channel panel and the box probe tests for roughness mips, overlap and sky fade. For screen reflections run `cargo test -p amper_render --test screen_effects reflections_trace_across_fold_then_fall_back_to_probe_and_sky -- --nocapture`. Expect one reflection test. A zero-test run or skipped adapter does not count. These native tests do not verify browser pixels.

9. Run the same screen_effects command with the filter replaced by `depth_ssao_darkens_a_crease_and_leaves_planar_pixels_unchanged` and then `gtao_reuses_matching_history_and_rejects_disocclusion`. Expect one test each. Remove the capture gate. For a moving comparison restore the original orbit, record ten seconds, then jump the camera to the opposite side. Inspect shadow shimmer and stale pixels. Check reflection loss separately in the fold fixture.

10. Test exposure separately with the fixed eye and no capture gate. Set `cx.render.post.auto_exposure = Some(amper_render::AutoExposure { min_ev: -4.0, max_ev: 4.0, speed: 2.0 });` in the constructor. Replace the point light’s `intensity: 6.0,` with `intensity: if COUNT.load(Ordering::Relaxed) < 120 { 0.1 } else { 60.0 },`. Record 360 warm presents. Compare against a run with `auto_exposure = None`. On High and Medium the bright step should initially brighten the image, then lower the metered EV toward the new target over several frames. Track an unsaturated floor patch. Mobile ignores auto exposure, so expect the light step without adaptation. The meter responds to elapsed time. Match frame deltas before comparing curves.

For timing, disable profiling overhead for the final comparison by restoring the constant light and removing the diagnostic and `,load-profile` together. Capture a browser performance trace over 300 steady frames. Record p95 frame intervals separately from GPU timestamps. See `docs/rendering-paths.md` in the repository for the proposed budgets.
