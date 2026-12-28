# Building for the browser

A browser build is the same Rust client compiled to `wasm32-unknown-unknown`. The shell renders to a canvas and
uses the backend the build selected, WebGPU or WebGL2. The rules and most presentation code do not change; only
the IO backends and a few resource limits do.

## One target, two graphics backends

The workspace pins `wasm-bindgen` to 0.2.130. Your `wasm-bindgen` command-line tool must be the same version as the
crate in `Cargo.lock`, or the generated glue will not match the module.

Install the target once:

```sh
rustup target add wasm32-unknown-unknown
cargo install wasm-bindgen-cli --version 0.2.130 --locked
```

The target is already installed on the machine that built this book, so the command was not run here; the build
below used it.

The workspace's `.cargo/config.toml` adds one required flag for this target:

```toml
[target.wasm32-unknown-unknown]
rustflags = ["--cfg=web_sys_unstable_apis"]
```

A game outside the workspace must repeat that in its own `.cargo/config.toml`, because the WebTransport bindings
the netcode needs are still marked unstable in `web-sys`.

The renderer has two browser features and they are mutually exclusive:

- `webgpu` selects wgpu's browser WebGPU backend. This is the normal build and the one with the full feature set.
- `webgl2` selects the WebGL2 backend and its downlevel paths. Select exactly one; enabling both is a compile error.

The two builds also use different instruction sets. The WebGPU build turns on WebAssembly SIMD, which speeds up
animation, culling and other vector maths. The WebGL2 build stays scalar, so it still runs in a browser without SIMD.
`amper export web` and `scripts/web` set this for you, and the [launcher](web-launcher.md) checks for SIMD before it
picks the WebGPU build. If you run Cargo yourself for a release, add the flag to the WebGPU build only:

```sh
cargo build --release --target wasm32-unknown-unknown --features webgpu \
  --config 'target.wasm32-unknown-unknown.rustflags=["-Ctarget-feature=+simd128"]'
```

Keep `simd128` out of `.cargo/config.toml`. That file applies to both builds, and your WebGL2 build would then fail
in the browsers it is there to serve. `amper export web` turns SIMD off for WebGL2 even if the project enables it.
Cargo ignores `--config` flags while `RUSTFLAGS` or `CARGO_ENCODED_RUSTFLAGS` is set. The exporter adds its flags to
whichever variable is in use.

Leave `relaxed-simd` off. Its results can differ between processors. The exporter turns it off.

WebGL2 has no compute, no storage buffers, 2048-pixel content textures, 16 KB uniform buffers and no float render targets
without an extension. In practice that means stateful particles simulate on the CPU, the skinning palette lives in
a float texture, atlases stay at or below 2048, and Medium uses reduced bloom. Low skips bloom. Content is authored to the same limits on
every backend so a game does not need a separate WebGL2 asset set.

## Build and serve the lit scene

1. Run `bash scripts/web lit_scene .scratch/lit_scene-web`.
2. Serve it with `python3 -m http.server 8000 --bind 127.0.0.1 --directory .scratch/lit_scene-web`.
3. Open <http://localhost:8000/>. See [Launch a browser build](web-launcher.md) to
   inspect the selected backend or force WebGL2.

## The page

The example page is deliberately small: one `<canvas>` and a module script that imports the launcher and calls its
default export. The shell looks up the first `<canvas>` on the page unless `AppConfig` names one with `canvas_id`.
The launcher follows that canvas for startup status and WebGL context loss.
Other canvases on the page can lose their contexts independently.
That is the only DOM element the renderer needs.

```html
<canvas id="amper" tabindex="0" aria-label="A lit 3D scene with an orbiting camera"></canvas>
<script type="module">
  import init from './lit_scene.js';
  await init();
</script>
```

A game can add its own HTML around the canvas, a loading indicator, a title and a status line. Keep the canvas
focusable if the game uses the keyboard. Pointer and gamepad input arrive through the shell; touch drives the same
pointer path as a mouse.

### When a file does not load

The engine asks again for an asset that fails or stops partway, after 0.5, 1.5 and 4 seconds. If it still fails, the
page shows a message with **Reload** and **Dismiss** buttons, and the asset reports its error as before. A file the
server does not have (HTTP 403 or 404) reports its error at once, without a message. For files your game loads itself,
call `amper_client::assets::download(url).await`. It does the same, and returns `None` for a missing file.

A request without an answer, or a response that stops without an end, is made again too, once no download has received a
byte for a minute. A slow connection may take as long as it needs while bytes keep coming, but one that is silent for a
whole minute is given up. Time in a hidden page does not count.

Each try fetches the file from its start. A large file gets its three tries back whenever it has got 1 MiB further, or
an eighth of what it already had if that is more.

The page loads the engine's script and wasm before any of that can help. Copy the functions in
`crates/amper_assets/web/load.js` into the page's own module script and use them for those files:

```html
<script type="module">
  // paste crates/amper_assets/web/load.js here
  try {
    const { default: init } = await amperImport('./lit_scene.js');
    const wasm = await amperLoad('./lit_scene_bg.wasm', async response => WebAssembly.compile(await response.arrayBuffer()));
    await init({ module_or_path: wasm });
  } catch (error) {
    console.error(error);
    amperLoadFailed('The game did not load. Check your connection, then reload.');
  }
</script>
```

Use `amperLoad` for the page's own data files too. If your packaging script pastes the engine's scripts into the page,
these functions are already there. Do not paste them twice.

## What differs from native

- **One thread.** The frame, input, asset decoding and game logic all run on the main thread. Large texture decodes
  are spread across frames with a budget rather than handed to a worker pool.
- **Fetching instead of files.** The browser has no filesystem. Assets are fetched, `.zpak` names are content-hashed
  and served immutable, and settings go to `localStorage`.
- **Background audio.** With the default `mute_unfocused`, hiding the page or moving focus away mutes
  the mixer without waiting for a frame. Sound returns when the page is visible and focused.
- **Audio waits for a gesture.** A page may not start audio until the user interacts with it. Call
  `Audio::unlock` from a click or key press. The window shell does so for a key other than Escape, a mouse press, and a
  finger or pen that lifts. Before unlock, one-shots are skipped and loops and music wait.
- **Text input uses one hidden element.** When a text field is focused, the client positions a hidden `<input>` over
  the caret so the browser's IME and clipboard work. The canvas gets the keyboard back when editing stops.
  On an iPhone or iPad the element takes focus as the finger leaves the field, before the frame that starts editing,
  because the browser opens its keyboard for nothing later. So the keyboard does not open there when a game focuses a
  field by itself: let the player tap it.
- **Screen readers follow the controls.** Moving a control leaves its hidden HTML element alone unless the move
  changes what the player can reach or use. The browser reuses unchanged controls and still checks for focus
  and text edits from the page. Custom widgets can change their accessible text even when layout stays the same,
  so the engine still asks them for it each frame.
- **A press leaves the keyboard on the canvas.** Focus moved with keys goes to the control's HTML mirror, so a
  screen reader announces it. Focus moved with a mouse or a finger stays on the canvas, so the game's keys keep working.
- **Smaller budgets.** Particle and quad capacities default lower on wasm32. A release build with the
  `wasm-shipping` profile strips symbols and optimises for size; the engine's own budget is 6 MB compressed for the
  game build.

## Sizing a release build

The workspace defines a `wasm-shipping` profile that inherits release, uses `opt-level = "s"`, `panic = "abort"`,
fat LTO and one codegen unit. `ci/wasm-size-budget.sh` checks the compressed size of a build. For a first test, a
plain release build is easier to debug even though it is larger.

The `browser_check` example and `ci/browser-check.sh` drive a headless Chrome page through asset streaming, audio,
text entry and networking. They are the closest thing to an integration test for the browser path, and they need
the Chrome and Node versions pinned in `ci/Dockerfile`.

Run `ci/browser-check.sh --backend all --keep` to compare both builds. The `target-light` check
draws the streamed quad under two point lights into a transparent target and displays it in the UI.
Each build must average 118 ± 4 across the central 16 × 16 pixels in screenshot RGB values.
The transparent corner must show the main view’s clear colour.

## Material pipelines in the browser

A browser can take tens of milliseconds to create one pipeline, and a game with many materials needs hundreds. In
the browser the renderer builds a material's shader and its pipelines when they are first drawn. After the first frame
it also prepares the materials of models that have finished loading. A material of a model that never loads costs
nothing more.

Compiling goes on while frames do. A draw whose pipeline is not ready yet is left out of the frame, so an object can
appear a moment late, but the page does not wait for it.

On WebGPU the browser compiles on its own threads. The first draw into a render target waits for its materials, so a
picture drawn once is complete. Draw one of each during loading to keep that wait out of the game.

On WebGL2 the driver compiles the materials on screen together, and those of loaded models one at a time, with a pause
after each to protect the frame rate. This needs the browser's `KHR_parallel_shader_compile`. Without it, each creation
holds up one frame, with a longer pause after it. A draw waits for a pipeline that has compiled for more than five
seconds. Render targets always wait. Point the `wgpu-hal` line under `[patch.crates-io]` at the engine's tag.

Run `node ci/browser/shaders.mjs` from the repository root to compile the assembled
material and screen shaders on a WebGPU device. Set `AMPER_CHROME` to the browser
executable if needed. The check fails if WebGPU is unavailable or a module is rejected.

If the browser rejects a game shader or pipeline, the renderer logs an error once per
material label and switches to the stock material. Give each material a distinct label.
A pipeline built on first use can fail at the first draw. The renderer skips affected
draws until the stock material is ready.

If the browser rejects one of the engine's own shaders, the draws that need it are left out. The page then shows a
message with a reload button, and the log names the shader.

`cx.render.pipelines_on_demand(false)` creates everything at startup instead. `prewarm` has no effect without it.

Load a match's models while a loading screen is up, so most of this work is done before play. To compile the
materials of chosen packs before the scene opens, use the next section.

## Pack material startup

In the game constructor, after requesting the scene packs, call
`cx.render.warm_pack_pipelines(&[model]);` with the returned model IDs.
Calls accumulate. An empty list leaves the existing startup policy intact.
On WebGL2 and WebGPU this selects staged startup and overrides eager material
warmup. Wait for both asset readiness and `cx.render.pipelines_warm()` to play.
`cx.render.warmup_progress()` gives the finished steps and all of them for the loading screen, once they can be counted.

The shell shows UI while it creates up to four main-view material pipelines per
turn. It stops starting calls after 2 ms. One synchronous driver call can take
longer. The renderer resolves custom programs by ID and includes all alpha and
sidedness combinations for stock or emissive programs, even during download.
The scene opens after compilation and the queue completion gate. Other materials
can still compile on first use. Offscreen and diagnostic variants are outside
the selected set. The driver may defer work until a draw.

For a comparison, add `data-warm-pack` to the browser_check canvas before
startup. Compare the page marks `amper:first-present`, `amper:renderer`,
`amper:pack-compiled` and `amper:pipelines-warm`. The first present may be UI only.
## Secondary downloads after play begins

Publish each LOD at a separate URL. In the packer call
`write_zpak_lod(&model, level, max_edge, &encoder)?` for level zero and each
authored higher level. Each file includes the textures referenced by that level.
Shared textures may be duplicated. Existing single-file packs keep their layout
and request behavior.

Declare the first frame and reserve secondary IDs during initialization.

```rust,ignore
let near = cx.assets.request_path(DataPath::new("near.zpak"), None, true)?;
let pack = cx.assets.stream_pack(&[near], &[]);
let far = cx.assets.defer_model(pack, DataPath::new("lod1.zpak"), 10)?;
let music = cx.assets.defer_file(pack, DataPath::new("music.ogg"), 2)?;
```

Keep the IDs. The second slice to `stream_pack` lists required file IDs.
In `Game::present`, call `cx.assets.mark_playable(pack)` on playable frames.
It returns false while required models or files are missing. The runtime starts
downloads only after successful scene presentation with pipelines warm.
Skipped frames and loading UI cannot open the queue. Each pack opens once.

The queue starts one request per presented scene frame with up to two active.
Releasing a file ends its download and gives its place to the next one.
Larger priorities go first across eligible packs. Equal priorities follow
declaration order. Use the near ID until `model_complete(far)`, then select
the far ID when appropriate. Register custom materials for both IDs. Standalone
textures and audio use `defer_file`. Read `FileState::Ready` via `assets.file`,
pass bytes to the texture decoder or audio bank and release the file.
Check `assets.error(far)` and `FileState::Failed` to keep a fallback on errors.

## Load large packs with less memory

`Assets::request` and `request_path(path, None, false)` keep the whole unpacked pack until it is complete.
`request_path(path, None, true)` hands each texture level to the renderer as it arrives, so a pack needs about half the
memory while it loads (calculated, not measured on a phone). `model(id)` then returns the model before its textures.
Show it once `model_complete(id)` returns true, or it appears without textures for a moment.

`request` looks in `AppConfig::assets`, which is `assets` by default. `request_path` does not add that directory, so
name it in the path:

```rust,ignore
let map = cx.assets.request_path(DataPath::new("assets/map.zpak"), None, true)?;
```

## Choosing browser texture formats

For RGBA input, `amper pack --color-encoding bc7` uses the default BC7 color
encoding. Choose `legacy` for BC1 opaque color and BC3 with alpha, or `rgba8`
for uncompressed color. The pack stores KTX2 mip levels with independent zstd
frames. The loader unpacks large levels in steps of up to 64 KiB of output so the page
can draw between steps. Compression is lossy. Check fine text and gradients on the target device.

The client requests BC support if the adapter advertises it. Both streamed and
whole textures use GPU blocks when the selected top level is block aligned.
Without BC the loader decodes to half-resolution RGBA8. A BC-capable device
with a misaligned top level decodes at full resolution. The same file serves
both paths. No variant manifest is required.

`amper pack --dense` compresses the finished pack a second time for a smaller download. The content is
identical and the client needs no change, but packing takes longer and the file gets a new name.
Unpacking also takes three to four times as long, which a slow phone can notice more than the shorter download.
Measure your own loading screen before you ship it.

Run `cargo test --locked -p amper_client --example browser_check -- --nocapture`
to compare the 256×256 test quad. Its BC7, opaque BC1 and RGBA8 packs measured
67,213, 34,319 and 254,432 bytes respectively. The base mips take 65,536,
32,768 and 262,144 bytes before driver allocation overhead.

### Textures for phones

Phones without BC show BC textures at half resolution: every iPhone before the
A17 Pro and most Android phones. Their graphics chips read ASTC. `amper pack --color-encoding
astc` stores color and data in 5×5 blocks and normal maps in 4×4 blocks, at 5.1
and 8 bits a texel. Use `astc4x4` for a model on which 5×5 shows. Pack from the
original images, because ASTC made from BC keeps the errors of both.

Sides of 64 texels and more shrink to a multiple of the block, 1024 to 1020 for
5×5. Smaller textures use 4×4 blocks. Texture coordinates do not change.

The encoder is Arm's `astcenc` (Apache-2.0, https://github.com/ARM-software/astc-encoder).
Install it on the machine that packs, on `PATH` or named in `AMPER_ASTCENC`. The
engine does not contain it and games do not ship it. Without it the tool prints a
warning and packs BC7. A device without ASTC decodes the pack to half-resolution
RGBA8. So does a browser that does not offer ASTC. Give desktop builds BC packs.

## Browser load timing

Enable the client feature `load-profile` (included in `dev`) on wasm. Read
`let times = amper_client::load_profile();` at the point your assets are ready.
The dev console logs an initial snapshot at the first successful present.
`first_frame_ms` measures from shell start, after wasm initialization. It stays
`None` until presentation and includes the UI-only frame on staged startup.

Times are cumulative milliseconds. `fetch_ms` sums completed response and body
waits, which may overlap. `decompress_ms` counts zstd work. `decode_ms` covers
pack steps and GLB parsing/import excluding nested zstd time. `upload_ms` measures
mesh and texture upload calls including format fallback on the CPU.
`pipeline_creation_ms` samples the renderer's pipeline API time at presentation.
These are CPU timings, not GPU completion times. Streaming can continue after
presentation, so the fields do not sum to first-frame latency.
