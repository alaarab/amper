# Persistent native pipeline cache

Reuse compiled pipeline data across native launches on Vulkan, including Steam Deck. Keep the existing pipeline creation and warmup sequence. ER1e's two-stage startup applies to browser WebGPU and stays on its current path (`crates/amper_client/src/shell/window.rs:370–423`, `docs/specs/pipeline-startup.md:35–46`).

In the references below, `wgpu`, `wgpu-types`, `wgpu-core` and `wgpu-hal` refer to the 30.0.2 source trees in the Cargo registry. The workspace locks wgpu to that version (`Cargo.lock:5275–5278`).

## Device selection

- **Vulkan** advertises `Features::PIPELINE_CACHE`, creates a real Vulkan cache, and exports its bytes (`wgpu-hal/src/vulkan/adapter.rs:677`, `wgpu-hal/src/vulkan/device.rs:2454–2469`, `:2624–2627`).
- **DX12, Metal and GL** have placeholder HAL implementations and inherit the empty export. The feature lists Vulkan as supported, and the filename helper returns a key only for Vulkan (`wgpu-hal/src/dx12/device.rs:2269–2275`, `wgpu-hal/src/metal/device.rs:1908–1914`, `wgpu-hal/src/gles/device.rs:1673–1681`, `wgpu-hal/src/lib.rs:1183–1188`, `wgpu-types/src/features.rs:1163–1172`, `wgpu/src/util/mod.rs:163–175`).

Pass a native-only cache policy from the window shell through `SurfaceGpu::new` into `GpuDevice` at the existing device request (`crates/amper_client/src/shell/window.rs:692–707`, `crates/amper_client/src/shell/display.rs:145–152`, `crates/amper_client/src/shell/gpu.rs:24–56`). Add `PIPELINE_CACHE` to optional features only when persistence is enabled, the adapter advertises it, and the path can be resolved. Confirm the feature on the returned device before creating the cache. With any condition absent, use the existing request and `cache: None`, without cache I/O.

Add native-only `"disable_pipeline_cache": true` to the existing settings file as a restart-required opt-out. Default to enabled and parse the field through the existing per-field parser (`crates/amper_client/src/settings.rs:10–19`, `:394–413`, `:529–540`). Offscreen `Headless` keeps the cache-disabled device entry point, including golden captures routed through `Capture::new` (`crates/amper_client/src/headless.rs:411`, `crates/amper_tools/src/golden/mod.rs:119–133`, `crates/amper_client/src/capture/session.rs:97–111`). WebGPU and WebGL2 always pass `None`; compile the storage and native policy out of wasm.

## Storage and safe loading

- Use `dirs::data_local_dir()/<settings_key>/pipeline-cache/<pipeline_cache_key(&adapter_info)>.bin`. Reuse the settings key validation and per-game namespace. Native settings currently use `dirs::config_dir()/<settings_key>/settings.json` (`crates/amper_client/src/settings.rs:606–622`, `crates/amper_client/src/app.rs:29–34`). Keep cache files in a private per-user directory with owner-only access on Unix and the per-user profile ACL on Windows. Exclude them from game assets, cloud sync and imports.
- Cap each cache file at **64 MiB**, including the envelope. Accept only regular files in the private store and avoid following symlinks or reparse points. Read at most cap plus one byte. Check envelope magic, version, game key, adapter key, driver name and info, payload length, and a SHA-256 digest over the envelope fields and payload. A missing, unreadable, oversized, mismatched or damaged file is a cold start. The filename helper keys Vulkan by vendor and device ID. A driver update can reuse the filename, so check the driver fields and let wgpu check the raw Vulkan driver version in its validation key. A subsequent save replaces the old file (`wgpu/src/util/mod.rs:163–175`, `wgpu-hal/src/vulkan/adapter.rs:2267–2284`, `:2884–2895`, `wgpu-core/src/pipeline_cache.rs:68–79`).
- Keep one `unsafe` call site. `PipelineCacheDescriptor::data` may be `None` or the unchanged bytes returned by an earlier `PipelineCache::get_data` for the matching adapter key. The writer is the sole producer and treats the payload as opaque. The loader passes it only from the validated private store. The digest detects corruption and the metadata detects accidental substitution. This relies on the user's account controlling the store, as wgpu's disk-persistence contract requires a trust decision (`wgpu/src/api/device.rs:688–724`, `wgpu/src/api/common_pipeline.rs:41–55`, `wgpu/src/api/pipeline_cache.rs:80–88`, `wgpu-core/src/pipeline_cache.rs:126–135`).
- Trust model: the store belongs to the user's own account, exactly like `settings.json` and save files. Anyone who can plant files or links under the user's local data directory can already write a valid-looking envelope, so the loader does not use directory-handle traversal. On Unix it creates the per-game and `pipeline-cache` directories with mode `0700` from the outset, opens the final file, and accepts only an opened regular-file handle. The digest and envelope fields protect against accidental corruption and substitution, not against a hostile writer with the same account.
- Always set `fallback: true`. A device mismatch can still report a validation error, and wgpu errors can panic by default. Create inside local validation, internal and out-of-memory error scopes, pop and inspect them before using the handle, and discard any handle from a failed attempt. On rejection, retry once with `data: None`; if empty cache creation fails, continue with `cache: None`. Log cache failures at most once per phase (`wgpu-core/src/device/resource.rs:5106–5136`, `wgpu-core/src/pipeline_cache.rs:27–45`, `wgpu/src/backend/wgpu_core.rs:1580–1603`, `wgpu/src/api/device.rs:873–879`, `:896–898`, `:969–977`).

**Windows (lead decision, 27 Nov, revised 13 Dec for 0.3.1):** the Windows build first stayed on DX12, which gets
no amper cache (wgpu 30.0.2 exports nothing there). The DX12 driver caches only its own compile of the bytecode;
nothing caches FXC's compile of the HLSL, so every launch repeats it. With the 0.3 lit shaders that took minutes on
an RTX 3080 where Vulkan started in two seconds from the cache, so 0.3.1 preferred Vulkan.
From 0.3.6, Windows Auto tries D3D12 first and falls back to Vulkan if no compatible D3D12 adapter is available.
Vulkan persistence still covers Linux, Steam Deck and Windows.

## Ownership and creation sites

Own one optional cache in `GpuDevice`. Add `Option<&wgpu::PipelineCache>` to `GpuCx` beside the renderer's collector, and construct shell contexts from the device in one place. Preserve the borrow when the renderer rebinds its collector. Display rebuilds reuse the device and its cache (`crates/amper_render/src/lib.rs:565–570`, `crates/amper_render/src/renderer.rs:303–309`, `crates/amper_client/src/shell/gpu.rs:15–21`, `:128`, `:180`, `:195`, `:211`, `:250`, `:299`, `:459`, `:517`, `crates/amper_client/src/shell/window.rs:285–307`).

Carry the borrow through `PipelineCtx` and use it for descriptor `cache` at the sites below. Pass that context through helpers that currently accept a device and collector separately. The collector still counts API calls. The render and compute descriptors both accept an optional borrowed cache (`crates/amper_render/src/pipeline_stats.rs:64–87`, `:142–162`, `wgpu/src/api/render_pipeline.rs:240`, `wgpu/src/api/compute_pipeline.rs:84`).

| Pipeline | Creation site and callers to wire |
| --- | --- |
| Built-in and game material permutations, including lazy target variants | `crates/amper_render/src/geometry.rs:705`, via `:318–326` and `:585–593`. Pass the context into target creation from `crates/amper_render/src/renderer.rs:1870`. |
| Fullscreen post, target resolve, depth copy, scene and screen multiply, bloom, and SSAO estimate/composite | `crates/amper_render/src/post.rs:274`, via `:170`, `:194`, `:240`, `:335`, `:419`, `:480`. Carry it through bloom at `crates/amper_render/src/bloom.rs:96`, SSAO at `crates/amper_render/src/ssao.rs:107` and `:120`, and target setup at `crates/amper_render/src/renderer.rs:910`. |
| VFX quads, including depth and projected variants | `crates/amper_vfx/src/batch.rs:675`, via `:380`, `:386`, and `:513`. |
| UI quads and lazy target blits | `crates/amper_ui/src/draw.rs:652`, via `:694` and `:850`; the base pipeline is created on upload (`crates/amper_ui/src/tree.rs:1495–1515`). |
| Shell diagnostic triangle | `crates/amper_client/src/shell/gpu.rs:547`; pass the device context into both triangle constructor paths (`:113–115`, `:155–165`). |

Prepare the shared compute path to pass the same cache if used. The only current compute creation call is the unused collector wrapper (`crates/amper_render/src/pipeline_stats.rs:154–162`). Direct GPU test contexts and the test-only pipeline use `None` (`crates/amper_render/tests/screen_effects.rs:155`, `:224–243`, `:269`, `:333`, `crates/amper_render/tests/shadow_bias.rs:211`, `crates/amper_vfx/src/batch.rs:751`, `:852`, `:873`, `:919`).

## Save points and concurrent launches

Take the startup snapshot once after successful activation and the first successful present. Activation builds the renderer and prepares models and VFX. Native waits for the material and VFX warmup submissions when those warmups run. The first present also captures any UI pipelines created during that frame, without adding a startup gate (`crates/amper_client/src/shell/window.rs:392–402`, `:579–594`, `crates/amper_client/src/app.rs:670–676`, `crates/amper_render/src/renderer.rs:555–558`, `:655–663`, `crates/amper_vfx/src/lib.rs:604–610`, `crates/amper_client/src/shell/display.rs:324–352`). Save a final snapshot from the native `exiting` hook before dropping the live device, only if activation succeeded and the shell has no fatal error. This covers later target variants and display rebuilds. The hook is shared by game quit and window close, and failures are tracked separately (`crates/amper_client/src/shell/window.rs:348–357`, `:613–620`, `:752–762`, `:816–824`).

Skip `get_data()` results of `None`, empty payloads, and oversized snapshots. Write each complete envelope to an exclusively created, unique temp file beside the destination, sync it, and atomically rename over the destination. Clean up the temp on failure and keep the previous file. Settings already use same-directory temp and rename (`crates/amper_client/src/settings.rs:669–682`). Two launches use independent in-memory caches and temp files. Readers see a complete old or new snapshot; the last successful rename wins and can lose variants unique to the other instance. No merge or interprocess lock is needed for correctness.

## Measurement

Emit native monotonic `amper:` timings from shell start for cache load/init, renderer construction plus `prepare_renderer`, first present, and startup snapshot/save. Record adapter and driver, preset, pipeline counts, bytes, and load outcome (empty, seed supplied, rejected, or disabled). A supplied seed does not establish a driver hit. Use the existing browser mark boundaries as a reference (`crates/amper_client/src/shell/window.rs:45–50`, `:392–423`, `crates/amper_client/src/shell/display.rs:335–343`).

Run repeated native launches with the same binary, scene, settings and adapter. Start cold by deleting only the Amper cache in an isolated per-user data root, warm by relaunching with its snapshot, and use opt-out as a baseline. Keep driver-level caching conditions fixed. Compare median and p95 renderer and first-present times, with save time reported separately. Use a windowed Vulkan smoke run on lavapipe in CI with a virtual display for cold/save/reload evidence. Report timings without a speed gate. Repeat on real Vulkan hardware, preferably Steam Deck, to quantify the win. Take the shared timing lock for each timed launch separately.

## Implementation commits

1. **Thread the optional handle.** Add the device/context fields and wire every descriptor with the default `None`. Run existing renderer, VFX and UI coverage, a golden comparison, and wasm checks. No new tests in this plumbing commit.
2. **Add the native cache store.** Implement bounded reads, envelope checks and atomic replacement. Add tests for round trip, payload corruption and truncation, foreign game/adapter/driver, cap enforcement, failed replacement and concurrent writers.
3. **Enable windowed Vulkan persistence.** Add settings parsing, feature negotiation, scoped creation and the two save hooks. Add tests for legacy settings and opt-out, unsupported-backend and Headless bypass, cold export and fresh-device reload on lavapipe, rejected data recovery and clean-exit save. Keep the lavapipe round trip explicit so the normal Headless path stays cache-free.
4. **Add startup timings and the CI smoke run.** Verify a cold launch produces a snapshot, a warm launch supplies it with the same pipeline counts, and opt-out performs no cache I/O. Record real-GPU measurements separately from CI.
