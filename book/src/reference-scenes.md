# Run the reference scenes

1. From the repository root run `cargo run --release -p amper_client --example reference -- materials`.
   Watch the sun cross each sphere and the matching cloth.
   On small browser windows, match each swatch to the grid below the canvas. To edit a finish, run
   `cargo run -p amper_tools --bin amper -- editor examples/editor/project.json studio.json`.
   Open **finishes** in the file dock. Choose the chrome thumbnail, raise
   roughness to 0.6, save and rebuild the example. Check that the highlight
   broadens. Restore the original value of 0.075 before comparing runs. The viewer embeds the same material files and maps.
   Keep the existing map paths or register new ones in the example’s `models.rs` before rebuilding.

   ![Twenty finishes on spheres and pleated swatches](reference-materials.jpg)

2. Replace `materials` with `gallery`. Watch the reflections on the floor,
   the shadows at the column bases and the light coming through the door.

   ![Lamps and blue cloth under the gallery arches](reference-gallery.jpg)

3. Try `valley`. Follow the river past the lanterns. Ten terrain strips
   stream through a fixed set of slots. The camera crosses their LOD boundaries.
   Look for sparks above the lamps on both banks.
   The scene submits 100 lights and the renderer keeps the brightest within its budget.

   ![River and lanterns between forested slopes](reference-valley.jpg)

## Compare runs

1. Create `.scratch` and run the following command. Keep the frame count,
   preset and hardware the same between revisions. Use `low` (Mobile),
   `medium` or `high`. Omit both `--frames` and `--json` for just a screenshot.

   ```sh
   mkdir -p .scratch
   export AMPER_REFERENCE_REV="$(git describe --always --dirty --abbrev=12)"
   cargo run --release -p amper_client --example reference -- gallery \
     --preset high --frames 960 --json .scratch/gallery.json \
     --screenshot .scratch/gallery.png
   ```

2. Open the JSON. Native runs warm up for 24 frames at 1920 × 1080,
   save the optional PNG and sample a 16-second camera path. Simulation advances
   by 1/60 second per sample. Use 960 frames to match the camera clock. A shorter
   run covers the same path with less particle simulation. In the valley that path
   covers the first 192 metres of the 384-metre interactive flight. Each frame includes
   CPU work and waiting for the GPU. Compare p50, p95 and p99 in milliseconds,
   mean and maximum draws, and final allocator bytes. A null memory reading
   means the backend cannot report it. The revision comes from the build environment.
   Refresh it after changing commits. To isolate indirect light, repeat the gallery
   capture with `--no-gi` and a different output filename. Compare the front
   column base and the wall near the curtain. With probes enabled (left),
   reflected light lifts the shadows. Direct lights, shadows and floor
   reflections stay enabled in both High captures.

   ![Gallery detail with diffuse probes on at left and off at right](reference-bounce.jpg)

3. Follow [Launch a browser build](web-launcher.md) with
   `bash scripts/web reference .scratch/site`. Serve it with
   `python3 -m http.server 8000 --bind 127.0.0.1 --directory .scratch/site`.
   Visit [the valley benchmark](http://localhost:8000/?scene=valley&preset=high&frames=960).
   Choose **Save JSON** when it finishes. Browser timings measure redraw intervals
   including display pacing. Check the canvas size, requested and effective presets,
   fallback reasons and available adapter details. WebGPU identifies the launcher's
   probe adapter, which the browser may anonymize. The build script reads the Git
   revision automatically unless you set `AMPER_REFERENCE_REV`.
   Keep these display-paced results separate from native GPU waits. Compare browser runs at the same window size and zoom.
4. Append `&amper-backend=webgl2` to force GL. Inspect
   `window.amper.capabilities` for reductions. GL uses CPU particles,
   base PBR and sky reflections. It skips local shadows, real-time GI and
   screen-space reflections. Volumetric fog and screen diffusion need High.
   Glass and water use alpha blending on every tier.
