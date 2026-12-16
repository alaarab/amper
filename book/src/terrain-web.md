# Project footprints onto browser terrain

1. Install the [browser build tools](browser.md). From the repository root, build the valley for both backends.

   ```sh
   bash scripts/web terrain_web .scratch/valley
   python3 -m http.server 8000 --bind 127.0.0.1 --directory .scratch/valley
   ```

2. Open [automatic selection](http://localhost:8000/) and [WebGL2](http://localhost:8000/?amper-backend=webgl2).
   Look for the trail of footprints on the valley floor.
   Check the browser console for the adapter backend, visible chunk count and terrain bytes.
   This counts terrain geometry and maps. The decal atlas and render targets are separate.
3. Append `#medium` or `#low` to the address and reload. The default is High.
   Low uses the shortest detail range. Click the canvas eight times to back away from the valley.
   Each click moves the camera five metres. The console lists visible chunks from fine to coarse.
   Reload to restart.
   Both builds use one RGBA splat map for sand, fern, rock and snow.
   On steep slopes WebGPU can project color from multiple directions. Both paths sample
   blend height from above so the same layer wins. WebGL2 and Low support four layers.
   High and Medium on WebGPU can use eight layers.
4. Move a footprint pair by editing `scene.decal` in `crates/amper_render/examples/terrain_web/main.rs`.
   Its local Z axis points up. Increase the third half-size to cover taller slopes.
   The stylized shader uses decal color and emission. WebGL2 keeps eight visible projectors.
   Higher order wins, then later submissions win ties. Each screen tile holds up to 39 candidates
   on backends with a larger budget. Choose a shallow projection box when other surfaces are nearby.
5. Run `cargo test -p amper_render --lib terrain::` to check the skirts and shader translation
   to GLSL ES 3.0. The two builds in step 1 also work as a compile check without a browser.

## Compare the two renderers

1. Leave the server running. In a second terminal install Playwright Core with
   `npm install --prefix .scratch playwright-core`. Install NumPy and Pillow in your Python environment.
2. Set `AMPER_CHROME` to a Chromium executable with SwiftShader. Capture each path and compare.

   ```sh
   export NODE_PATH="$PWD/.scratch/node_modules"
   example=crates/amper_render/examples/terrain_web
   timeout 180 node "$example/capture.cjs" webgpu
   timeout 180 node "$example/capture.cjs" webgl2
   python3 "$example/compare.py"
   ```

3. Inspect the nine frame pairs in `.scratch`. The test averages eight-pixel squares to
   allow fine texture differences. The mean largest channel difference must stay below
   3 on a 0–255 scale. Fewer than 2% of squares can differ by more than 12.
