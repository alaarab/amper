# Pipeline startup: phase 2a first frame, phase 2b lazy variants

Status: phase 2a is implemented in commits 2-5. Phase 2b is retained as the later full design.

The measured startup gap on WebGPU is `amper:renderer -> amper:pipelines-ready`, 3.28 s against 0.75 s on
WebGL2. `Renderer::new_with_quality` (`crates/amper_render/src/renderer.rs`) creates every built-in and game
material permutation, post, bloom, SSAO and multiply pipeline, then `warm_loaded_pipelines` draws each one once
into a 64x64 target, and once more into a 64x64 preview `RenderTarget` so the target variants exist too.
`Runtime::prepare_renderer` (`crates/amper_client/src/app.rs`) adds model uploads and the VFX
warmup (`crates/amper_vfx/src/batch.rs`, `Warmup`). The web shell then holds every frame until
`queue.on_submitted_work_done` releases the gate (`activate` and `frame` in `crates/amper_client/src/shell/window.rs`).
Dawn processes pipeline creation in command order, so the first frame's submission waits behind all of it.

Phase 2a captures the measured win with little risk: the pipeline wait moves from before the first frame to after
it, on browser WebGPU only. Native, `Headless`, golden tests and WebGL2 keep today's eager path unchanged at every
commit. Phase 2b (deferred per-variant creation, cold draws, budget scaling, target tracking) is built later only
if measurements show the backdrop's remaining wait still matters.

## Phase 2a: two-stage startup

### Stage A: clear and UI only (browser WebGPU)

Stage A builds only what a clear + UI frame needs: the surface and the UI renderer. It writes directly to the
surface, so it creates no post pipeline. It does **not** build the full scene renderer. The shell uses a new
first-frame path:

- `Game::ui` runs through the normal runtime, so the menu/loading screen is composed and uploaded as usual.
- scene and asset GPU work are suppressed: GPU asset events are buffered in order instead of uploaded,
  `Game::present` may fill its scene but no scene pass is encoded, and there is no SSAO, bloom, depth copy,
  multiply or VFX overlay.
- the first frame submission is a clear plus the composed UI, using the existing
  `queue.on_submitted_work_done` gate shape.
- the frame stays eligible for retry until acquisition and presentation both succeed. A failed acquire or present
  does not advance to stage B.

Stage A is enabled only for `cfg(target_arch = "wasm32")` with the WebGPU backend. The staging path lands dormant
in its own commit and is turned on only after the stage-B fallback exists, so no commit ever activates a renderer
without scene pipelines.

### Stage B: full eager renderer on the next browser turn

On the next browser turn after stage A presents, the shell builds the complete renderer exactly as today:
`Renderer::new_with_*`, `Runtime::prepare_renderer`, VFX warmup, model prewarm, and today's warmup submission.
It first replays stage A's buffered GPU asset events in order, dropping revisions the asset store has already
superseded, so a stream that starts in A and finishes in B still uploads correctly. There is no lazy renderer in
2a. Until the warmup submission completes, frames continue to draw clear + UI only; normal scene drawing stays
suppressed. When the completion callback fires, the shell switches to the normal frame path with the complete eager
renderer. The first scene encode therefore happens only after every pipeline exists, as today.

If stage B fails, keep presenting the UI and retry on a later turn. Recoverable failures are bounded to three
attempts; permanent errors such as an invalid game-uniform size, or an exhausted retry bound, go to the existing
shell failure path. A display rebuild or model-prewarm request during A/B is retained and applied only after the
full renderer is warm.

### Readiness

The shell owns a `StartupState` created before `InitCx`; `Runtime` holds a read-only `RenderStatus` clone backed by
that explicit readiness flag. It is reachable as `cx.render` from `SimCx`, `PresentCx` and `UiCx`, and the shell
publishes it before those callbacks. The API is the global match gate, not the backdrop signal:

```rust
impl RenderStatus {
    /// True when the complete startup renderer has been built and its warmup completed.
    /// Read-only and never blocks.
    pub fn pipelines_warm(&self) -> bool;
}
```

`pipelines_warm()` is false during stages A and B. On browser WebGPU it becomes true only when stage B's warmup
submission completes. On native, `Headless` and WebGL2 it is true from the first frame the existing path presents
(WebGL2 still waits at today's eager gate before its first frame). There is no per-variant or per-model pipeline
tracking in 2a because all programs are still created eagerly in stage B. Late models need no pipeline tracking:
the game already gets asset events and owns asset readiness; a model that arrives later uses the already-created
program set. If that ever needs a new program, it belongs to 2b. Readiness covers the eager startup set, which
includes the opaque target variants and the target post pipeline drawn by the warmup. It does not include asset
readiness or the UI's target-sampling pipeline, which is still created at first use.

wgpu 30.0.2 (`Cargo.toml`) exposes only synchronous `Device::create_render_pipeline`,
`create_compute_pipeline` and `create_shader_module`; there is no `*_async` variant, and `PipelineCache` is created
synchronously too. Phase 2a therefore moves the same compile work in time; it does not overlap compilation with a
frame. That is why stage B still submits the existing warmup and keeps scene drawing off until it completes.

There is no `ShellEvent` for readiness; polling is the contract.

### Marks

- `amper:first-present` now lands after stage A's successful present, earlier than today, with the counts detail
  captured at that submission. Its material and VFX buckets must be zero; the allowlist is UI and shell
  pipelines. Only browser WebGPU carries this detail; WebGL2 emits a plain mark.
- `amper:renderer` is defined after the split as the full stage-B renderer plus `Runtime::prepare_renderer`; stage A
  deliberately has no scene renderer, so it does not emit this mark.
- `amper:pipelines-ready` fires when stage B's warmup submission completes and the gate opens for normal scene
  drawing.
- `amper:pipelines-warm` is the one-shot startup mark at the same completion, with the same counts detail
  (`renderPipelines`, `computePipelines`, `shaderModules`, `materials`, `post`, `vfx`, `ui`, `shell`).
- On WebGL2 both marks fire at the existing eager gate; stage A/B is not used.
- The startup membership is frozen at the first successful stage A present: the full renderer's built-in/custom
  program set, post, VFX, UI and the assets required at startup. A failed stage B build retries that same
  membership; a display rebuild cannot replace the startup candidate before it completes. A model revision
  superseded before completion is replaced by its latest revision; if the latest revision would need a new
  program, it is 2b work. Late models after the mark are covered by asset events and the readiness query, not the
  one-shot mark.
- `amper:pipelines-warm` fires once per page. Later warm cycles (late assets or a display rebuild) do not rewrite
  it; a log line when they finish is enough.

Measurement compares the same saved Medium preset on WebGPU and WebGL2: medians of `amper:first-present` and
`amper:pipelines-warm`, plus the worst frame gap during stage B on WebGPU. `amper:first-present` is the stage-A
clear+UI present on WebGPU and the existing first present on WebGL2; `amper:pipelines-warm` is stage B's
completion on WebGPU and the existing gate on WebGL2. The practice UI fixture is opt-in: `?first-frame-probe` on
the browser page or `AMPER_FIRST_FRAME_PROBE=1` natively.

## Counts per renderer

`PipelineCollector` (`crates/amper_render/src/pipeline_stats.rs`) is an `Arc<Mutex<PipelineCounts>>`. A renderer
creates one in `Renderer::new_with_quality_and_collector`; every creation in that renderer's `Program`, `Post`,
`Bloom`, `Ssao`, `Multiply` and `DepthCopy` paths counts into it through `GpuCx.collector`. The shell `Renderer`
(`crates/amper_client/src/shell/gpu.rs`) creates the startup collector before the diagnostic triangle and passes
the same clone to stage A's UI-only renderer and stage B's full renderer, to
`Vfx::warmup`/`asset_event`/`prepare_model`, and to `Ui::upload` (which passes it to `ui_pipeline` and the
target-sampling pipeline). The warm mark therefore includes stage A's UI pipelines plus stage B's full set.

UI and VFX do not retain a collector across a same-format rebuild. New pipelines are charged to the **active**
`GpuCx.collector` even when compatible GPU objects are reused: `Ui::upload_targets` takes `&GpuCx` and creates its
target-sampling pipeline with `gpu.collector`; `Batch`'s VFX pipelines take the collector from the current `GpuCx`
rather than storing it in `batch::Resources`. Regressions
`late_vfx_pipelines_charge_the_active_collector_after_a_same_format_rebuild` and
`lavapipe_late_ui_target_pipeline_charges_the_active_collector_after_rebuild` create late variants after a
same-format rebuild and check the old collector is unchanged. The concurrent snapshot test uses a barrier so the
reader samples after both writers start and before they finish, and asserts every snapshot has
`render == by_origin`.

## Why findings 2-5 and 7 move to phase 2b

Phase 2a never defers a pipeline: stage B creates the complete renderer eagerly, exactly as today. The risks that
were about lazy machinery therefore do not exist in 2a and move with it to 2b:

- **Finding 2 (asset reservation vs load):** 2a has no asset-gated pipeline set; `Assets::reserve_path` is only a
  stable ID, and `Assets::load` remains the game's own asset concern.
- **Finding 3 (never-drawn requested models):** 2a has no per-model pipeline queue, so an undrawn model cannot hold
  a pipeline gate.
- **Finding 4 (warm-draw fixture holes):** 2a uses today's `warm_loaded_pipelines` and VFX `Warmup` unchanged.
- **Finding 5 (target tracking):** 2a tracks no target variants. The stage-B warmup creates them: besides the main
  view, `warm_loaded_pipelines` encodes its dummy scene into a 64x64 `RenderTarget` in the same submission, which
  builds every opaque target variant (`Pipeline::target`) and the target post pipeline. Both were first-use
  compiles inside the preview's open pass before; `Ui::upload_targets`' target-sampling pipeline still is.
- **Finding 7 (generation-scoped rebuild):** a rebuild during A/B waits for stage B, and after that uses the
  existing eager rebuild path. Generation-scoped deferred callbacks only exist in 2b.

## Phase 2b (later): deferred per-variant creation

Phase 2b is kept for when measurements show the backdrop's remaining wait matters. It is not part of the 2a
commit plan.

### Deferred creation and what "warm" means

A warm entry is a **pipeline variant**, not a shader or a program: material program + pass + target format,
present post, target post, UI layer + format, VFX shader + projected/coverage variant. Each entry belongs to a
renderer generation and moves `Pending -> Submitted -> Warm`:

- `Pending`: known, not created. A first-use draw may create it, but it stays non-warm.
- `Submitted`: created and included in a submitted frame or a warm batch.
- `Warm`: the submission containing its first draw completed (`on_submitted_work_done` on WebGPU, `poll(Wait)` on
  native). Count first-use draws only after their submission completes. If encoding fails before submission, the
  entry stays `Pending`; if the device is lost or the renderer is replaced, the generation is abandoned and its
  callbacks are ignored.

The warm batch draws every included variant compatibly: main-view material variants through a dummy scene like
`warm_loaded_pipelines`; target material variants through `encode_target`/`encode_with_targets` into a 64x64
target; target post through `Post::target_pipeline`; UI target sampling through `Ui::upload_targets` with a dummy
view; both multiply passes; ordinary UI even when startup UI is empty; and both projected and unprojected VFX
color plus coverage through `vfx_capture_depth`, with the all-shader VFX warmup split into queue entries so it can
honor the batch budget. `DepthCopy` is High-only and is not part of the first frame.

### Budget and cold draws

The **2-4 ms per frame** menu budget is a time budget, not a fixed entry count, and a soft target inside a batch
rather than a bound on one compile or on queued GPU work. On WebGPU allow at most one warm submission in flight;
start the next batch only after its completion callback. `RenderStatus::set_pipeline_warm_budget(&self, budget:
Duration)` (also on `RenderSetup`) updates an atomic read by the shell before the next batch, never interrupts an
in-flight compile or submission, and is clamped to 16 ms. The game raises it while showing "Preparing" so warmup
finishes fast while the player waits; lowering takes effect the same way.

The renderer resets a per-frame cold-draw counter at the start of prepare, increments it for every draw whose
pipeline variant was not `Warm` (created or skipped as cold), and publishes it with the frame's status. Read on the
next frame, `cold_draws() == 0` means every draw the current scene actually submitted is warm. It says nothing
about pipelines the scene did not draw: the game submits the backdrop (even transparent) for a frame before
trusting it. Per-group progress (world / props / skinned models / VFX / UI) is optional; add
`pipeline_progress_by_group()` later rather than making cold draws guess at undrawn geometry.

### Asset and model readiness

The required set for the global gate is every model the game has requested through `Assets::load` or
`Assets::request_path`, whether loaded or still loading, plus the built-in, post/target, UI and VFX variants. A
model with a still-loading asset or a cold variant is pending; a failed load or superseded revision is removed.
Reservations alone are **not** requests. `Assets::load` registers pending work synchronously when it successfully
starts a revision, so a `load` followed by a query in the same callback sees it. `Renderer::asset_event` and
`Renderer::prepare_model` must queue a drawless preparation for each published revision, including non-streamed
`Ready`, streamed replacements that retained the old model, GPU upload failure and exhausted pixel-reload retries.
A requested model that is never drawn must still reach a terminal state; it cannot hold the gate forever.

Late seats flip the global `pipelines_warm()` false until warm; the backdrop stays revealed because its reveal is
a one-shot transition. The backdrop uses the cold-draw count, not the global flag: fade in when backdrop assets are
uploaded and `cold_draws() == 0` for a frame that submitted the backdrop. A late request after the Lock In/online
decision cannot protect an already-started match; the game must request all match assets before deciding.

### Render targets

The current render-target precedent is not lazy-safe. `Pipeline::target` is called from `encode_draw` while a
render pass is already open, `create_target` creates a separate `Post::target_pipeline`, and `Ui::upload_targets`
creates its own target-sampling pipeline. The eager warmup hides the first two today (it has already built them
when a renderer was created with `RenderSetup::prewarm`); a lazy 2b renderer would expose them again. Phase 2b registers valid target work before the relevant game poll, keys
it to the target lifetime, retires unencoded work on removal or zero-size rejection, and defines the warm set in
terms of reusable pipeline variants so resize alone adds no compile. `encode_target`, `encode_target_view` and
`encode_with_targets` pre-create target material pipelines before opening passes. Target post and UI target
sampling belong to the match set when the target was submitted before the gate.

### Rebuilds

Appending live programs makes the old rebuild unsafe: `GpuModel::rebind` indexes the candidate renderer's
`programs[primitive.program]`, and `Renderer::take_models` transfers models by that old numeric index. Phase 2b
either recreates every old program in the same order before `take_models`, or defers profile changes until a match
ends. It publishes readiness only after a successful swap, keeps the old renderer and readiness until the
candidate's required variants are warm, and scopes completion callbacks by renderer generation. Both a successful
swap and a failed candidate need tests.

## Risks and left out

- A game that ignores readiness can still stall on a first-use compile in 2b. Progress, marks and the game's
  timeout make it visible; the engine never blocks forever.
- The stage-A path must not call `Renderer::encode_main`; otherwise SSAO/bloom/depth copy run on an empty scene.
- `shaderModules` means shader-module creation calls, including repeated identical WGSL, not distinct shader code;
  if unique code is wanted, add `distinctShaderSources` in 2b.
- Persistent `PipelineCache` (`Features::PIPELINE_CACHE`, `Device::create_pipeline_cache`) is left out as a separate
  native follow-up: cache Steam Vulkan/DX12 pipeline data across launches. On the web, Chrome already caches compiled
  shaders, so there is nothing extra to do there.
- WebGL2 stays eager; the single SwiftShader result is not evidence that first-use GL compiles are cheap.

## Phase-2a commits (landed)

1. **Collector split and tests.** Per-renderer `PipelineCollector`, active-collector UI/VFX attribution, the
   same-format UI/VFX regressions and the barrier-coordinated concurrent snapshot test.
2. **Readiness plumbing.** `RenderStatus` and `pipelines_warm()` on `SimCx`, `PresentCx` and `UiCx`; the shell-owned
   `StartupState` is created before `InitCx`; default true on non-browser-WebGPU targets.
3. **Stage A, dormant.** The clear+UI encoder (`Renderer::ui_only`, `draw_first_frame`) and the acquire/present
   retry loop, not enabled by any target yet.
4. **Stage B handoff.** Browser WebGPU enables stage A; stage B builds the full eager renderer on the next turn,
   replays buffered events in revision order, runs `prepare_renderer`, and suppresses scene drawing until the
   warmup callback. Display rebuilds and model-prewarm requests are retained until warm; recoverable failures are
   bounded to three attempts, permanent/exhausted failures go to the shell failure path.
5. **Marks, README and browser check.** `amper:first-present` after stage A; `amper:renderer` after stage B's
   full renderer; one-shot `amper:pipelines-ready` and `amper:pipelines-warm` at stage-B completion with counts
   including stage A (both at the existing gate on WebGL2). The browser check waits for the startup warm mark and
   separately confirms the first visible UI frame. No `ShellEvent`.

## Pack material startup

In the game constructor, after requesting the scene packs, call
`cx.render.warm_pack_pipelines(&[model]);` with the returned model IDs.
Calls accumulate. An empty list leaves the existing startup policy intact.
On WebGL2 and WebGPU this selects staged startup and overrides eager material
warmup. Wait for both asset readiness and `cx.render.pipelines_warm()` to play.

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
