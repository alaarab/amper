# Stream in a browser

1. Install the [browser build tools](browser.md). Generate a 4096 metre square
   world from the repository root. Pick a fresh directory for each export.

   ```sh
   bash scripts/web stream_web .scratch/site
   python3 -m http.server 8000 --bind 127.0.0.1 --directory .scratch/site
   ```

2. Open [automatic selection](http://localhost:8000/) or [forced WebGL2](http://localhost:8000/?amper-backend=webgl2).
   Click when prompted to travel east at eight metres per frame.
   Each of the eight legs covers 448 metres.
   Append `#medium` or `#low` and reload to reduce detail from high.
   WebGL2 always uses the shorter fine mesh range.
3. For your own world, replace the desktop open call in
   [Stream a large terrain](terrain-stream.md) with
   `Stream::fetch("./world", 49 * PAGE_BYTES, 0.7).await?`.
   Fetch is read only. Keep calling update and draw on animation frames.
   A jump or a lost connection can show incomplete ground while regions
   load. The sample keeps drawing during retries and allows a minute per stop.
   Set `cache.set_mesh_budget(Duration::from_millis(2))` to use the default.
   Zero pauses new meshes. One page can finish past the deadline.
   Fetch, decoding and GPU submission take additional time.
4. Export bakes the layer colors into 33 by 33 RGBA samples with shared
   edges. Keep the original assets to repaint or change detail maps.
   Streamed pages omit relief, detail normals and live layer blending.
5. To measure both backends, install `playwright-core` in a local Node
   project and set `AMPER_CHROME` to its Chromium executable. Run
   `node crates/amper_render/examples/stream_web/capture.cjs webgpu`
   then repeat with `webgl2`. Inspect the PNGs and frame JSON in `.scratch`.
   Each stop records CPU submission, mesh time, active frame intervals, wasm
   memory capacity and JS heap estimates. During travel, the test checks
   center height and six nearby mesh positions each frame. It reports
   a miss if any are absent. The first stop includes cold startup. GPU bytes cover resident geometry
   and paint. Driver allocations and render targets are extra.

## Check the upload budget

When `Assets::publish_terrain` replaces a streamed model, the renderer drops
queued texture levels for the old revision even if decoding is paused.

1. Call `LandscapeStream::draw` once per frame. Read `published_bytes()` after the call. It counts new vertex, index and paint data.
2. Compare the count with `LandscapeStream::MAX_PAGE_BYTES` times the page limit. WebGL2 and Mobile allow one page, Medium allows two and High allows three. Extra work waits for later frames. The limit covers terrain replacements. Driver staging, device recovery and other assets can add traffic.
