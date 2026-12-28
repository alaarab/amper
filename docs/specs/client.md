# Amper client spec (`amper_client`)

See [Amper architecture](../architecture.md) and the [netcode spec](netcode.md).

## 0. Decisions at a glance

| Area | Decision |
| --- | --- |
| Shape | `amper_client` is a facade over 9 small engine crates (core types, assets, render, anim, vfx, ui, audio, input, platform) plus the shell. |
| Frame | One plain loop owned by `amper_client::app`, in the 7.1 order with one refinement (decode and reconcile before predicting). The game plugs in through a `Game` trait with five phase hooks; each hook gets a context that exposes only what that phase may touch. No ECS. No allocation after warm-up. |
| Rendering | Forward renderer on wgpu 30 with a fixed pass list ("graph-lite"): shadow, opaque, silhouette, ground layer, VFX, resolve, bloom, post, world UI, UI. Three material families (skinned, static, VFX) plus ground and UI. GPU skinning from a joint palette (storage buffer, or a float texture on WebGL2). Every pipeline is created and drawn once while loading. |
| Assets | glb + `<unit>.anim.json` sidecar in development and hot reload; a baked `.zpak` (quantised vertices, resampled clips, KTX2 BC7/BC5 textures, zstd) for shipping. One importer feeds both. |
| Animation | `anim_proto` promoted into `amper_anim`: fixed-rate clips, layers and masks, a per-unit state machine from data, inertialization with a 100 ms floor in the API, speed/orientation/strike warping, two-bone IK, foot locking, springs. The root always comes from the sim. Motion gates run headless with no GPU on every commit. |
| VFX | Data recipes keyed by cue stage. Particles are analytic (the vertex shader evaluates each particle from its spawn record), so one GPU path serves native, WebGPU and WebGL2; stateful emitters use compute where available and CPU on WebGL2. One SDF ground shader draws every telegraph. Each instance runs on a timeline, so hit-stop is a per-actor time scale. |
| UI | Our own retained UI kit: screens and the HUD are JSON documents bound to a typed view-model, laid out by `taffy`, text shaped by `cosmic-text` into a glyph atlas, SDF digits for world numbers, spatial gamepad navigation, IME natively and through one hidden `<input>` on the web. Every screen has a headless screenshot test. |
| Audio | `kira`: buses, a fixed voice pool with per-sound limits and priorities, ducking rules from data, footsteps from sidecar contacts, unlock on the first web gesture. |
| Input, shell | winit 0.30, gilrs, steamworks-rs 0.13. Action maps in data with rebinding; edges latched into the next predicted tick; late sampling (acquire, then input, under vsync). Windowed, borderless and exclusive fullscreen; all six present modes; a frame cap; frame latency 1 by default. |
| Testing | Headless runs with no GPU (motion gates, presenter tests), with lavapipe Vulkan and llvmpipe GL (golden screenshots), and fixed-step video capture. Data, WGSL and assets hot-reload in dev builds. |

## 1. Crate layout

### 1.1 Crates

Dependencies point down the table. The `cargo metadata` gate checks the engine's dependency boundary.

| Crate | Owns | Depends on | wasm32 | GPU |
| --- | --- | --- | --- | --- |
| `engine/amper_client_core` | `glam` re-export, `Handle<T>` and `Pool<T>` (generational, fixed capacity), colours, `Timelines` and `TimelineId`, `FrameTime`, `PaletteArena`, `RigId`/`SocketId`, the `Sockets` trait, `AnimEvent`, `IdMap` (insertion-ordered), data-file loading with reload ids, `Error` | `glam`, `bytemuck`, `serde`, `indexmap` | yes | no |
| `engine/amper_assets` | Asset data model (mesh, skin, clip, sidecar, texture, material description), the glb importer, KTX2 + zstd reader, APAK reader and writer, async loading (thread natively, `fetch` on the web), file watching (dev) | core, `gltf`, `ktx2`, `ruzstd`, `png`, `serde_json`; `notify` (dev, native) | yes | no |
| `engine/amper_anim` | Skeletons, clips, poses, layers, masks, the state machine, inertialization, warps, IK, foot lock, springs, procedural lean, look-at, sockets, motion trace | core, assets | yes | no |
| `engine/amper_render` | Device and surface, passes, materials, WGSL preprocessor, skinning, instancing, shadows, lights, MSAA, bloom, post, dynamic resolution, prewarm, readback, the WebGL2 path, the `Scene` submission API, the pass-contributor trait | core, assets, `wgpu` | yes | yes |
| `engine/amper_vfx` | Recipes, instances, anchors, analytic and stateful particles, flipbooks, trails, beams, decals, lights, telegraphs | core, assets, render | yes | yes |
| `engine/amper_ui` | Node tree, screens from data, view-model and bindings, `taffy` layout, text and glyph atlas, SDF digits, widgets, focus and navigation, text input and IME, UI motion, world-space UI, the UI renderer | core, assets, render, `taffy`, `cosmic-text` | yes | yes |
| `engine/amper_audio` | `kira` backend, buses, voice pool, limits, ducking, spatial pan, footstep hook, web unlock | core, `kira` | yes | no |
| `engine/amper_input` | Action maps, contexts, bindings and rebinding, keyboard/mouse from winit events, gamepads from gilrs, `ActionState`, `TickLatch`, cursor state | core, `winit` (event types), `gilrs` | yes | no |
| `engine/amper_platform` | `Platform` trait; `Steam` (steamworks-rs, native), `Web`, `Desktop` (no Steam) | core; `steamworks` (feature `steam`); `web-sys` (wasm) | yes (no Steam) | no |
| `engine/amper_client` | Facade (`pub use` of the crates above as `amper_client::{assets, render, anim, vfx, ui, audio, input, platform}`), `app` (the `Game` trait, contexts, the frame), `shell` (winit, window modes, present modes, limiter), `clock`, `settings`, `camera`, `capture`, `headless`, `testing` (the recorder), `net` (the match link, feature `net`) | all above, `winit`, `amper_core`; `amper_net` (feature `net`) | yes | optional |
| `engine/amper_dylib` | `crate-type = ["dylib"]` re-export of `amper_client` for fast dev linking | amper_client | no | |

The crate split allows parallel compilation and smaller incremental rebuilds. Game presenters can build and test
without wgpu. Headless runs can record their commands without a GPU.
`amper_vfx` and `amper_ui` do not depend on `amper_anim`: they read socket transforms through `amper_client_core::Sockets`, which
`amper_anim::Anim` implements and `amper_client` passes in. Audio receives footstep contacts as `AnimEvent` values.

### 1.2 Feature flags

| Crate | Feature | Effect | On in |
| --- | --- | --- | --- |
| `amper_render` (wasm) | `webgpu` | wgpu `webgpu` backend | the WebGPU web build |
| `amper_render` (wasm) | `webgl2` | wgpu `webgl` backend, downlevel paths (3.10) | the WebGL2 web build; a `compile_error!` if both are on |
| `amper_render` (native) | `gl` | wgpu GLES backend natively | tests (headless GL), never shipped |
| `amper_platform` | `steam` | steamworks-rs | native release and Steam-form builds |
| `amper_client` | `net` | `amper_client::net` (`MatchLink`), amper_net `client-native` or `client-web` by target | networked clients |
| `amper_client` | `dev` | hot reload (watcher, WGSL from disk), UI live reload and inspector (6.9), debug overlay, `--screenshot`/`--script` flags | dev builds |
| `amper_ui` | `dev` | UI inspector; live reload of screens from their files natively (6.9). `amper_client/dev` turns it on | dev builds |
| `amper_client` | `capture` | PNG writer, video pipe to ffmpeg, staging-buffer ring | `amper_tools`, tests |
| `amper_client` | `dynamic` | link everything through `amper_dylib` | native dev builds only |

Native backends: Vulkan and D3D12 on Windows (D3D12 by default with a Vulkan fallback, either selectable in settings), Vulkan on Linux and
Steam Deck, Metal on macOS. wgpu's native GLES backend is off in shipped builds.

### 1.3 Threads

| Thread | Native | Web |
| --- | --- | --- |
| Main: the whole frame (section 2), Steam callbacks | yes | yes (the only thread) |
| Asset IO and decode (zstd, KTX2, glb parse) | one loader thread | `fetch` futures on the main thread; decode spread over frames with a 4 ms budget per frame while loading |
| Net IO | amper_net's tokio thread | amper_net's `spawn_local` tasks |
| Audio mixing | kira/cpal's audio thread | Web Audio (browser) |
| File watcher | `notify` (dev only) | none |

Profile the pose pass before deciding whether to parallelise it.

### 1.4 Lints

The workspace `clippy.toml` bans f32 transcendentals, `Instant::now` and `HashMap` for the rules. Client crates
put `#![allow(clippy::disallowed_methods)]` at the crate root (presentation math may use f32 trig, as `anim_proto`
does) and keep `disallowed_types` (use `IdMap`). A CI grep allows `Instant::now` and `SystemTime::now` only in
`amper_client/src/clock.rs`, `amper_client/src/shell/` and `amper_client/src/capture/`, so nothing else reads the wall clock.

Tests can use a counting allocator to check steady-state allocations.

## 2. The frame

### 2.1 Who owns the loop

`amper_client::app::run(config, make_game)` owns the event loop on every platform; `amper_client::headless::Headless` owns
it in tests and capture. The game never sees winit. `make_game` receives an `InitCx` once the window and GPU exist
(or headless) and loads data, screens, actions and the prewarm list. The game implements:

```rust
pub trait Game: 'static {
    fn simulate(&mut self, cx: &mut SimCx<'_>);                         // phase 3: net, reconcile, predict, interpolate
    fn present(&mut self, cx: &mut PresentCx<'_>);                      // phase 4: presenters write presentation state
    fn after_anim(&mut self, cx: &mut AfterAnimCx<'_>) {}               // phase 6: react to markers on final poses
    fn ui(&mut self, cx: &mut UiCx<'_>);                                // phase 7: view-models, UI actions
    fn shell_event(&mut self, ev: &ShellEvent, cx: &mut ShellCx<'_>) {} // focus, close request, settings applied
}
```

### 2.2 Order

| # | Phase | Code | Reads | Writes |
| ---: | --- | --- | --- | --- |
| 0 | Wait | `shell::Limiter` (2.4) | settings | |
| 1 | Clock | `clock.begin()`: real or fixed step; advances every `Timeline` by its scale | | `FrameTime`, timelines |
| 2 | Input | `input.sample()`: drains winit and gilrs events gathered since the last frame; projects the cursor through last frame's camera; latches edges | events | `ActionState`, `TickLatch` |
| 2b | Platform | `platform.poll()`: Steam callbacks, overlay state, web visibility | | `PlatformEvent`s |
| 3 | Simulate | `game.simulate()`; with `amper_client::net`: transport poll → decode → reconcile (netcode 6.3) → predict 0-2 ticks, each consuming the latch → send inputs → slew clocks → advance the interpolation buffer → collect due events | input, net | predicted world, `MatchView` |
| 4 | Present | `game.present()`: presenters set rig roots and params, play clips, spawn and keep VFX, play sounds, set the camera target, submit scene instances, request hit-stops | `MatchView` | rigs, VFX, audio, camera, `Scene` |
| 5 | Anim | `anim.update()`: graphs, sample, blend, inertialize, warp, IK, foot lock, springs, look-at → poses, sockets, palettes, events | rigs, timelines | `PaletteArena`, `AnimEvent`s |
| 6 | After anim | `game.after_anim()`: contact dispatch on the sampled strike frame, socket-bound release cues, predicted flight launch | `AnimEvent`s, sockets | VFX, audio, hit-stop |
| 7 | Camera, VFX, audio, UI | `camera.update()`; `vfx.update(&sockets)` resolves anchors on final poses; `audio.update()` (listener, footsteps, limits, ducking); `game.ui()` then `ui.update()` (layout of dirty nodes, world UI on final sockets) | | GPU-ready lists |
| 8 | Render | `renderer.render()`: cull, batch, upload palettes and instances, passes (3.1), present; capture hooks | | swapchain |
| 9 | End | frame trace row, motion trace row, `scene.clear()`, timelines end frame | | traces |

Refinement to arch 7.1 (steps 3 and 4): snapshots are decoded and reconciled before predicting, so a frame never
predicts ticks it is about to replay. Netcode 6.3 already replays up to `I - 1`, so the outcome is the same and the
work is smaller.

```rust
// amper_client::app, simplified; every name here is in section 10
fn frame(&mut self) {
    let t = self.clock.begin(&mut self.timelines);
    self.input.sample(t, self.camera.last_frame());
    self.platform.poll(&mut self.platform_events);
    self.game.simulate(&mut SimCx::new(t, &self.input, &self.platform, &mut self.net_scratch));
    self.game.present(&mut PresentCx::new(t, &mut self.anim, &mut self.vfx, &mut self.audio,
        &mut self.camera, &mut self.scene, &mut self.timelines, &self.input));
    self.anim.update(t, &self.timelines, &mut self.palettes);
    self.game.after_anim(&mut AfterAnimCx::new(t, self.anim.events(), &self.anim, &mut self.vfx,
        &mut self.audio, &mut self.timelines, &mut self.camera));
    self.camera.update(t, &self.timelines);
    self.vfx.update(t, &self.timelines, &self.anim);
    self.audio.update(t, self.camera.listener(), self.anim.events());
    self.game.ui(&mut UiCx::new(t, &mut self.ui, &mut self.input, &mut self.settings, &mut self.platform));
    self.ui.update(t, &self.anim, &self.camera);
    if let Some(gpu) = &mut self.gpu {
        self.renderer.render(gpu, &self.scene, &self.palettes, &[&self.vfx, &self.ui], &self.camera);
    }
    self.capture.end_frame(t, &self.anim, &self.renderer);
    self.scene.clear();
}
```

### 2.3 Prediction, interpolation and the local entity

- **Ticks per frame.** 0, 1 or 2 predicted ticks, never more (arch 7.1); netcode 5.3 handles a lead change by
  running one extra tick per frame, and stops producing ticks 60 ahead of the newest checkpoint.
- **Edges into ticks.** `TickLatch` accumulates presses and releases since the last predicted tick. A frame with no
  tick keeps them; with two ticks, edges go into the first and held state into both. A press is never lost or doubled.
- **Remote units and effects** are drawn at the render clock `R(t)` from the interpolation buffer (netcode 5.6).
  Remote events fire when `R(t)` reaches their tick; receipts for local actions fire on arrival.
- **The local entity** is drawn between its two newest predicted ticks at the fraction of `I(t)`, plus the
  decaying reconcile offset (netcode 6.4). Presenters get both checkpoints and the fraction; they never extrapolate.
- **Practice and capture** use the same path: an in-process authority (the amper_net server loop over `MemTransport`,
  stepped on the frame clock), so fixed-step capture drives input, prediction and display from one clock.

### 2.4 Waiting, late input and presentation

| Present mode | Frame start | Why |
| --- | --- | --- |
| Fifo, FifoRelaxed (VSync on) | Acquire the surface texture first (this is where the frame waits for the display), then clock and input | The wait happens before input, so input is as fresh as possible when the frame is built |
| Mailbox, Immediate with a cap | The limiter sleeps until `deadline - predicted_cpu_time`, then clock, input, and the acquire happens in phase 8 | Late input under a cap |
| Uncapped Immediate/Mailbox | No wait | |

- Native: the frame runs from winit's `about_to_wait` (all events of the iteration are delivered by then);
  `ControlFlow::WaitUntil` implements the limiter's coarse sleep, and the last ~0.5 ms spins. Web: the frame runs in
  `RedrawRequested` (requestAnimationFrame) and requests the next one.
- `desired_maximum_frame_latency` is 1 by default and 2 as the throughput option; this replaces the old
  "pipelined rendering" setting, since there is no render thread.
- Submit, `window.pre_present_notify()`, present. Minimized: skip phases 5-8, keep phase 3, cap at 30 Hz.
  Unfocused: optional 30 Hz cap and mute (settings).
- The predicted CPU time is the p90 of the last 120 frames' phase 1-8 time, plus 0.3 ms.

### 2.5 Data-oriented, no ECS

| Question | Answer |
| --- | --- |
| Why not an ECS | The order is fixed and known (2.2); the client has few entity kinds with small caps (units 128, effects 128, VFX instances 512, rigs 64, UI nodes 4k); each subsystem iterates its own arrays; nothing needs cross-system queries. An ECS would add scheduling ambiguity, compile time and indirection, and agents debug plain structs faster. |
| Instead | Each subsystem owns dense pools (`Pool<T>`: fixed capacity, generational `Handle<T>`) and exposes handles (`RigId`, `VfxHandle`, `VoiceHandle`, `NodeId`). |
| Poses | One contiguous array of local transforms and one of palettes for all rigs, sliced per rig. |
| Strings | Interned to ids at load (`IdMap`); no string compare in the frame. |

### 2.6 Zero steady-state allocation

| Rule | How |
| --- | --- |
| Capacities are set at load | From `client/capacities.json` (defaults in code). Pools never grow during a match; an overflow drops the lowest-priority item and counts it. |
| Scratch is reused | `clear()`, never drop; `ArrayVec` for bounded lists; no `format!` in the frame (UI text goes through `Model::set_fmt` into fixed buffers). |
| GPU buffers | Sized at load with headroom. A growth during a match is allowed but logged and counted in the frame trace. |
| Text | Shaped runs are cached; per-frame changing match text is numbers (digit fast path, 6.2) or strings shaped at match start (player names, item names). Chat and menus are exempt. |
| Gate | A headless scripted practice match (GPU on lavapipe) with a counting allocator on the main thread: after 300 warm-up frames, 0 allocations outside phase 8 over 3,000 frames. Phase-8 allocations per frame (p99 before → after, wgpu 30): command recording and pass setup 54 → 54, command finalization 81 → 81, upload staging 37 → 28, submit and recycle 23 → 23, direct engine allocations 0 → 0. Total p99 195 → 186 and peak 209 → 200. Frame, cascade, and game uniforms now use one staging write. The gate fails above p99 186. |

To profile the gate on Linux (GNU), create `.scratch/` and set
`AMPER_PHASE8_PROFILE="$PWD/.scratch/phase8.txt"` when running
`cargo test --offline -p amper_client --lib lavapipe_png_and_allocation_gate -- --nocapture`.
The profile records stack IDs per frame and executable-relative PCs per stack. Resolve them with
`addr2line -iCf -e <test-executable> <PC ...>`.

### 2.7 Frame budgets

Use the frame trace (9.3) to measure CPU time by phase, GPU time and draw counts against the project's frame budget.

## 3. The renderer (`amper_render`)

### 3.1 Passes (render graph-lite)

A fixed list of passes, each declaring its targets. No general graph compiler. Targets are allocated once at the
maximum render scale and resized only when the window resizes; dynamic resolution renders into a sub-rectangle.

| # | Pass | Target | Draws | WebGL2 / Low |
| ---: | --- | --- | --- | --- |
| 1 | Shadow | depth 2048² (High), 1024² (Medium, Low) | skinned and static casters | 1024², 2×2 hardware PCF |
| 2 | Opaque | colour `Rgba16Float` + `Depth32Float`, MSAA | terrain, props, rigid and skinned models | `Rgba8UnormSrgb`; MSAA 4x if supported |
| 3 | Silhouette | same | selected meshes again with depth compare `Greater` and a game-selected tint | on |
| 4 | Ground layer | same, depth test, no depth write | decals, area fields, ground markers, telegraphs (5.6) | same |
| 5 | VFX | same, depth test, no depth write | particles, flipbooks, VFX meshes, trails, beams; sorted per layer | analytic particles only, CPU for stateful |
| 6 | Resolve | single-sample colour | MSAA resolve | |
| 7 | Bloom | half-resolution mip chain (5 down, 5 up) | emissive above 1.0 only (HDR threshold) | off |
| 8 | Post | swapchain size | tonemap (Khronos PBR Neutral), bloom composite, upscale from render scale with a light sharpen, dither | tonemap applied in material shaders; upscale |
| 9 | World UI | swapchain, samples resolved opaque depth | health bars, damage numbers, labels, pings (6.7) | samples RGB-packed depth |
| 10 | Screen UI | swapchain | HUD, menus | same |
| 11 | Capture | staging buffers | optional readback (9.4) | same |

Passes 4, 5, 9 and 10 take contributors (`trait PassContributor`, 10.2): `amper_vfx` and `amper_ui` register their batches;
the renderer owns the order.

A fragment shader with a `discard` makes a tile-based GPU settle depth only after shading. So the stock programs for
materials without an alpha cutoff name entry points that never reach one: `amper_opaque_forward`,
`amper_opaque_emissive` and `amper_opaque_normals`. Cut-out materials, and every module a game registers with
`forward`, keep the test. A `RenderSetup::stock_material` hook sees `forward`. If it edits the cut-out path in
`default_material.wgsl`, its programs keep `forward` too. Preview targets, diffuse scattering and debug views share
one pipeline between both.

The sky is the last draw of the opaque pass, on the far plane, unless an opaque draw of the frame does not hide what is
behind it (no depth write, a blend state, a partial colour mask, another depth compare than `Less` or `LessEqual`, a
depth bias, `frag_depth`, a vertex entry point of the game), or the bounds of one come so near the far plane that its
depth may round to that of the plane. In a usual view that is the last percent of the distance or less.

A tile-based GPU loads and stores every attachment at the borders of a pass, so a frame only begins the passes it has
something to draw in. The MSAA resolve has no pass of its own: the last pass that draws the scene does it, and drops
the samples. If that is a pass without access to the samples' resolve target, such as reflections, a pass without
depth follows.

Occlusion, outlines and silhouettes, fog and the transparent parts share one pass, in this order. The occlusion
estimate, the fog grid and `PassContributor::before_transparents` are recorded before it. A contributor with an
`opaque_snapshot` splits it before the transparent parts, and so does bloom before the draws of the overlay queue. The
fullscreen draws in it have the scene's depth attached but do not test it. While pass timers run, each step keeps a
pass of its own.

That pass exists only because shaders cannot read the depth the opaque pass still writes. When nothing in the frame
reads the scene depth, there is no copy of it, and the opaque pass itself draws the outlines and the transparent parts
and resolves. Readers are occlusion, fog, reflections, camera effects, the capture mask, transparent materials whose
source names `scene_depth` or declares a binding in any group but 0 and 1, and contributors that return true from
`PassContributor::reads_scene_depth`, which is the default. `amper_vfx` returns true for ground quads, soft particles,
GPU particles and quad shaders that may read it, `amper_ui` for world UI that the scene can hide. Reflections, diffuse
scattering and an `opaque_snapshot` also keep the later passes apart.

#### Shadow fitting

`RenderSetup::set_shadow_settings(preset, ShadowSettings)` chooses how the shadow map is fitted. By default the
renderer fits up to two cascades to the view, out to `distance` from the near plane, and fades shadows over the last
`border` of that distance from the eye. That suits a camera that moves through a world.

`ShadowSettings::world_box: Some([corner, opposite])` fits the map to a world box instead, for a camera that always
shows the same ground (fixed, top-down or orthographic, however far away it stands). Include everything that casts
or receives in the box. The whole atlas becomes one cascade: the light's view of the box fills the tile, each way across it
scaled on its own, with a two-texel margin.
`count`, `distance`, `split` and `border` are unused and shadows do not fade with distance from the eye. A box with
no size, or one that is not finite, is ignored and the view fit runs.

For both view and box fits, each tile extends towards the sun by 12 times its longer fitted side in metres,
with a minimum extension of 12 m and a maximum of 1 km. This keeps large triangles inside the depth range
while preserving depth precision for small fits. Surfaces outside a world box can also receive shadows where
the extended shadow map overlaps the box's bounding sphere.

`ShadowFrame::fit_box(a, b, toward_sun, settings)` is the same fit as a function, for a game that moves the box:
pass the result in `FrameInputs::shadows` each frame (and still set `world_box`, which turns the distance fade off).

`ShadowSettings::world_box_in_view` fits the map to the part of the box the camera sees instead of all of it. A camera
that zooms in on a large box gets finer shadows from the same map. The map moves by whole texels and changes size in
steps. Ground outside the view has no shadow then, which matters only if reflections or baked light need one there.
`ShadowFrame::fit_box_in_view` is the same fit as a function. Off by default.

#### Screen-space ambient occlusion and multiply

Enable ambient occlusion in the preset's `RenderSetup.post.ssao`. Set `RenderSetup.ssao_normals` to
`DepthLow`, `DepthMedium`, or `DepthHigh` for derivative, five-tap, or nine-tap normal reconstruction.
These modes sample opaque scene depth and run the half-resolution estimate and composite before outlines and
transparents. `Prepass` retains High's material normals pass. The Medium path supports opt-in depth reconstruction
using its packed scene depth.

Film grain is off by default. `RenderSetup::set_film_grain(Some(FilmGrain { strength, rate_hz, seed }))`
adds zero-mean monochrome noise at output resolution after the HDR or LDR grade and before overlays.
The shader hashes the pixel coordinates, seed and pattern index. The index is the floor of presentation
seconds times `rate_hz`. A zero rate holds the first pattern. Strength ranges from 0 to 1. At full strength
the noise reaches ±0.1 in linear RGB at middle grey and fades to zero at black and white. Preview targets
skip grain. Pass `None` for a clean capture.

Submit a `ScreenMultiply` through `Scene::set_multiply` each frame. The renderer multiplies output RGB by
`mix(1, color, clamp(alpha, 0, 1) × mask)` in linear light after grading and VFX, then draws world and screen UI.
Output alpha is preserved. For a spatial effect, register a top-left-origin coverage image through
`RenderSetup::register_multiply_mask` and supply the returned ID. The renderer prebinds each mask at setup and
reads its nearest texel in normalized viewport coordinates. Set `ScreenMultiply.mask_uv` to position and scale the
mask per frame. An absent mask applies full coverage. Frame effects share the scene uniform upload.

### 3.2 Materials

| Material | Used by | Inputs | Features |
| --- | --- | --- | --- |
| Skinned | skinned models | albedo (sRGB), normal (BC5, two channels), mask (R metallic, G AO, B team, A smoothness), optional emission or shade map | GGX sun + hemisphere ambient + binned point lights; team tint `albedo * lerp(1, team, mask.b)`; rim (fresnel) colour and strength; hit flash (lerp to a flash colour); dissolve with edge colour (death, spawn); emission pulse; shadow receive (3×3 PCF on High) |
| Static | terrain, props, walls, structures without skins | same maps, optional vertex colour | instanced; scenery fade (whole-prop dither) and per-target apertures (dither inside the screen circle of each tracked entity when the prop is nearer the camera) |
| Ground | decals, telegraphs, markers, area fields | SDF parameters or a texture | one pipeline, shape kind per instance (5.6) |
| VFX | particles, flipbooks, meshes, ribbons, beams | atlas pages, emissive colour (`KHR_materials_emissive_strength`) | premultiplied alpha, with additive as `alpha = 0`, so additive and alpha-blended effects batch together |
| UI | panels, images, text | atlas pages | rounded-rect SDF, border, 9-slice, glyph coverage, SDF glyphs |
| Post | | | tonemap, bloom, upscale, sharpen |

Per-instance look data (team tint, flash, rim, dissolve, pulse, opacity) lives in the instance buffer, not in
material uniforms, so instancing never breaks on a hit flash. The presenter fills it through `Look` (10.2).

Lighting per map (`maps/<map>.light.json`): sun direction and colour, ambient sky and ground colours,
exposure. Up to 32 point lights per frame (VFX lights and map lights), binned on the CPU into a 32×18 screen-tile
grid of `u32` masks; the fragment loop visits only set bits. WebGL2: 8 lights.

Shadows: one directional map fitted to the camera's ground footprint extended by 4 m of caster height, texel-snapped
so it does not shimmer when the camera pans.

A game with no art yet builds its meshes with `amper_render::primitives` (`plane`, `quad`, `disc`, `cuboid`, `cylinder`,
`cone`, `lathe`, `sphere`, `capsule`, or its own triangles through `vertex` and `model`) and registers each with
`RenderSetup::register_model`. Solids stand on the ground plane around the Y axis, one unit across. Two materials
draw them without any WGSL from the game: `primitives::lit_material(flash)` shades the instance colour
(`Look::color`, linear light) with the frame's ambient, sun, extra directional and point lights, and
`primitives::unlit_material(flash)` draws the colour as it is. Both draw two-sided and cast no shadow. The practice
example draws its actors and markers this way.

The whole `Look` works on them, by its four amounts. The colours are the material's, because an instance carries
amounts and no colours: `lit_material_with(Accents { flash, rim, dissolve_edge })` and `unlit_material_with` choose
them (white where not given), and `Look::flash_color`, `rim_color` and `dissolve_edge` are not read.

| `Look` field | On the primitive materials |
| --- | --- |
| `color` | the surface colour, linear light |
| `flash` | mixes the shaded colour towards `Accents::flash`, after lighting |
| `rim` | lit only: light in `Accents::rim` on edges that turn away from the eye (`(1 - abs(n·v))³`) |
| `dissolve` | eats the surface away from 0 (whole) to 1 (gone) in a noise anchored to the world, glowing in `Accents::dissolve_edge` along the eaten edge. The materials clip in the opaque pass and in their own depth-normals pass, so SSAO and soft depth see the same holes |
| `pulse` | adds the surface's own colour as light, breathing once a second |
| `opacity`, `silhouette` | nothing: the materials are opaque |

`primitives::quad()` is a unit square standing in the XY plane facing +Z with texture coordinates, the shape
`Scene::billboard` turns to the camera (3.4). A material that clips its own fragments writes the engine's depth
encodings from its own entry points with the WGSL helpers `amper_depth_color(v)` and `amper_normal_color(v, front)`.

#### Stock team colour

For an opaque atlas baked by `amper art`, set `Look::color` to the team's linear
RGB. White is neutral. Static and skinned instances share the same material at
every LOD. Explicit payloads supply the tint in `payload_a.rgb` via `look.payload()`.
Only opaque materials with a base map and the reserved name suffix `#team_alpha`
use its alpha for coverage. The emissive material also accepts `#team_mask_alpha`
for coverage in its emission map. Unmarked materials ignore this tint.

Coverage runs from byte 128 to 255. The shader treats the first half-byte as
zero to tolerate filtering error, then interpolates to full coverage at 255.
It multiplies linear base and emission by `mix(white, team, coverage)` before
lighting. Rim follows the tinted base. Fresnel, outlines and shadow coverage
stay independent. For a closed single-sided opaque model, pass
`MaterialModule::stock_opaque().with_screen_outline(3.0, [0.04, 0.03, 0.07])`
to `set_material_module` for an outlined stock surface.

The channel uses `surface.texture_flags.w` (0 off, 1 base, 2 emission).
Ordinary materials skip tint arithmetic. No extra texture fetch, instance data,
pipeline permutation or draw is needed.

#### Packed emission

`RenderSetup::set_emissive_material(id)` selects the stock passes for each primitive's alpha mode and
sidedness and adds emission after lighting. It and `set_material_module` replace each other for that model.
Models without an override keep the stock material, which ignores emission.

The module multiplies glTF `emissiveFactor` (black by default) by
`KHR_materials_emissive_strength.emissiveStrength` (1 by default) and the RGB of `emissiveTexture`
(white when absent). The colour map uses the mesh's primary UVs. Only this module uses the mask binding
for that map and `surface.params.yzw` for the scaled factor. The pack and material layout stay the same.
High preserves values above one for bloom when enabled. Medium and Mobile clamp to the target range.

#### Material textures and their pixels

A game's material module binds its own textures (`MaterialModule::textures`, group 1 from binding 6) and textures
it shares with other modules (`RenderSetup::set_material_module_with_textures`, an `Arc<Texture>` each). The setup
builds every renderer from these, so it decides how long their decoded pixels stay in RAM:

| Registered as | Pixels in RAM | A renderer on the same device | A renderer on another device |
| --- | --- | --- | --- |
| `ModuleTexture::with_source(texture, source)` | until the first renderer uploads it | binds that upload | `source` decodes the pixels again, for that upload only |
| `ModuleTexture::from_source(name, source)` | only while it uploads, one texture at a time | binds that upload | `source` decodes the pixels again, for that upload only |
| a plain `Texture` (`.into()`) | for the life of the registration | binds that upload | uploads the kept pixels |
| a shared `Arc<Texture>` | while registered; the game's own `Arc` too | uploads it again, once for every module sharing it | the same |
| a static model's textures (`register_static_model`) | until the first renderer uploads them | binds that upload | `set_static_model_reload` registers them again |

A `TextureSource` is a synchronous callback that yields the same texture. `TextureSource::file(path, usage)` reads a
PNG or KTX2 and builds the missing levels of an uncompressed one, as `Texture::from_bytes` and `generate_mips` do; a
`DataPath::from_bytes` path decodes the bytes it carries. Any other decode (a size cap, a channel the game rewrites) is
`TextureSource::in_steps(closure)` or `TextureSource::new(closure)`, see below. The source runs right before an upload
the setup holds no pixels for: the first one of a `from_source` texture, and any on a device other than the one that
uploaded the texture, as when a host replaces a lost device. The window shell, native and browser, ends the session on
a lost device (the runtime's VFX batch keeps the first device's layouts), so there a source runs at most once; a
display or preset change rebuilds on the same device and binds the upload it already has. A source that fails fails the
upload with an error naming the texture, and a later one asks it again.

`RenderSetup::upload_ahead(gpu, budget)` uploads what the modules and static models own or share before the renderer
is built, and the renderer binds it. It takes no step once `budget` is spent, so a call lasts at most one step longer,
and the next call goes on in the same texture. Another registration, another device or building the renderer drops a
half-done texture. Its source is then read again. A step is one of these:

- About 65,000 pixels of a PNG, or of a level that a smaller one is built from.
- Up to 4 MiB of one level's upload.
- Work that cannot be split, however long it takes: the closure of `TextureSource::new`, reading a file, a KTX2 or an
  interlaced PNG, and the upload of a texture whose pixels the setup holds or shares.

`TextureSource::file` works in such steps. `TextureSource::in_steps(closure)` does too: its closure returns a
`TextureDecoder`, which is `new(name, usage, bytes)` for a PNG or KTX2, `with_mips(texture)` for pixels the game decoded
itself and whose smaller levels are still to be built, or `decoded(texture)` for a complete one. `then(change)` changes
the finished texture, in one more step. The texture is byte for byte the one `Texture::from_bytes` and `generate_mips`
give. The renderer's constructor does all steps at once.

A page does this over several frames, on WebGPU always and on WebGL2 when the setup has a
texture to decode (`RenderSetup::has_textures_to_decode`) or names pack pipelines. Any other WebGL2 page builds the
renderer directly, which then uploads the pixels the setup holds.

`RenderSetup::retained_textures()` lists the pixels the setup holds, largest first, by texture name (its file path
for one read from a file), with whether they go at the first upload (`TextureHold::UntilUpload`) or stay for rebuilds
(`ForRebuilds`). A shared `Arc` is listed once and the game's own copies of it are not counted.
`cx.render.retained_textures()` is the same list as of the latest prepared renderer, for a browser bench that cannot
reach the setup while presenting. `RenderSetup::presentation_copy_bytes` counts only what is still held.

### 3.3 Skinning

- One joint palette per frame for every skinned instance: `[f32; 12]` (affine 3×4) per joint in `PaletteArena`,
  written by `amper_anim`, uploaded once per frame. Each instance carries its palette base.
- Rigs publish into the arena back to back in update order, each taking as many joints as its skin has, so the one
  upload covers only the joints in use and a rig's base is valid only for the frame that published it. A skin with
  more joints than `Capacities::joints_per_rig` publishes the first `joints_per_rig`; the client logs a warning once
  per model and `Anim::clipped_joints()` counts the joints left out.
- Native and WebGPU: a read-only storage buffer. WebGL2 (no storage buffers): an `Rgba32Float` texture, 3 texels per
  joint, read with `textureLoad` in the vertex shader. One WGSL function `joint(i)` with two bodies chosen by a define.
- Joints are `u8` (78 in the MPFB rig), weights `unorm8x4`, renormalised at import.
- Instances sharing a mesh draw as one instanced skinned draw with per-instance palette bases.

### 3.4 Instancing and batching

| Item | Rule |
| --- | --- |
| Instance record | 88 B: affine 3×4 (48 B), palette base (`u32`), capture class (`rgba8`), look payload 32 B (team `rgb8`, flash, rim, dissolve, pulse, opacity, flags as bytes) |
| Static world | Built once per map as a list of (model, transform, look). The renderer resolves it once into per-primitive jobs in batch order (model, mesh, primitive, transform, bounding sphere, instance record) and keeps them. A frame tests each kept job's bounds, applies that frame's look overrides and merges the survivors with the dynamic jobs. Within one batch the kept jobs lie by place, so that a view sees them in few runs, if every pass of the material writes depth, keeps the nearer or farther sample, and neither blends nor writes stencil, and if its shader does not read the instance index; other batches keep the order the world was listed in, and so do instances in the same place. The kept jobs are resolved again when the world in use changes, when any uploaded model is added, replaced, streamed into or dropped, or when one of the world's models becomes drawable or stops being so. `FrameStats::static_resolved` counts the primitives a frame resolved |
| Visibility | Each rigid primitive's bounding sphere is tested per frame against the main view and against the sides of each shadow cascade. A pass leaves out the instances outside its view: the shadow pass per cascade, every other pass for the main view. A caster between the light and a cascade is kept. A skinned instance is tested the same way with a posed sphere: a skinned vertex is a weighted mean of where each joint would carry it, so one sphere around the places the published joints carry the LOD's bind bounds to holds the whole mesh, whatever the pose. Instances that share a pose share the sphere and each places it by its root. `FrameStats::culled_skinned` counts the skinned instances no view could see. Preview targets and pipeline warmup are never tested. A pass with a custom vertex entry point is tested only once it declares `MaterialPass::vertex_slack`, the farthest it moves a vertex. An instance that no pass of its material would draw in any view is dropped before it is batched, so it costs its bounds test and nothing else; `FrameStats::jobs` counts the ones that were kept. Views that see different parts of a batch share one copy of its instances where they can (`FrameStats::uploads.instance_bytes`): the instances the main-view passes draw are written once in submission order, and the instances only shadow cascades draw are written beside them, so a cascade that sees all of the main view's instances, or none, draws one run of the shared copy. A shadow pass may read its instances in any order because it writes depth only and keeps the nearer sample; a pass with a colour target, a blended pass, and a shadow pass with a stencil write or a depth test that does not settle on the nearer or farther sample always read theirs in the order of the batch, which is submission order for submitted instances and the kept order for a static world. A static world's instances are uploaded when it is resolved: a view that sees them in a few runs (one, and one more for every 32 instances, up to eight) draws each run from there, and only a view with more gaps copies its instances. For submitted instances, a view whose instances are not one run of the shared copy (a cascade that sees part of what the main view draws, or a filtered pass) uploads its own copy, as does a batch with a blended pass, which is written whole |
| Dynamic | `Scene` collects submissions per frame (pre-sized); sorted by (pass, pipeline, mesh, material), front to back for opaque, back to front within a VFX layer |
| Billboards | `Scene::billboard(model, mode, xf, look, payload)` submits a rigid instance that the renderer turns to the camera when it prepares each view, so a preview target turns it to its own camera. `Billboard::Facing` reads the transform's X, Y and Z along the camera's right, up and back: the instance lies in the view plane at the transform's scale, and a rotation about Z rolls it on the screen. `Billboard::Axis` keeps the transform's own Y axis and turns about it until Z points at the camera (at the eye in a perspective view, along the view direction in an orthographic one): upright while Y is world up, a streak when Y runs from tail to head. The model stands in its XY plane facing +Z (`primitives::quad()`). It is an ordinary instance of its model after that: it batches, sorts and is culled like the rest, with the main camera's facing in the shadow pass |
| Base instance | Never rely on `first_instance > 0` (WebGL2 lacks it): bind the instance buffer at an offset per batch |
| LOD | The game chooses per instance: every `Scene::skinned`, `skinned_at`, `skinned_instance` and `mesh_with_payload` call takes a `Lod`. A model's meshes carry the LOD their glb name ends in (`_LOD0`, `_LOD1`, `_LOD2`; 0 without one), and an instance draws the meshes of the LOD nearest the one it asked for, the finer on a tie. Instances of one model at one LOD share one instanced draw per pass whatever their pose and part mask: each carries its palette base, and the frame's palettes upload once. Games can select LODs by quality preset, for example LOD0 at High. |
| Named parts | Resolve a `PartMask` at load time with `assets.model(id)` and `Model::part_mask` or `part_mask_prefix`. The predicate selects visible part names. Mesh names (or node names when the mesh has none) apply to all their primitives, and names that differ only by a trailing `_LOD<n>` share one bit. Unnamed meshes always draw. Resolution returns an error above 64 distinct names. Submit with `Scene::skinned_parts`, `mesh_parts`, `mesh_variant_parts` or `attach_mesh_parts`. Existing submissions use `PartMask::ALL`. Hidden parts skip draws in the main scene and render targets and cast no shadows. Re-resolve masks when replacing a model. |
| Crowds | Rendering several hundred skinned instances of one model costs a draw per (LOD, primitive, pass) and 88 B an instance; what grows is animation, which 4.7 makes cheap (shared pose rigs, update rates, unseen rigs). `Capacities::rigs` (default 64) bounds the rigs and the palette arena (`rigs × joints_per_rig` matrices); `Capacities::scene_instances` (default 1024) is the starting reservation a frame's instances draw from, and a scene that submits more grows past it rather than dropping anything, logging once with the peak it reached. Past the rig limit the shell logs a warning that names the capacity (`Anim::report_refused_rigs`): a refused `add_rig` returns `RigId(u32::MAX)`, which draws nothing. CI prints what 600 units cost on lavapipe as `amper:crowd` lines (`lavapipe_crowd_of_six_hundred_reports_its_cost`: rigs evaluated, draws and bytes are asserted, milliseconds only reported) |

### 3.5 Shaders

- WGSL in `engine/amper_render/shaders/` (and each crate's own `shaders/`), embedded with `include_str!` in release and
  read from disk in `dev` builds.
- A ~150-line preprocessor of our own: `//#include "x.wgsl"`, `//#if NAME`/`//#else`/`//#endif`, defines from the
  pipeline key. No `naga_oil`.
- A test compiles every permutation with naga to SPIR-V and to GLSL ES 3.00, so WebGL2 breakage is caught in the
  sandbox without a browser.
- On Windows, D3D12 compiles naga's HLSL with DXC when the executable ships with
  `dxcompiler.dll` and `dxil.dll` (DXC v1.8.2502 or newer). The client opens
  `dxcompiler.dll` by absolute path next to the executable. Without it the client uses
  Windows FXC. If local DXC leaves no usable D3D12 adapter or surface, it retries once
  with FXC. `WGPU_DX12_COMPILER=fxc` forces FXC. Even `dxc` and `auto` never search PATH.
  The adapter status and `amper:cache-init` show `dx12_compiler=dxc` or `dx12_compiler=fxc`
  only on D3D12. On FXC each completed pipeline restarts the renderer worker's
  120-second timeout. Other backends and DXC retain the fixed deadline.
- FXC rejects some shaders every other backend accepts. `ci/fxc-check.sh`
  compiles every permutation, and a game's own WGSL, with the real FXC from a WSL host; CI only proves naga writes
  the HLSL (docs/ci.md, "D3D12 shaders and FXC").

### 3.6 Pipeline prewarm

- Every pipeline is described by a `PipelineKey` (material, pass, defines, MSAA, format). At load the renderer
  enumerates keys from loaded materials, VFX recipes and UI, creates them all, and draws each once into a 64×64
  offscreen target with a dummy instance (drivers compile lazily on first draw). Web: waits for
  `on_submitted_work_done` before the match starts.
- Vulkan: a `wgpu::PipelineCache` persisted in the user's cache directory.
- Spawn VFX recipes once offscreen during prewarm.
- Check `pipelines_created_after_ready == 0` and `texture_uploads_after_ready_bytes == 0` during the test run.
- Expected count: about 40 pipelines.

### 3.7 Dynamic resolution and MSAA

- Render scale in [0.6, 1.0] native (0.5 on Steam Deck), steps of 0.05, hysteresis 0.5 s, target GPU time 85% of
  the frame budget. Source: timestamp queries where the adapter has them (native, WebGPU with `timestamp-query`);
  frame interval on WebGL2. Off in tests (fixed scale). UI always renders at native resolution.
- MSAA 4x on High and Medium; off on Low. On WebGL2, 4x when the format supports it, otherwise off.

### 3.8 Quality presets

| Setting | High | Medium (Steam Deck default) | Low (WebGL2 default) |
| --- | --- | --- | --- |
| Shadow map, filter | 2048², 3×3 PCF | 1024², 3×3 PCF | 1024², 2×2 |
| MSAA | 4x | 4x | off (4x if supported on WebGL2) |
| HDR + bloom | on | on | off |
| Point lights | 32 | 16 | 8 |
| Analytic particles | 32k | 16k | 8k |
| Render scale range | 0.6-1.0 | 0.5-1.0 | 0.5-1.0 |

Settings expose each row. A preset sets them all. The windowed desktop client starts at High on
hardware and Low on a software adapter (wgpu device type `Cpu`). It prefers hardware across the
enabled backends. A saved preset or custom quality settings take precedence, even on software.
Steam Deck, mobile, browser and headless defaults stay the same.

<!-- ANCHOR: asset-formats -->
### 3.9 Asset formats

| Asset | Development (hot reload) | Shipping (APAK) |
| --- | --- | --- |
| Mesh | glb (`<unit>_LOD0/1/2`, one skin, `socket_*` nodes) | interleaved 32 B vertices: position f32×3, normal and tangent octahedral snorm16×2 each, UV unorm16×2, joints u8×4, weights unorm8×4; u16 or u32 indices; bounds |
| Clips | glb NLA takes, 30 fps linear | resampled to the clip's fps (30): rotations as f32 quaternions with sign continuity fixed, translations only for joints whose translation varies, no scale (import warns if a clip animates scale); root motion stripped into `root_travel` |
| Sidecar | `<unit>.anim.json` (3.9.1) | compiled into the pack |
| Textures | PNG in the glb, or KTX2 beside it | KTX2: BC7 sRGB (albedo), BC5 (normal), BC7 linear (mask), zstd supercompressed, mips included |
| VFX meshes, flipbooks | glb with emissive strength; PNG atlases + `flipbook.json` | same encodings |
| Audio | OGG Vorbis 48 kHz | same (not repacked) |
| Fonts | OTF/TTF | same |

- **Optional source release.** After a complete upload, `Assets::release_uploaded_to_path` replaces
  both embedded model references with the same external path and retires pixel and mesh upload data.
  The caller guarantees identical external content. Stale revisions and mismatched sources leave the
  slot unchanged. Explicit sidecars and independent file requests keep their existing ownership.
  Without this call, upload recovery retains the embedded source.
- **One importer.** `amper_assets::import` turns glb + sidecar + images into the in-memory data model; `amper pack` (a
  `amper_tools` subcommand) runs the same importer and serialises it. Dev loads the glb; shipping loads the pack. Packs
  are content-hashed (`model-3f9a….apak`) so the web build caches them forever. The fifth byte of a pack is its
  layout version. Writers emit APAK v2 (`PACK_VERSION`). Native and web readers also accept ZPAK v1.
  Both `.apak` and `.zpak` paths use the same validated decoder.
- **BC everywhere.** Every desktop GPU, desktop WebGPU (`texture-compression-bc`), Apple Silicon and the Steam Deck
  support BC. Without it (rare), BC7 is decoded to RGBA8 on the CPU at half resolution. Basis Universal would download
  4-6x smaller but needs the C++ transcoder; no pure-Rust transcoder is known (open question 3).
- **ASTC for phones.** `amper pack --color-encoding astc` writes ASTC for devices without BC. A device without ASTC
  decodes it to RGBA8 at half resolution, as with BC. See "Textures for phones" below.
- **Encoding** happens in `amper pack` using the pure Rust block encoder. ASTC is the exception: the tool runs `astcenc`. BC7 fits endpoints along principal color axes,
  refines them against the quantized indices, and ranks all 64 two-subset partitions for opaque color. Graded alpha
  can use a separate index stream. BC4 and BC5 refine both endpoint orders. Native workers encode independent blocks
  into fixed output ranges, so the thread count has no effect on pack bytes.
- **Color encoding** defaults to BC7. `amper pack --color-encoding legacy` packs RGBA inputs with BC1 or BC3.
  `amper pack --color-encoding rgba8` keeps sRGB color in RGBA8 for golden captures. Already-compressed color is decoded
  for that mode, so use original uncompressed color exports to measure shading independently of compression.
  In-process callers can pass `TexturePacking` to `write_zpak` or `encode_texture`.
- **Web cold start.** KTX2 stores mip levels smallest first; the web loader uploads the small mips as they stream in,
  so the match can start before the largest level arrives.
- **Native decode backlog.** One worker thread decodes requested models in order, and `Assets::poll` takes its
  results at the start of each frame. A native host draws no frame while it builds the renderer and warms the
  pipelines (about 5 s on D3D12 with FXC, 0.2 s on Vulkan), so the worker used to decode every model the game asked
  for in `init` and the first frame held all of their pixels at once. The worker now starts a model only while the
  texture bytes it has decoded and nobody has polled are under `DECODE_BACKLOG_BYTES` (128 MiB;
  `Assets::set_decode_backlog_limit`); one model larger than the limit still loads, alone. Each poll takes the whole
  backlog, so loading never waits on an upload and cannot stall, and with frames running the limit is not reached.
  On a slow warm-up the models past the limit decode after the first frame instead of during the warm-up.
  Uploading during the warm-up is not possible: it runs inside the renderer's constructor on the main thread, and a
  model uploads through the renderer's programs. `Assets::decode_backlog_bytes`, `peak_decode_backlog_bytes`,
  `decode_stalled` and `peak_cpu_texture_bytes` report it. Pixels a game loads and never draws are not uploaded,
  so not released, and are outside this bound.
- **What the device takes.** The window tells `Assets` which block formats the device has and its largest texture
  (`Assets::set_texture_support`) before the game loads anything. The native worker then steps over the levels of a pack
  the device never uses, without unpacking them, and converts a texture whose format it lacks to RGBA8, one at a time.
  The model arrives as `Texture::to_rgba8_half` would give it, and the backlog and the upload budget count its true
  size. Without the call (headless runs, `keep_model_pixels`) the renderer converts during the upload, as before.
- **Uploads over several frames.** A finished model above the frame's upload budget and above 4 MiB (one step) uploads
  its textures in steps and its meshes last, in one piece. The renderer keeps one such model at a time apart from the
  models it draws, so no draw, world or variant can find half of one. After each frame the host drops the pixels of the
  textures that are done (`Assets::release_texture`), which marks the model as released: a renderer on another device
  asks for a reload, one built on the same device takes the half-done model over. A generated model keeps its pixels
  until it is complete, because it has no source to load again from. A new version or an unload discards it. A model
  replaced that way goes in one piece until it is unloaded, because one that changes in every frame would never be
  complete. A half-done model goes on before any other upload of a frame, so small uploads in every frame cannot hold it
  up, and also when nothing draws it any more. A static world, a render target, a material variant's texture set, a
  prewarmed model or a run without a budget uploads what is left at once. A model whose released data came back twice is
  drawn by several renderers and keeps it from then on. While real-time lighting is on, the renderer does not name the
  uncompressed textures it reads, so they stay until the model is complete. The mobile preset and WebGL2 have no such
  lighting.
- The pack report prints bytes and packing time per unit, map and VFX set.

#### 3.9.1 Sidecar `<unit>.anim.json` (engine schema; the exporter writes it, arch 8)

```json
{ "version": 1, "fps": 30,
  "feet": ["foot_l", "foot_r"], "toes": ["ball_l", "ball_r"],
  "clips": {
    "run": { "frames": 22, "loop": true, "root_travel": [0, 0, 3.15], "cycle_speed": 4.3,
                  "contacts": { "foot_l": [[0, 9]], "foot_r": [[11, 20]] },
                  "events": [ { "name": "footstep_l", "frame": 0 }, { "name": "footstep_r", "frame": 11 },
                              { "name": "run_phase", "frame": 0 } ] },
    "swing": { "frames": 28, "loop": false,
                  "events": [ { "name": "anticipation", "frame": 5.5 }, { "name": "release", "frame": 8.5 },
                              { "name": "impact", "frame": 8.5 }, { "name": "recovery", "frame": 10 } ],
                  "strike": [5.5, 8.5] } } }
```

Event names are free strings the game's graph and presenters use; the engine gives meaning only to `contacts`
(foot locking, footsteps), `cycle_speed` (speed warp) and `strike` (gate 2 excludes strike windows).

<!-- ANCHOR_END: asset-formats -->

### 3.10 WebGL2 limits and what we do

| Limit (wgpu downlevel WebGL2) | Consequence |
| --- | --- |
| No compute | Analytic particles only; stateful emitters simulate on the CPU (5.4) |
| No storage buffers | Joint palette in a float texture (3.3); instance data always in vertex buffers |
| Max 2D texture 2048 | Atlases, shadow maps and UI pages ≤ 2048 on every backend, so content is never WebGL2-specific |
| Uniform buffers 16 KB | Light tile masks as a small texture; no large uniform arrays |
| 16 vertex attributes and a 255-byte stride | UI instances use 11 attributes and a 176-byte stride |
| No `first_instance` | Offset instance buffer bindings (3.4) |
| Float render targets need an extension | LDR `Rgba8UnormSrgb` path, tonemap in material shaders, no bloom |
| No timestamp queries | Dynamic resolution from frame interval |
| BC textures need `EXT_texture_compression_bptc` | Present on most desktop GPUs; else the CPU decode fallback |
| sRGB canvas and MSAA resolve on GL | Verified in the first WebGL2 build (C2), not assumed |

Test without a browser: the native `gl` backend with limits forced to `Limits::downlevel_webgl2_defaults()` and
the `webgl2` defines renders the WebGL2 golden set on llvmpipe.

## 4. Animation (`amper_anim`)

### 4.1 Promoting `anim_proto`

| `anim_proto` today | `amper_anim` |
| --- | --- |
| `Skeleton`, `Trs`, `globals` (`clip.rs`) | `Skeleton` from `amper_assets` skin data; SoA local pose (rotations, translations); globals in topological order |
| `Clip::sample` over glTF channels with interpolation search | Fixed-rate tracks: index math, no search; two-key lerp/slerp |
| `Driver` with a scripted course and hard-coded move selection (`locomotion.rs`) | `Rig` driven by a data graph (4.3) and presenter parameters; the scripted course moves to a test scenario |
| Inertialization offsets, 100 ms (`INERTIA_SECONDS`) | `Inertializer` per rig; duration `max(requested, 0.100)` enforced in the API |
| `Placement`, `Lock`, two-bone `solve`, pivot handling, 65 ms lock blends (`feet.rs`) | `FootLock` + `TwoBoneIk`, contact intervals from the sidecar, ease ≥ 60 ms (default 65) |
| `MotionTrace`, `Bucket`, slip and pop metrics (`measure.rs`) | `amper_anim::trace` (per-frame rows) + `amper_tools::motion` (metrics and gates, 4.6) |
| `export-report.json` markers | the sidecar (3.9.1) |

Its unit tests come along; its byte-identical motion trace on the spike course is the first regression test.

### 4.2 Runtime model

| Piece | Behaviour |
| --- | --- |
| Rig | One per animated unit. Holds a graph instance, layer states, inertializer, foot locks, springs, look-at, its timeline. |
| Root | Set by the presenter every frame from the sim (`set_root`). Anim never moves it. Clip root motion is stripped at import. |
| Layers | `base` (locomotion, on the world timeline), `upper` (casts and strikes through the upper-body mask, on the rig's timeline), `additive` (hit reactions, recoil, breath), `override` (death, spawn) |
| Masks | Per-joint weights from data: a subtree root (`spine_01` for upper body) with optional exclusions and falloff |
| Blending | Normalised lerp/slerp per layer; additive layers add the delta from the clip's first frame |
| Inertialization | On every state change and every `play`: offsets from the previous output pose decay with a quintic over the transition time (≥ 100 ms) |
| Speed warp | Playback rate = sim speed / clip `cycle_speed`, within [0.8, 1.25]; beyond that, stride scaling of the legs |
| Orientation warp | Rotates the lower body toward the movement direction, up to ±60°, for strafes and diagonals |
| Strike warp | `play(.., align: marker at time)` picks rate and start offset so the clip's `release` (or any named marker) lands on the sim's execute time on the render clock; rate within [0.7, 1.5] |
| IK | Two-bone IK for legs (foot lock and ground), optional arms |
| Foot lock | Per foot: lock while the sidecar contact is active and the foot is near the ground; ease in and out ≥ 60 ms; slew-limited IK corrections (the spike's fix for lock pops) |
| Springs | Chains from the graph's `springs` presets (stiffness, damping, gravity, drag, bend), on the rig's timeline |
| Procedural lean | Bob, sway, chest lean on acceleration, stop pitch, from the graph's `lean` and `lean_fallback` presets |
| Look-at | Spine-to-head twist toward the aim, with a per-joint share and a limit |
| Sockets | `socket_*` nodes resolved to world transforms after the final pose, for VFX and audio |
| Events | `Marker { rig, name, layer }` when a layer crosses a sidecar event; `FootContact { rig, foot, speed }` when a contact begins |
| Palette | `global × inverse_bind` per joint into `PaletteArena` |

The benchmark samples 36 rigs × 78 joints, about 2.8k joints, from 2–4 clips each and runs IK. The targets are
0.8 ms on native and 2 ms on the web.
See the [36-rig animation benchmark](../perf/anim-bench.md).

### 4.3 The per-unit state machine from data

Games supply graph data and can resolve `{unit}` and clip fallbacks before loading. The
schema is `amper_anim`'s. Conditions compile at load to a small bytecode over typed parameters; nothing compares strings
in the frame.

```json
{ "graph": "locomotion",
  "params": { "speed": "f32", "accel": "f32", "move_angle": "f32", "turn_rate": "f32",
              "dashing": "bool", "alive": "bool", "cast": "bool" },
  "masks": { "upper": { "root": "spine_01" } },
  "layers": [
    { "name": "base", "timeline": "world", "states": {
        "idle":  { "clip": ["{unit}_idle", "idle"], "loop": true, "fidgets": "{unit}_fidget_*" },
        "run":   { "blend1d": { "param": "speed", "points": [[0.0, "idle"], [4.3, {"clip":"run"}]] },
                   "speed_warp": true, "orient_warp": { "param": "move_angle", "max_deg": 60 } },
        "start": { "variants": { "foot_l": "{unit}_start_l", "foot_r": "{unit}_start_r" },
                   "pick": "planted_foot", "exit": { "marker": "run_phase", "to": "run", "sync": "phase" } },
        "stop":  { "variants": { "foot_l": "{unit}_stop_l", "foot_r": "{unit}_stop_r" }, "pick": "planted_foot" },
        "pivot": { "clip": "{unit}_pivot_180", "fallback": "procedural_pivot" },
        "dash":  { "clip": "{unit}_dash" },
        "dash_exit": { "variants": { "foot_l": "{unit}_dash_exit_l", "foot_r": "{unit}_dash_exit_r" },
                   "pick": "planted_foot", "min_seconds": 0.12, "exit": { "to": "run", "sync": "phase" } },
        "dead":  { "clip": "death", "hold_last": true } },
      "transitions": [
        { "from": "idle", "to": "start", "when": "speed > 0.3", "blend": 0.12 },
        { "from": "run", "to": "stop", "when": "speed < 0.3", "blend": 0.10 },
        { "from": "run", "to": "pivot", "when": "abs(move_angle) > 135", "blend": 0.10 },
        { "from": "*", "to": "dash", "when": "dashing", "blend": 0.10 },
        { "from": "dash", "to": "dash_exit", "when": "!dashing", "blend": 0.10 },
        { "from": "*", "to": "dead", "when": "!alive", "blend": 0.10 } ] },
    { "name": "upper", "mask": "upper", "timeline": "rig", "driven": true },
    { "name": "additive", "additive": true, "timeline": "rig", "driven": true } ],
  "foot_lock": { "ease": 0.065 }, "look": { "chain": ["spine_02", "spine_03", "neck_01", "head"], "max_deg": 70 } }
```

- `driven` layers have no states: presenters call `play`/`stop` on them (casts, hit reactions).
- `variants` + `pick: planted_foot` replace the spike's hard-coded lead-foot choice; `sync: phase` enters the run
  cycle at the matching phase marker.
- A missing clip falls back down its list, then to a procedural behaviour named in data (the spike's procedural
  starts and pivots), so a rig without its full clip set still runs.
- Graph validation at load: every state reachable, every clip resolved, every blend ≥ 0.1 (an error, not a clamp).

### 4.4 Motion and presentation

| Gap | Where the rule lives |
| --- | --- |
| 1 Hit-stop root freeze | Hit-stop is a hold on the rig's timeline; only `upper`, `additive`, springs and actor-owned VFX run on it. `base` and the root run on the world timeline. |
| 2 One-frame pops | Inertialization floor in the API; sign continuity and first-frame checks at import (`amper pack --check` warns) |
| 3 Dash | The root follows the simulation. Presenters can ease facing into a dash and select an exit on the matching foot. |
| 4 Skating | Authored set, speed and orientation warps, foot lock |
| 5 Live motion in videos | One clock (2.3); capture is fixed-step through the same frame |
| 6 Contact stepping | Local entity drawn between predicted ticks (2.3) |
| 7 Camera | Framing in data (8.6); screen px/s in the frame trace |
| 8 Pivot | Pivot and turn-in-place clips can use a procedural fallback. The game chooses its turn rate. |

### 4.5 Hit-stop

`Timelines::hold(TimelineId::Rig(rig), HitStop { seconds, scale })` applies a hold on the rig timeline. The game sets the caps. The world,
UI and camera timelines are separate; VFX choose `world`, `source` or `target` per recipe; audio is never held.

### 4.6 Headless motion measurements

- **No GPU needed.** Rules, net (in-process authority over `MemTransport`), presenters and anim are CPU code. The
  harness is `amper_client::headless` with `gpu: None`.
- Games supply scripted-input scenarios. The harness can vary display rate, frame jitter, stalls and network
  conditions.
- **Traces.** `amper_anim::trace` writes the spike's `bones.csv` columns (root, hip, ankles, balls, lock weights, max
  bone step) per rig per frame, plus drawn-versus-sim rows (drawn position, sim position, drawn tick, hit-stop state).
- `amper_tools::motion` uses the `anim_proto::measure` definitions and reads thresholds from a gate file.
- **Determinism.** Two runs of a scenario write byte-identical traces (the spike already proved this across two
  renderers); a difference fails the gate, since it means a hidden time source.
- Run the gate with `amper motion --gate`. Motion metrics include root freezes, max bone and hip steps outside
  strikes, foot slip, drawn-versus-sim speed, frame steps at the display rate and camera movement in screen px/s.

### 4.7 Crowds: shared poses, update rates, unseen rigs

Every rig costs a sample, a blend and a publish each frame it is evaluated, on one thread. Three things keep a
crowd of hundreds inside the frame.

**Pose rigs.** A rig added with `RigConfig { model_space: true, .. }` has no place in the world: it is evaluated at
the identity and publishes its palette relative to its own root. Any number of instances draw from it with
`Scene::skinned_at(model, lod, rig, root, look, payload)`, each placed by the root it passes. `set_root` does nothing
to a pose rig and its sockets are in model space. Its feet are not placed or locked. An ordinary rig publishes in world space and its instance's root
is unused, as before.

**`PosePool`** hands pose rigs out by `PoseKey { model, clip, bucket }`, so the game never counts rigs:

```rust
let mut pool = PosePool::new(graph, anim.layer(graph, "act").unwrap());   // a driven layer of the graph
// present, per drawn unit: a walk cycle shared 12 ways, each unit keeping its own step
let rig = pool.looped(cx.anim, model, walk, unit.id, 12);
cx.scene.skinned_at(model, lod, rig, unit.root, &look, payload);
// a one-shot: units whose attack began in the same 4 ticks share it
let rig = pool.rig(cx.anim, PoseKey { model, clip: attack, bucket: started_tick / 4 }, &Play::default());
// once, after the units
pool.end_frame(cx.anim);
```

`looped` spreads `buckets` copies of a loop evenly through the cycle. `rig` starts `play` when the key is new, or
when nobody asked for it last frame. `end_frame` marks the poses nobody asked for unseen at once and removes their
rigs after `set_idle_frames` frames (120 at first). 600 units over 12 poses cost 12 rig evaluations a frame
(`crates/amper_anim/tests/crowd.rs`).

**Update rate.** `RigMut::set_update_rate(UpdateRate::{EveryFrame, Half, Quarter})` evaluates a rig every frame,
every second or every fourth. On the frames between it publishes the pose of its last evaluation, carried rigidly
to where its root is now (sockets too), and when it is next evaluated it advances by all the time it missed, so
clips keep their speed. A rig is due when `(FrameTime::index + rig id) % interval == 0`, and always on its first
frame: the same frames in every run, and rigs at one rate take turns. A `play` or `stop` waits for the rig's next
evaluation.

**Unseen.** `RigMut::set_seen(false)` stops a rig being evaluated or published; an instance drawn from it is
skipped. Its clips and clocks stand still. Seen again, it carries on from where it stopped, and the distance its
root moved meanwhile is not read as speed.

`AnimFrameStats` counts a frame's `rigs` (evaluated), `held` (published an earlier pose) and `unseen`.

## 5. VFX (`amper_vfx`)

### 5.1 Recipes

A recipe is data: layers, an
anchor, a timeline and a lifetime. Schema is `amper_vfx`'s.

```json
{ "recipe": "impact_example", "anchor": "event", "clock": "target", "life": 0.4, "priority": "major",
  "layers": [
    { "flipbook": { "atlas": "fx/impact_example", "grid": [8, 8], "fps": 30, "placement": "billboard", "size": 1.2 } },
    { "burst":    { "count": [10, 14], "life": [0.18, 0.32], "speed": [3, 7], "cone": 70, "gravity": -9, "drag": 4,
                    "size": [[0, 0.12], [1, 0]], "color": "accent", "texture": "fx/spark", "stretch": 0.02 } },
    { "light":    { "color": "accent", "intensity": [[0, 6], [1, 0]], "radius": 3, "life": 0.15 } },
    { "shake":    { "trauma": 0.25 } } ] }
```

| Layer kind | Behaviour |
| --- | --- |
| `mesh` | An emissive VFX mesh exported to glTF: scale over life, fade, rise, pulse |
| `flipbook` | Atlas grid, fps, loop or one-shot (`floor(age × fps)`, last cell transparent), placement `billboard`, `ground` or `strip` (cue README rules) |
| `burst` | A count of analytic particles at spawn |
| `emitter` | Analytic particles at a rate while the instance lives |
| `trail` | A ribbon from the anchor's history (socket or projectile), width and alpha over age; melee signature ribbons |
| `beam` | A tiled strip between two anchors, width from the cue size |
| `decal` | A ground-layer quad with texture and fade |
| `light` | A point light with intensity over life |
| `telegraph` | A ground SDF shape (5.6) |
| `shake` | Camera trauma on the camera timeline |

Colour sources include hex, `accent`, `accent2`, `team` and `cue`. Scale modes include fixed, uniform, beam width,
beam span, area radius and line footprint.

### 5.2 Anchors

`Anchor::{Point(Vec3), Ground(Vec2), Socket { rig, socket, upright }, AboveRig { rig, height }, Segment { from, to },
Area { center, radius }, Velocity { pos, vel }}`. Socket anchors resolve after anim (phase 7), so effects spawned in
`present` follow the final pose.

### 5.4 Particles

| Tier | Where | How |
| --- | --- | --- |
| Analytic (default) | every backend, WebGL2 included | A spawn record per burst or emission chunk (origin, basis, seed, spawn time, count, recipe parameters). The vertex shader expands quads and evaluates each particle in closed form from `(seed, index, age)`: position with gravity and linear drag, size and colour curves. No simulation state, so hit-stop is just a scaled age, and screenshots are exact. |
| Stateful (only for `noise`, `collide` or `attract` layers) | compute shader on native and WebGPU; CPU on WebGL2 | Same parameters, a state buffer per instance. The CPU version lands first and is the reference; compute must match it within tolerance in a test. |

Per-particle randoms come from a hash of (instance seed, index); instance seeds come from the cue key, so a replay
draws the same particles.

#### Recipes from code, and ambient volumes

A game with no recipe files builds a recipe in code and registers it once: `Vfx::define_recipe(name, RecipeDesc)`
returns the `RecipeId` that `spawn` takes, and defining a name again replaces it under the same ID. A `RecipeDesc`
is `life`, `looping`, `release` and up to 32 `ParticleLayer`s:

| Layer | Behaviour |
| --- | --- |
| `Burst(Particles)` | every particle at once (the `burst` layer kind) |
| `Stream(Particles)` | particles leaving the anchor while the instance lives (the `emitter` layer kind) |
| `Volume(VolumeParticles)` | particles looping through a box around the anchor: snow, fog motes, ash |

`Particles` is count, life, speed, cone, gravity, drag, size at the start and end of life, and delay, each a plain
field with a default (at most `LAYER_PARTICLES` = 64 a layer). `ParticleStyle` picks the look: a built-in
`ParticleShape` (`Glow`, `Ring`, `Spark`, `Dust`, `Shard`) or a registered texture, `ParticleBlend::Additive` or
`Alpha`, a linear RGBA colour (`None` takes `SpawnParams::color`, so one recipe serves every tint), a secondary
colour and a queue. `RecipeDesc::burst(life, particles)` and `RecipeDesc::ambient(volume)` cover the one-layer
cases.

A volume holds up to 1024 particles in a box of `half_extents` in the anchor's frame. Each drifts at `velocity`
scaled by its own `pace`, sways sideways, wraps to the opposite face when it leaves and fades over the last 8% of
the box before a face, so the wrap never shows. Its place is a closed form of (seed, index, layer age): the box is
full on its first frame, a paused timeline holds it still, and a replay draws the same flakes. A zero half extent
makes a sheet.

`looping` (`"loop": true` in a recipe file) makes an instance outlive `life`: it draws until `Vfx::stop`, or fades
over `release` seconds after `Vfx::release`. Recipe files reach the same layers: `blend` (`alpha` or `additive`) on
any quad layer, and `volume`, `velocity` and `sway` on an `emitter`.

An alpha-blended particle layer sorts as one object, from its anchor, and so draws in one call; particles do not
sort among themselves. All particles count against the frame's quad budget (2112), and what does not fit is counted
in `VfxStats::dropped_quads`.

### 5.5 Time scale and lifetime

- Each instance advances by the scaled dt of its timeline (`world`, `source` rig, `target` rig, `ui`).
- `spawn` returns a handle; one-shots end by themselves. State-bound instances (areas, projectiles, beams, modifier
  auras) are refreshed each frame with `keep(handle, anchor, params)`; an instance not kept for a frame fades out
  over its `release` time.
- `keep` returns a `HandleStatus`. `Live`: the instance took the anchor and parameters. `Stale`: its instance has
  ended (evicted under pool pressure (5.7), stopped, faded out after a release, or past its life), and its slot may
  hold a newer instance, which the handle's generation never reaches. `Unknown`: the pool never issued the handle,
  as with `Handle::INVALID`. A keep that is not `Live` changes nothing and is not recorded. A presenter holding an
  effect this way spawns it again on `Stale`. Until this change `keep` returned `()`; the result is not
  `#[must_use]`, so existing `vfx.keep(..);` statements still compile without a warning.
- A **retained effect** needs no handle bookkeeping: `spawn_retained(recipe, anchor, params, priority)` returns a
  `RetainedHandle`, and the engine keeps the recipe on screen until `release_retained` (fade over `release`) or
  `stop_retained`. Its instance needs no `keep` and outlives the recipe's life like a looping one.
  `update_retained(handle, anchor, live)` moves it and sets its live size, colour and progress, and is optional; it
  returns `Live` until the effect is released or stopped. The instance evicts and is evicted at the given
  `Priority`, or the recipe's when `None`. When pool pressure evicts it, or no slot is free at the call, `update`
  spawns it again from age zero in the first frame with a free slot, after that frame's instances end and before
  the next frame's spawns, and it draws in that frame. There is room for as many retained effects as instances;
  past that, `spawn_retained` returns `Handle::INVALID` and counts a dropped spawn.

### 5.6 Telegraphs and the ground layer

One ground pipeline draws every telegraph, decal, ground marker and area field as an instanced quad with a shape kind:
`circle`, `ring`, `cone` (range, arc), `line` (length, half-width), `dash` (path with arrowhead), `rect`. Parameters:
fill progress (radial or linear sweep for windups), outline width, dash pattern, edge glow, colour by relation
(own, ally, enemy) and accessibility palette. Games supply the shape parameters and can draw aiming previews
through the same pipeline. Decals are flat ground quads.

### 5.7 Budgets

| Item | Native | Web | Over budget |
| --- | ---: | ---: | --- |
| Instances | 512 | 256 | drop by priority: `critical` > `major` > `minor` > `ambient` |
| Analytic particles | 32k | 8-16k | lower emitter rates for `ambient` first |
| Trails | 64 | 32 | oldest first |
| Point lights | 32 | 8 | dimmest first |

A spawn into a full instance pool evicts one instance of a lower priority than its own: the lowest priority, and
among equals the one spawned first. It never evicts its own priority or above; with nothing lower, the spawn is
refused and counted in `VfxStats::dropped_spawns`. `evictions` counts every eviction, and `held_evictions` those of
held instances: ones the presenter keeps with `keep` and has not released, and the instances of retained effects.
`retained_respawns` counts instances spawned again for retained effects.

<!-- ANCHOR: ui-spec -->
## 6. UI (`amper_ui`)

### 6.1 Model

A **retained** tree built from screen documents (or code), with an **immediate** drawing escape hatch for custom
widgets. Screens are a stack with layers (HUD, menus, modal, toast). The game writes a typed view-model every frame;
nodes bind to model slots; layout reruns only for dirty subtrees.

| Piece | Choice |
| --- | --- |
| Layout | `taffy` (flex and grid) over our node arena |
| Text shaping | `cosmic-text` with system fonts off; our bundled fonts only |
| Glyphs | Coverage bitmaps rasterised at the exact pixel size into `R8` atlas pages (2048² native, 1024² web), keyed by (font, glyph, size); page LRU; ASCII and digits for every type style warmed at load; a size first laid out later (a resize, a UI-scale change) gets its number-run metrics at once and its ASCII glyphs 48 per frame, newest size first |
| World numbers | An SDF digit atlas (0-9, `+ - % k`, 64 px, 8 px spread) for damage numbers that scale and pop |
| Fonts | The engine bundles none: a game loads its own files at startup with `Ui::load_font(path)` (selected by family name) or `Ui::load_font_as(name, path)` (selected by a role the game names, such as `display` and `body`), and styles pick one with `font` (6.6). The first font loaded is the default face. The engine's tests use Inter and Noto Sans Arabic from `tests/golden/ui-kit/fonts/` |
| Reference size | 2560×1440, scale `min(w/2560, h/1440) × user UI scale`, pixel-snapped; minimum text 22 px at reference, or the theme's `min_font_size` for a denser HUD. `UiScale::Auto` (opt-in) raises the scale on a small dense screen to about one layout unit per logical pixel and at least `AUTO_MIN_LOGICAL_WIDTH` (400) units across, with `MIN_TOUCH_TARGET` (44) as the touch edge; `SafeArea` insets from the platform's safe area shrink the layout rect, and `Orientation` reports the window's shape |
| Rendering | One uber-pipeline (rounded rect, border, image, 9-slice, glyph, SDF glyph), quads rebuilt each frame into a pre-sized buffer, scissor clipping, one to four draws |
| Motion | Per-node tweens (opacity, offset, scale, rotation, colour) with easing on the UI timeline, started by the game with `Ui::tween`; a style's `transition` blends a node from one state's look to the next by itself (6.6); `reduce_motion` shortens both |

### 6.2 Text in the frame

- A text node reshapes only when its string or style changes.
- Digit fast path: with no OpenType overrides, strings of digits, separators and a short suffix (`1,250`, `12.5s`, `85%`) skip shaping and use a
  per-font advance table, so timers, gold and health change every frame without allocating.
- Shape names when the session starts. Compose the event feed from those runs.
- Fixed-advance digits: in the digit fast path every digit takes the width of the font's widest and sits centred
  in it, so a counter never changes width as it runs. `"tabular": true` in a style gives running text
  (`Gold 1,250`) the same digit width, pushing the rest of the line along; it needs no font feature. Wrapped text
  keeps its shaped widths.

The theme can order fallback faces with `"font_fallbacks":{"display":["body","symbols"]}`.
Register each key and list entry with `Ui::load_font_as` before loading the theme through
`ui.screen_assets()`. Independently loaded assets check aliases when the UI loads the screen.
For text styled with `"font":"display"`, each grapheme uses the first covering face among
`display`, `body`, and `symbols`, then ordinary automatic fallback. Lists do not expand recursively.
Unlisted fonts keep automatic fallback.

### 6.3 Widgets

`box`, `text`, `image`, `nine`, `button`, `toggle`, `slider`, `select` (cycler), `list` (virtualised, keyed),
`scroll`, `text_input`, `progress` (bar and radial sweep), `tooltip`, `custom` (game-drawn through `Draw2d`).

### 6.4 Input, focus and gamepad navigation

- Pointer: hit test top-most interactive node; hover, press, release; drag for sliders and scroll.
- Focus: one focused node per screen layer; focus scopes trap focus in modals.
- Navigation: spatial by default (for a direction, candidates in the scope whose centre lies ahead; score = distance
  along the direction + 2 × perpendicular offset), with per-node `nav` overrides and a default focus per screen.
- UI actions come from the input action map's `menu` context (`ui_up/down/left/right`, `ui_accept`, `ui_back`,
  `ui_tab_next/prev`), so keyboard, gamepad and Steam Input drive menus the same way.
- During a match the HUD is non-modal: pointer events pass through to the game except over interactive HUD widgets
  (shop, scoreboard toggles).

### 6.5 Text input and IME

| Platform | Mechanism |
| --- | --- |
| Native | `NativeIme`, owned by the runtime, sees every window event before the action map. While a `text_input` has focus it types the text the OS layout produced (dead keys included), repeats held keys, applies Backspace, Delete, arrows, Home, End and Ctrl/Cmd+A, moves to the next or previous control on Tab and Shift+Tab, and consumes those presses so no game action fires. Enter and Escape stay with the action map. A key held since before the field took focus (a movement key when chat opens) does not type its repeats, on the web too. `set_ime_allowed(true)` while editing, `set_ime_cursor_area` at the caret, preedit drawn underlined, commit inserted. Ctrl/Cmd+V pastes the system clipboard through `arboard` as one line: control characters and line breaks removed, cut at the field's 1024 bytes. Ctrl/Cmd+C and X copy and cut the field's selection, and do nothing without one. The clipboard opens on the first paste or copy, never at startup; a clipboard that cannot be opened or read is a no-op with one log line. `Headless` keeps its own clipboard (`set_clipboard`, `clipboard`) and never touches the system's. |
| Web | One hidden `<input>` (`WebIme`) takes the keyboard while a field is edited and is positioned over the caret so the browser places its IME window there. The browser's layout, dead keys, IME composition, paste and key repeat edit it; the field mirrors its value and caret, and a field change (the game clearing it) goes back to it. Enter and Escape are tapped into the action map, Tab moves focus, and the canvas gets the keyboard back when editing stops. The canvas's blur when the input takes the keyboard is not the page losing focus. This is the only DOM element the game uses besides the canvas. |

While a text input has focus, the `text` input context suspends the menu context (when it binds `ui_text_accept`
and `ui_text_back`) and the game contexts the caller passes to `MenuActions::set_contexts`. `MenuActions::dispatch`
passes Accept, Back and Tab to the field: `ui_tab_next`/`ui_tab_prev` when the menu context stays on, and the text
context's optional `ui_text_tab_next`/`ui_text_tab_prev` for a pad.

The frame a field starts being edited, the runtime releases the keyboard keys held in the action map
(`Input::release_keyboard`): their key-ups may never arrive, since a browser sends them to the input element.
Holds the game has not seen yet are cancelled, mouse buttons and pads are untouched, and a key stays released
until it is pressed again. `WebIme` does the same whenever it moves the keyboard to its input element.

A field being edited keeps the player's text when the game writes its bound slot with `Model::set_text`, so a
game that mirrors the field through its own copy, a frame late, does not undo typing. `Model::replace_text` is the
write it does take: a game clearing a sent chat line; a field in a list row takes it from the row's model
(`item(list, i).replace_text`). Left, Right, Backspace and Delete step by grapheme cluster, so an accented letter
or an emoji sequence is never split. The focused field scrolls horizontally once the caret would cross its edge; text that fits
is drawn where it always was. Text slots grow
past their reserved capacity; nothing is truncated below a text field's 1024-byte limit.

Scripted clients type through the same routing with `Headless::key`, `Headless::type_text` and
`Headless::window_event` (IME and modifier events), and paste text set with `Headless::set_clipboard`.
A `KeyStroke` names its key with winit's key types, which the engine re-exports as `amper_client::input::keyboard`
(`KeyCode`, `NamedKey`, `Key`, `PhysicalKey`): `KeyStroke::named(KeyCode::Backspace, NamedKey::Backspace, true)` needs
no winit dependency in the game.

### 6.6 Screens in data

Games supply screen, fragment, theme and translation files. A theme defines
colour tokens, the type scale, spacing and focus styles.

```json
{ "screen": "status", "layer": "hud",
  "root": { "text": { "bind": "status.count", "style": "$type.numeric" } } }
```

- `bind` names a model slot the game declared at init (`model.declare("status.count", Kind::Int)`); unresolved names
  fail at load, not in the frame. `@key` is a string from `ui/strings/<lang>.json`.
- `on` emits a named action with the node's list index; `UiCx::actions()` returns them each frame.
- `state_bind` names a Bool slot. While it is true the node takes its style's `selected_background` and
  `selected_colour` (text, for the node and what it contains); nodes whose slot is false keep their own colours.
  The older `ready` colour is for pips: it fills the node while the slot is true, and the text colour fills it
  while false.
- `Ui::hovered()` is the node under the pointer (the topmost control or `interactive` box) and `Ui::node_name`
  its `id`, so a game drives a tooltip panel from one query instead of testing each button's rectangle.
- `custom` widgets are Rust (`trait Widget`) registered by the game: for example, a progress dial.

#### Animating a menu

Set `enter` or `exit` on a screen or inside a widget. The screen supplies the root defaults.
Push starts entry. Pop immediately hands the layer to the screen below and keeps drawing the outgoing
screen until exit finishes. `ui.replace(next)` does both on the incoming layer. Poll
`ui.transition_done(id)` for each screen after `Ui::update`.

```json
{"screen":"options","layer":"menu",
 "enter":{"fade":true,"slide":"bottom","duration":0.3,"easing":"ease_out"},
 "exit":{"scale":0.9,"fade":true,"duration":0.15,"input":"allow"},
 "root":{"box":{"children":[
   {"box":{"enter":{"fade":true,"delay":0.1,"duration":0.2,"stagger":0.05},
           "children":[{"button":{"label":"Audio"}},{"button":{"label":"Video"}}]}}
 ]}}}
```

Times are seconds. Slide travels one safe area width or height toward left, right, top or bottom.
Scale uses the top left corner. Easing accepts `linear` (default), `ease_out` and `ease_in_out`.
A positive stagger applies the animation to direct children in order. A child's own animation takes
precedence and still gets the stagger delay. Any blocking animation (the default) consumes UI events
through the end of that screen's phase. With `allow`, input follows the active stack.
Reduced motion skips delays and caps duration at 50 ms. A new phase restarts from its declared endpoint.
#### Styling a focusable row

Give a theme token a base look and the fields that change in each state.

```json
{"row":{"size":[280,56],"background":[24,31,45],
 "states":{"hover":{"background":[40,54,76]},"pressed":{"background":[16,22,32]},
           "focused":{"background":[36,74,114]},"disabled":{"colour":[128,133,145]},
           "selected":{"background":[26,96,84]}},
 "transition":{"seconds":0.12,"ease":"ease_out"}}}
```

A fragment can use `{"root":{"button":{"label":"Audio","style":"$row"}}}`.
Override a single state on the instance with
`{"fragment":"audio","style":{"states":{"focused":{"colour":[255,220,96]}}}}`.
For list rows, use the same style on the item button or an interactive box.
On enabled controls in the active focus layer, pressed and hover looks take priority over
focus, which takes priority over selection via `state_bind`. Unspecified states fall through.
A change during a blend starts from the current colours. Reduced motion caps the blend at 50 ms.

#### Building a tabbed menu

Each screen starts on tab 0. Activating a button with `tab` selects it and shows matching
`panel` nodes. Other panels leave layout and navigation. Panels still respect their own visibility.
Give equally sized grid cells a fixed size and set `wrap_grid` on their parent to pack rows
from left to right, wrapping as the available width changes.

```json
{"box":{"children":[
 {"box":{"style":{"flex":"row"},"children":[
   {"button":{"tab":0,"label":"Items","style":{"selected_background":[24,96,80]}}},
   {"button":{"tab":1,"label":"Details","style":{"selected_background":[24,96,80]}}}]}},
 {"scroll":{"panel":0,"momentum":true,"scrollbar":true,"style":{"size":["100%",240]},
   "children":[{"box":{"style":{"wrap_grid":true,"size":["100%","auto"],"gap":8},
   "children":[{"for":{"count":40,"nodes":[{"button":{"label":"Item {i}","style":{"size":[128,56]}}}]}}]}}]}},
 {"text":{"panel":1,"text":"Details"}}
]}}
```

Scroll and list nodes can coast after a wheel or drag gesture. Reduced motion skips coasting.
The optional scrollbar shows the visible fraction and position in the node's text colour.
Use wheel or drag on content to move it.

Load `amper_ui::DIALOG_SCREEN` with `DataPath::from_bytes("dialog.json", DIALOG_SCREEN, 0)`.
Push it to dim the screen and trap focus, initially on Cancel. Handle `apply` or `cancel`
and pop the modal layer. Copy `crates/amper_ui/src/dialog.json` to customize the text or actions.
A minimal variant uses the same layer and default focus.

```json
{"screen":"notice","layer":"modal","default_focus":"ok","on_back":"dismiss",
 "root":{"box":{"style":{"size":["100%","100%"],"background":[0,0,0,0.6],"align":"center","justify":"center"},
 "children":[{"button":{"id":"ok","label":"Got it","on":{"activate":"dismiss"}}}]}}}
```
#### Checking text at several window sizes

Screen rules check the result of layout without changing it. A theme or style floor raises the
font size. The screen floor reports sizes below it in logical pixels. `no_truncation` checks
the final text metrics for text box clipping and ellipsis. Both checks default to off.

```json
{"screen":"notice","layer":"menu","min_text_px":16,"no_truncation":true,
 "root":{"text":{"text":"Connection restored","style":{"size":[120,44],"overflow":"ellipsis"}}}}
```

```sh
amper ui-check notice.json 1280x720 390x844 --auto --font body=Body.ttf
```

The native command composes every size at display scale 1 without a GPU. It defaults to reference
scaling and the test Inter face. Use `--auto` for automatic scaling and repeat `--font [ROLE=]FILE`
for production fonts. Supply scalar bindings with `--model sample.json`, for example
`{"title":"Settings","ready":true,"level":2,"volume":0.5}`. Screens needing custom widgets or list
data can use `ui.text_violations()` after composition in their host. Only placed text is checked.
Each failure includes the file, JSON pointer, expansion context and row when applicable.
The command exits unsuccessfully after reporting all failures. Dev builds log a node when
its failure flags change.
#### Exploring the UI gallery

Run `cargo run -p amper_client --example ui_gallery` for an interactive sampler.
Use the pointer, Tab and Enter. Hover Replay motion for a tooltip, edit the mix name,
scroll the keyed list, cycle Stereo, adjust Output and toggle effects. The example uses
sample data and draws a waveform with a custom widget. It plays no audio.

`crates/amper_client/examples/ui_gallery/gallery.json` holds one screen. Its compact class
stacks the queue and mixer below 1150 logical pixels. Its wide class places them side by side.
The cover and track icons are generated at startup. The format badge uses a nine-slice.
The title combines a gradient and shadow, the status glows, the badge has outlined
lettering and the timer uses tabular digits. The effect controls share a parameterized
fragment. Two repeated level bars, a progress track and a radial meter show numeric bindings.

With the layout kit, state styles and screen transitions installed, append `-- --kit` to
switch between Queue and Grid, scroll with momentum, open the confirmation dialog with
Shuffle, and replay a slide, fade, scale and stagger. The base example uses a node tween
for Replay motion. To save both settled frames on a machine with a graphics adapter, run

```sh
cargo run -p amper_client --example ui_gallery -- --capture .scratch --kit
```

Omit `--kit` to capture the base controls. The files are `gallery-1280x720.png` and
`gallery-390x844.png`.

#### Fragments with arguments

A fragment is a node template: `fragments/<name>.json` beside a screen that lists `name` in its `fragments`, or
one a game registers with `ScreenAssets::load_fragment(name, path)`. A node `{"fragment": "name"}` places it. A
fragment can declare parameters, and a reference passes arguments:

```json
{ "params": { "slot": null, "label": "@shop.buy", "width": 160 },
  "root": { "button": { "id": "buy_{slot}", "bind": "shop.price_{slot}", "label": "{label}",
                        "on": { "activate": "buy_{slot}" }, "style": { "size": ["{width}", 64] } } } }
```

```json
{ "fragment": "buy", "args": { "slot": 2, "width": 240 }, "style": { "background": [0.6, 0.1, 0.1] } }
```

- `params` gives each parameter its default; `null` makes it required.
- `{name}` in any string of the fragment, at any depth, takes the argument: ids, binds, action names, text and
  style values. A string that is only `{name}` takes the value whole, so a number, a list or an object stays one
  (`"size": "{size}"`); inside longer text the value must be a string, a number or a boolean. `{name+1}` and
  `{name-1}` add to a whole number. In a property that takes text (`id`, `text`, `bind`, the action names in `on`,
  `nav` and the like) a number or boolean is written as text, so `"id": "{slot}"` is `"2"`. Object keys are not
  filled, and a brace that does not form a placeholder is text.
- The reference's other keys override the fragment root's properties as a JSON merge patch: objects merge, `null`
  removes a key, any other value replaces. A root style named by a theme token is resolved first, so the override
  changes only the fields it gives. An override that is itself a `$token` naming an object merges like that object
  (`"style": "$button.danger"` keeps a root `size` the token does not set), and an override style's own `extends`
  is expanded before it is applied. `children` and `item` cannot be overridden.
- Arguments and overrides are filled in the caller's scope, and a fragment sees only its own parameters, so
  instances do not leak names into each other.
- A missing required argument, an unknown argument, a placeholder nothing fills or a fragment that includes
  itself fails the load. The error names the file, a JSON pointer to the node and how it was reached, for example
  `screens/hud.json: in fragments/buy.json at /root/button (buy): unresolved placeholder {slott}`.
- A fragment without `params` is copied as written, braces and all. To show a literal `{word}` from a fragment
  with parameters, pass the text in as an argument; the filled value is not filled again.

#### Blocks stamped at load: `for`

`for` stamps its `nodes` once per index when the screen loads, in place among its siblings:

```json
{ "box": { "style": { "flex": "row" }, "children": [
  { "for": { "index": "slot", "count": "shop_slots", "nodes": [
    { "fragment": "buy", "args": { "slot": "{slot}" } },
    { "text": { "text": "[{slot+1}]" } } ] } } ] } }
```

- `count` is a number, or the name of one the game sets before loading with
  `ui.screen_assets().set_count("shop_slots", SHOP)`, so the screen does not copy a game constant. At most 4096
  passes.
- `index` (default `i`) is filled from `from` (default 0, also a number or a game count) upward; `{slot+1}` is the
  one-based index. Nested blocks see every enclosing index; a fragment instance inside sees only its arguments.
- A screen's root and a list's `item` must expand to exactly one node.
- `for` costs nothing at run time: the compiled tree holds the stamped nodes. `repeat` is the run-time widget that
  follows a list's length; use `for` for counts known at load.
- `Ui::node_origin(node)` reports where a node was written: the file (the screen, or the fragment's file), a JSON
  pointer to its object there, and the `for` indices and fragments it came through (`row=1 > cell`). A tool can
  use it to show a node's source.

#### Size classes: one screen for every window shape

A screen names the window shapes it adapts to in `size_classes`, an ordered list (or a `$token` naming one in the
theme, so screens share it). A node changes its style or its visibility per class:

```json
{ "screen": "hud", "layer": "hud",
  "size_classes": [ { "name": "desk", "min_width": 600, "min_height": 600 },
                    { "name": "tall", "max_aspect": 1.0 },
                    { "name": "wide" } ],
  "root": { "box": { "children": [
    { "box": { "id": "scores", "style": { "anchor": "top_left", "left": 24, "size": [480, 96] },
               "size_classes": { "tall": { "style": { "left": null, "anchor": "top_center", "size": [360, 120] } },
                                 "wide": { "visible": false } } } } ] } } }
```

- A class holds while every bound it gives holds: `min_width`, `max_width`, `min_height` and `max_height` in logical
  pixels of the whole window (physical pixels over the scale factor, the units of a browser media query),
  `min_aspect` and `max_aspect` (width over height), and `orientation` (`"portrait"` or `"landscape"`). Bounds are
  inclusive; a class with none holds for any window. The screen takes the first class that holds, or none. A
  minimized window (zero width or height) keeps the class the screen wears.
- A node's `size_classes` maps a class name to `style`, merged over the node's own style as a JSON merge patch
  (`null` removes a field; a style named by a theme token is resolved first), and `visible`, which replaces the
  node's own (a literal or a Bool slot). Under a class the node does not name, or under no class, it keeps its
  own look. An unknown class name fails the load.
- The class follows the live window. The UI checks it each layout without allocating; when it changes, the
  screen's nodes swap to the looks compiled for it at load and the screen lays out once. Classes ignore the UI
  scale, so a game can choose its scale from the class without a loop. `Ui::size_class(screen)` names the class
  the current window gives, for any loaded screen; only a pushed screen is laid out, so only it wears the class.
  A subtree hidden while the class or the window size changes, or a screen off the stack meanwhile, is laid out for
  the current window when it shows again, bound positions and sizes and a list's height included.
- Classes change style and visibility, not the tree: a node that moves to another parent in one shape is written
  in both places, each shown only where it belongs. Both copies can keep the id. In a screen with `size_classes`,
  `Ui::node` returns the first copy that the class the window gives does not hide (it, or a node above it, has
  `visible: false` in that class's look), else the first; a binding or a list's row count never makes it skip a
  copy. In a screen without `size_classes` it returns the first node with the id, as it always has.
- The answer is right once the window size is known: after `Ui::set_viewport` or a layout, which the client does at
  the start of every frame. Before that (a game's init, before its first frame) no class is known, and `Ui::node`
  goes by the nodes' own looks, so a `NodeRef` cached then may name a copy the class hides.
- A `NodeRef` names one copy. A game that keeps references to per-class copies asks `Ui::node` again when
  `Ui::size_class` changes, and after its first frame for one it took in init.
- `default_focus` goes to the copy the screen's class shows. When a switch hides the focused node and shows another
  with the same id, focus moves to it; the first layout of a screen loaded before the window size was known counts
  as a switch.

#### Style variations: `extends`

A style object, in a screen or in the theme, can start from theme styles with `extends` and give only what differs:

```json
{ "button": { "base":   { "size": [160, 48], "background": "$colours.ink", "colour": "$colours.ivory" },
              "danger": { "extends": "$button.base", "background": "$colours.red" } } }
```

```json
{ "button": { "id": "quit", "label": "@menu.quit", "style": "$button.danger" } }
{ "button": { "id": "wipe", "label": "@save.wipe", "style": { "extends": "$button.danger", "size": [240, 48] } } }
```

- `extends` is a token or a list of tokens. Each names an object; each patches the one before, and the style's own
  fields patch the result, the same JSON merge patch as an instance override: `states` and other objects merge
  field by field, `null` removes a field. `["$button.danger", "$button.small"]` combines two variations.
- It resolves when the screen loads, so a variation costs nothing at run time. A token that is not an object, or
  an `extends` that is not a token, fails the load.
- `extends` is a reserved key in every object of a theme, not only in styles: the whole theme resolves at every
  screen load, so an object with an `extends` that is not a `$token` stops every screen from loading.
- Without `extends`, a variation is a whole second token (`"style": "$button.danger"` with every field written
  again); with it the theme holds one base and the few fields each variation changes.

#### Limits and errors

Screen data that goes past these limits fails the load with an error that names the file and the node. The theme
is the exception: each screen load resolves the whole theme, and an error found there names only the screen being
loaded.

- A `for` block makes at most 4096 passes, and all the `for` blocks of a screen at most 65,536 passes together,
  counted whether or not a pass makes a node. A block whose count is 0 costs one pass, so every block the load
  visits is counted. A screen expands to at most 65,536 nodes.
- The tree is a root and at most 64 levels below it, and each fragment instance and each `for` block takes a level of its own. One
  file parses at most 128 nested JSON values (about 42 boxes inside each other), so a deeper tree comes from
  fragments.
- Theme tokens resolve at most 24 levels deep. A token reference to an object and that object's own fields each
  take a level, so a chain of `extends` stops at about 11. The whole theme, resolved at each screen load, may expand
  at most 65,536 token references, counting each reuse, and so may each style a node names. Tokens that name each
  other many times over fail instead of hanging the load. Tokens that name themselves, directly or through others,
  are an error that names the cycle: `theme tokens form a cycle: $a -> $b -> $a`.
- Parameter names, `for` indices and placeholder names are a letter or `_`, then letters, digits and `_`. So
  `"slot-id"` is not a parameter name, and `{2}` or `{slot-id}` is plain text. Inside a fragment with parameters or
  a `for` pass, `{name+n}` with an `n` too large for a 64-bit integer is an error.
- A `null` default makes a parameter required, so a parameter cannot default to `null`.
- A fragment node's `size_classes` must name classes that every screen placing the fragment declares.
- Every pass of a `for` shares its template's `pointer` in `Ui::node_origin`; `via` (`i=2`) tells them apart.

#### Size and text overflow

| Key | Meaning |
| --- | --- |
| `size` | Preferred `[width, height]`. Each component accepts a number in reference pixels, a percentage string such as `"50%"`, or `"auto"` |
| `min_size`, `max_size` | Lower and upper size limits, with the same two components and units as `size`. Use `"auto"` to leave a component automatic |
| `shrink` | Nonnegative flex shrink factor. The default is `0`. A positive factor lets a crowded row or column reduce the item along its main axis, down to its `min_size` if specified |
| `overflow` | `"clip"` clips text at the box edges. `"ellipsis"` shortens overflowing text at grapheme boundaries and ends the last visible line with `…` (or `...` if the shaper cannot find that glyph). With `wrap: true`, text wraps at the final box width. Omit `overflow` to retain the existing drawing behavior |

#### Style keys for a painted skin

A style is an object (or a `$token` naming one in the theme). Besides layout, `background`, `border`,
`border_width`, `radius`, `opacity`, `colour`, `font_size`, `wrap` and `focus_ring`, a style takes:

| Key | Meaning |
| --- | --- |
| `font` | A role registered with `Ui::load_font_as` (`"display"`), or a loaded family name (`"Inter"`, with ` Semibold` or ` Bold` for a weight). No `font`, or a name nothing loaded answers to, is the default face (the first font loaded). A glyph the face lacks comes from another loaded font that has it |
| `min_text_px` | Minimum font size in logical display pixels, a finite number from 0 to 256. A style overrides the theme's top-level value. Zero disables the floor. The default is zero. |
| `line_height` | Line spacing as a multiple of the font size, a finite number from 0.5 to 4. The default is 1.2. The UI rounds the result up to a physical pixel. |
| `letter_spacing` | Extra advance between glyphs in reference units (default 0). Applies to wrapping, ellipsis and editable text. Rust callers can use `Ui::set_letter_spacing`. |
| `tile`, `tile_scale` | Set `tile: true` to repeat an atlas image or skin at its native size in reference units. Optional positive `tile_scale` scales the period (default 1). Tiling and nine-slicing are exclusive. Rust callers can use `Ui::set_image_tile`. |
| `blend` | Atlas images, skins and render-target images accept `"alpha"` (default) or `"multiply"`. Multiply modulates the destination colour by the image colour at the image opacity. Rust callers can use `Ui::set_image_multiply`. |
| `rotate`, `pivot` | Clockwise degrees (default 0) about unit box coordinates (default `[0.5, 0.5]`). The skin, image, text and descendants turn together after layout. Pointer hits follow the rotated box. Scroll clips stay axis-aligned around the transformed parent. Rust callers can use `Ui::set_rotation`. A `Motion::with_rotation` tween adds degrees to the base rotation. |
| `mask` | Name of a registered atlas image whose alpha clips the node and its descendants, including render-target images. The image stretches over the node's box and rotates with it. The innermost mask wins. Pointer hits use the rotated box without testing mask alpha. A mask on a zero-size node hides its subtree. Scroll clipping still applies. Register the image before loading the screen. Rust callers can use `Ui::set_mask`. |
| `weight` | Optional integer from 1 to 1000, also spelled `font_weight`. Overrides the weight selected by the family or alias |
| `features` | Object mapping registered four-byte OpenType layout tags to unsigned 32-bit integers, e.g. `{"tnum":1,"lnum":1,"smcp":1,"kern":0}`. Zero disables a feature. An omitted tag keeps its font and shaper defaults. Unknown tags and invalid values fail the load. A face may lack a registered feature. Any nonempty map uses full shaping even for numbers |
| `tabular` | `true` gives digits in running text one width (6.2) |
| `gradient` | `{"from": colour, "to": colour, "angle": 180}`: a two-colour background in place of `background`, under the same `radius` and border. Angles are CSS's: 0 runs bottom to top, 90 left to right, 180 (the default) top to bottom |
| `text_glow` | `{"colour": colour, "radius": 6}` draws a halo behind the shadow and text. The radius is a finite number from 0 to 16 reference pixels. Zero turns it off. |
| `text_shadow` | `{"colour": colour, "offset": [0, 2], "softness": 3}` moves the shadow right and down in reference pixels. The offset defaults to `[0, 2]`. Softness is a finite number from 0 to 16 reference pixels. Zero (the default) keeps the edge hard. |
| `text_gradient` | `{"top": colour, "bottom": colour}` blends between the first and last ink rows of each line, including wrapped lines. The result multiplies the text colour and alpha. Set `colour` to white for the exact endpoint colours. |
| `text_outline` | `{"colour": colour, "width": 2}`: the text drawn eight times round itself at that distance (at most 4), under the text. Eight more quads a glyph: for titles and numbers, not paragraphs |
| `image` | A registered image drawn nine-sliced by `slice` over the background of any node: the node's skin |
| `slice` | The border of a nine-slice in the image's pixels (default 8). The corners keep their size (scaled with the UI), the edges stretch one way and the middle both |
| `tint` | A colour multiplied into an `image`, `icon` or `nine` node's pixels and into the skin `image`. An `image`, `icon` or `nine` node's `colour_bind` (a theme colour named by a text slot) overrides it, so one white icon serves every team |
| `states` | `{"selected": {…}, "hover": {…}, "pressed": {…}, "focused": {…}, "disabled": {…}}`: what changes in that state, each any of `background`, `gradient`, `border`, `colour` (text), `tint` and `image` |
| `transition` | `{"seconds": 0.12, "ease": "ease_out"}` (`linear`, `ease_out`, `ease_in_out`): a change of state blends instead of switching |

The UI applies `min_font_size` in reference units, then scales the font with the layout and user settings.
It multiplies `min_text_px` by the window scale factor and rounds up to a whole physical pixel. It raises
smaller text to that size before measuring, wrapping, fitting and drawing. Line height also sets the height
of numeric runs and text selections. The caret keeps its minimum height of 12 physical pixels.

`Ui::text_metrics(node)` returns `Option<TextMetrics>` for the last composed frame. `font_size`, `measured`
and `available` report the drawn size, final run dimensions and box dimensions in logical pixels.
`truncated` records clipping by the text box or text omitted to fit an ellipsis. The inspector shows
`drawn_px` beside the reference size.

One state applies at a time: `disabled` if the node or a parent is disabled; else `pressed`, falling back to
`hover`, while the pointer holds it; else `hover` under the pointer, then `focused` on an enabled control with active focus, then `selected` while `state_bind` is true. A
state the style does not give falls through to the next, and what a state leaves out keeps the node's own value. A
style with any `states` or an `image` draws no built-in hover and press shading, and a node with a `disabled` state
is not also faded to 45%. Hover reaches controls and `interactive` boxes.

```json
"tile": { "size": [96, 96], "slice": 12, "image": "tile.raised", "font": "display", "tabular": true,
          "colour": [0.92, 0.86, 0.70],
          "text_outline": { "colour": [0.05, 0.04, 0.03], "width": 2 },
          "transition": { "seconds": 0.12, "ease": "ease_out" },
          "states": { "hover":    { "image": "tile.hover" },
                      "pressed":  { "image": "tile.pressed", "colour": [1, 1, 1] },
                      "selected": { "image": "tile.selected" },
                      "disabled": { "image": "tile.disabled", "tint": [0.6, 0.6, 0.6], "colour": [0.5, 0.5, 0.5] } } }
```

```json
{ "nine":  { "image": "panel.frame", "style": { "size": [420, 180], "slice": 24 } } },
{ "icon":  { "image": "icon.ore", "colour_bind": "hud.team_colour", "style": { "size": [32, 32] } } },
{ "image": { "image": "portrait", "style": { "size": [128, 128], "tint": [1, 0.9, 0.8, 0.9] } } }
```

Images are registered by name with `Ui::register_image(name, [w, h], rgba)`; an image node's `bind` (a text slot)
names the picture per frame. A transition runs on the UI clock (`FrameTime::now` given to `Ui::update`), so a
scripted run paints the same frames every time. The frame a state changes on still shows the old look; the
colours then blend and the old and new skin images cross-fade. A change during a blend starts from the look the
node had reached. `reduce_motion` caps a transition at 0.05 s.

### 6.7 World-space UI

`WorldUi` draws in pass 9 from world positions projected through this frame's camera: bars (fill fractions, a
trail, a secondary overlay, segment ticks, colours), numbers (SDF digits with rise, scale-pop and fade curves),
labels and markers, all instanced quads. The game decides layout; the kit provides an overlap-avoidance helper for
bars (candidate slots, first free).
A bar is 172×13 reference px unless `BarOptions::size` gives its width and height.
A frame may submit any number of calls: 1024 are reserved, a larger frame grows the buffers once and they keep
that size. What draws is bounded by the UI's 32,768 quads a frame, which the world UI fills before the screens.
World UI composites far to near, with submission order breaking depth ties. Bar overlap avoidance assigns
slots in submission order before compositing. Bars (including their value text) and labels use scene
occlusion by default. Set `BarOptions::occlude` to `false` or call `WorldUi::label_with` with `false` to draw
through geometry. Numbers and markers default to drawing through geometry and can opt in with
`NumberOptions::occlude` and `WorldUi::marker_with`.

Declare named world label styles in a HUD document's top-level `world_labels` object. Each entry accepts
`font`, `font_size` (22–512 reference pixels, default 22), and `colour` (default white). An `outline`
object takes `width` and `colour`. A `shadow` object takes `offset` (right and down), `colour`, and
optional `softness` (default 0). Width and softness are in reference pixels and must be between 0 and 4.
Styled effects and the label face use the SDF glyph shader, with the shadow drawn first.
Call `WorldUi::label_style` to resolve a name after loading the HUD. In Rust, register the style with
`WorldUi::register_label_style` and set its effects with `WorldUi::set_label_effects`.

Set the theme field `number_style` to a theme token name, e.g. `"number_style":"styles.hit"`.
The token accepts the world label fields above, plus optional `weight` (integer 1–1000)
and `features`. The spellings `size`, `font_weight`, `text_outline` and `text_shadow` also work.
Theme colour replaces the submitted colour. Scale, motion, opacity and occlusion still apply.
Without this field numbers use the first family, 42 reference pixels and the submitted colour.
`WorldUi::set_number_style` overrides the theme with the registered family and retains that
42-pixel size and submitted colour.

Each quad uses its anchor's projected depth. The fragment shader maps output pixels to the scaled scene
depth texture and discards fragments behind opaque geometry. High uses the existing MSAA depth copy
(sample 0), and Medium, including WebGL2, uses the RGB24 depth encoding pass. Both paths use forward Z
and work with the optional depth/normal prepass disabled. A GPU renderer without scene depth draws
world UI as an overlay. `Gpu::None` continues to run without GPU drawing. Screen UI composites over
world UI.

### 6.8 Screenshot tests

Every screen renders headless with fixture models (`tests/ui/fixtures/<screen>/<state>.json`) at 1920×1080 and
1280×800 (Steam Deck), compared with goldens (9.2). The kit has its own goldens for each widget and for text
(ligatures, wrapping, a non-Latin player name).

### 6.9 Live reload and the inspector (`dev`)

Both sit behind `amper_ui`'s `dev` feature, which `amper_client`'s `dev` turns on; a build without it has neither.
Live reload is native only (the web build has no watcher). The inspector also works in a web dev build.

**Live reload.** `InitCx::watch_ui(dir)` turns on `Ui::set_live_reload` and watches `dir` with the asset watcher
(9.5). Call it before loading screens: from then on the UI records where each screen came from, meaning its own
file and every theme, strings and fragment file it read, whether the loader found them beside the screen or the
game handed them over through `Ui::screen_assets`. At frame start the runtime passes each changed file to
`Ui::file_changed` and calls `Ui::reload_settled`, which reloads once every pending file has been unchanged for
`RELOAD_QUIET` (0.1 s of UI time), so a file an editor truncates and then writes is read once, whole. The runtime
logs each rebuilt screen (info) and each failure (warn), a failure again only when its text changed. Without the
client shell, `Ui::reload_files(&paths)` reloads at once and returns a `UiReload` with the screens rebuilt and the
failures.

A changed file rebuilds every screen that read it, in place (same `ScreenId`, same stack position), so a theme
change rebuilds every screen on that theme. The theme, strings and fragments the UI hands to screens loaded later
are read again too, whether or not a loaded screen reads them yet. A rebuild expands fragment arguments, `for` blocks and `extends` from the files again; a `for` count
set with `ScreenAssets::set_count` keeps the value the screen was loaded with, and the screen wears its size class
at once. Across a rebuild:

| Kept | How |
| --- | --- |
| Model values | The model is not part of the tree; bound values show at once |
| Node references | A node whose `id` is still in the screen keeps its `NodeRef`, so references the game holds, hover and an inspector pin stay valid |
| Focus | Kept when the focused node's `id` is still there; otherwise the screen's default focus |
| Scroll offset, slider value, text field | By `id`; a text field keeps its text, caret, selection and composition. A slider, toggle or select value carries only to a widget of the same kind |
| What the game set | `set_rotation`, `set_mask`, tweens, `set_image_tile`, `set_image_multiply`, `set_letter_spacing`, by `id` |

Where an `id` repeats (a fragment used twice, a node written once per size class), nodes also match by how
many before them share it. Nodes without an `id`, and list rows, start afresh.

A file whose `screen` name changes loads that screen beside the old one: a new screen (or a loaded screen of that
name that no file provides, replaced), with nothing carried across, reported in `UiReload` under its new name and
id. The old screen stays as it was, on the stack if it was there, and is no longer reloaded from the file. A file
that now names a screen another file provides is refused, since loading it would replace that screen and drop its
state: the screen being rebuilt fails ("a.json now names screen c, which c.json already provides"), and both
screens, the files they reload from and their state stay as they were. Only the name is read first, so nothing is
replaced before the refusal. A screen is listed at most once in `UiReload`.

A file that does not parse or validate leaves the screen as it was. The error goes to the log, to
`Ui::reload_errors` and to a red notice at the bottom left of the UI, which takes no input; a notice taller than
the window keeps its top, the header and the first errors, on screen. While anything is in error, a change to any
file ending in `.json`, in any case, tries it again (other files, such as an editor's swap files, do not), and a
theme, strings or fragment file that failed to read is read again on every try, so the error stays until every file
reads cleanly, a file since deleted included. Failed files are tracked by the path they were loaded from, so a path
through `..` or a linked folder still matches once the file is gone. The next good load clears the error and the
notice. A theme, strings or fragment file the UI holds itself (`Ui::screen_assets`) that fails to read keeps what
was last read from it and fails under the name `(ui assets)`, in `Ui::reload_errors`, the notice and
`UiReload::failed`, until it reads cleanly; a screen that reads the same file fails under its own name too. A screen whose first load fails never got a `ScreenId` and is not
watched: the game loads it again once the file is fixed.

**Inspector.** `Ui::set_inspector(true)` turns it on. The engine binds no key to it; a game binds its own (the
`ui_live` example uses F2). While it is on:

- The node under the pointer is outlined in cyan as it is drawn, turned with it, with the part its clip lets
  through shaded; a clip narrower than the window gets a magenta outline. A press pins the node (orange), and a
  press on the pinned node or on nothing lets it go. `Ui::inspect` pins from code and `Ui::inspect_parent` steps up.
- A panel at the top right (top left when the node is there) describes the pinned node, else the hovered one: `id`,
  widget, screen and its size class, the file and JSON pointer `Ui::node_origin` gives (`/root/box/children/1`),
  the `for` passes and fragment instances it came through (`i=2 > cell`), list row, rect in physical pixels, rotation in degrees including its ancestors', clip,
  mask (its own or inherited), opacity, style after theme tokens resolve, each bind with the slot or row field it
  reads and its value now, the actions it emits, and its parents. A press on a parent's line pins that parent.
  `Ui::node_info` returns the same as a `NodeInfo`.
- `Ui::pick` finds the node: the same geometry as hit testing (rotated box, scroll clips and offsets, opacity above
  zero, mask alpha not tested), but any node, including labels, images and plain boxes. It skips tooltips and
  ignores modal scope.
- The inspector takes every press. `Ui::input` reports `Press` and `Release` consumed and does not act on them,
  and `Ui::pointer_captured` and `Ui::captures_pointer` are true while it is on, so no control is pressed or
  clicked and a game that sends clicks to the world when the UI does not capture them sends none. Pointer moves
  pick for the inspector instead of hovering controls, but `Ui::input` reports `Pointer` and `PointerLeft` as it
  would with the inspector off. So `MenuActions::dispatch`, which returns whether the UI took any of the frame's
  pointer, wheel or menu input (games read it as "the pointer is over the UI"), returns what it would without the
  inspector, and a game that gates its keys, hover or wheel on it sees no change; in a frame with a press or a
  release it returns true, as for a click on a button. Turning the inspector on drops the UI's hover and press. `Scroll`,
  navigation, `Accept`, `Back`, `Tab` and text editing reach the UI as before. Input the game reads from its own
  action map, not through `Ui::input`, is untouched.
- It paints through the UI's paint list after the screens: no pipeline and no draw of its own. Turned off, it
  costs one check a frame, paints nothing and allocates nothing.

#### Scalable icons

Register a top-down linear RGBA8 distance field with `ui.register_msdf("star", [64, 64], &pixels, 4.0)?`.
The last argument is the full encoded distance range in source texels. Supply RGB distances with positive
inside and the contour at 0.5. Alpha is ignored for drawing. Keep padding around the contour and preserve
the aspect ratio. Use an ordinary image node and set its style `tint` for colour and opacity.
The shader recovers coverage at the laid-out pixel size. For a raster fallback register ordinary RGBA
under the same name first. Failed MSDF registration preserves it and a later `register_image` restores
raster drawing.
#### Unit nameplates

Register a name with `WorldUi::register_text` and a style with `register_label_style` once.
Each frame submit `world.nameplate(head, &bar, name, style, camera_position, 12.0..30.0)`.
The anchor is the top centre of the health bar. The name sits below it. Both use scene depth.
Alpha falls linearly from full at 12 world units to zero at 30. Off-screen anchors are skipped
before layout. Plates share the world UI atlas draw. If any part touches a screen UI quad the
whole plate is suppressed. Bounds are conservative, including transparent areas of images.
Ordinary `bar` and `label` submissions keep their original compositing behaviour.

#### Sprite sheets and nine-slice frames

Use a registered atlas image with equal cells in row-major order. Both axes must divide evenly
or drawing skips the image. This example plays six frames forward and backward.

```json
{"nine":{"image":"pulse","style":{"size":[160,48],"slice":6,
  "sheet":{"columns":3,"rows":2,"frames":6,"fps":12,"loop":true,"ping_pong":true}}}}
```

The first animated paint after a screen push starts the shared clock. Both flags default to false.
One pass holds the last frame, or the first after returning in ping-pong mode. Turns do not repeat
endpoints. Use `image` for a single stretched quad. With `nine`, `slice` is the source corner
size in texels and the destination corner size in reference pixels, capped at half the smaller
dimension. Omit `sheet` for a static frame. Tiling and sheet playback are exclusive.

<!-- ANCHOR_END: ui-spec -->

<!-- ANCHOR: audio -->
## 7. Audio (`amper_audio`)

| Item | Rule |
| --- | --- |
| Backend | `kira` (cpal natively, Web Audio in the browser) |
| Buses | Master limits the mix (threshold 0.708, ceiling 0.891, attack 0.5 ms, release 120 ms). Settings control Master, Music, Sfx, Voice and Ui. Register additional buses in Rust or the sound bank. |
| Sound bank | A game-supplied JSON file maps id → files (variants), volume, pitch range, bus, `limit` (concurrent instances), `retrigger` (merge window, e.g. 0.05 s for impacts), `class` (`critical`, `important`, `normal`, `ambient`) |
| Voice pool | Fixed: 64 voices native, 32 web. When full, steal the lowest class, then the quietest (current gain after distance, bus sliders and ducks), then the oldest; the stolen voice fades out over 5 ms. Per-sound limits apply first. A voice stopped with a fade keeps its slot until the fade ends; if every free slot is fading, a new cue takes one: on another bus if it can, which leaves that fade alone, else the one nearest its end, which then fades out within 5 ms. |
| Spatial | Equal-power pan from the listener-relative x on screen; distance attenuation curve from data; listener at the camera focus. A cue on a rig starts in the frame's spatial update, at that update's gain and pan. |
| Ducking | Rules from data: `{ "when": "class:critical", "duck": "sfx", "db": -6, "attack": 0.04, "release": 0.45 }`. A bank's `ducking` section replaces the rules and keeps ducks in progress; a bank without one leaves them alone. |
| Footsteps | Optional hook: with `set_footstep_surface` and `set_footstep_cue` set, `FootContact` events from anim → `footstep(rig, foot, speed)` → sound set by the rig and ground surface, which the game supplies as a lookup. Unset, the events are ignored. |
| Hit-stop | Audio is never held; sounds already playing continue (`hit-timeline.md`). |
| Web unlock | The `AudioManager` is created on the first pointer or key gesture (browsers start Web Audio suspended). Before that, one-shots are dropped (`expired_before_unlock`); loops and the last music request are held and start once the context runs. The context can stop again later (a call, an app switch, a device change): its state is read every frame, and while it is not running the mixer behaves as before the unlock, except that one-shots already playing are cut so they cannot all sound late when it resumes (`dropped_while_suspended`). A stopped context is asked to resume once a second, and at once by the next gesture. |
| Music | Streamed natively on kira's decode thread. On the web, which has no such thread, packets are decoded on the main thread into a 65,536-frame buffer per lane (1.37 s at 48 kHz) that kira's mixer plays; a 100 ms browser timer and every frame top it up, so music continues while no frame runs (a hidden tab, whose timers browsers slow to about one a second). A main-thread stall longer than the buffer still interrupts it; the music then fades out and back in over 256 frames. |
| Focus | Optional mute when unfocused (setting) |
| Suspend | `Audio::set_suspended(true)` silences the master bus while the app is in the background; clearing it restores the sliders and the focus mute. With a native sound device, voices, loops and music keep their place, also when the device plays on, so a resume continues rather than restarts. If the game runs frames meanwhile, one-shots end after a second. In a browser they go on unheard while the audio context runs. |

Games choose which music track and voice line to play.

### UI feedback

Set `ui_sounds` in a theme, or `sounds` on a screen or node. Each event takes a bank cue.
A node overrides its screen, which overrides its theme, one event at a time.

```json
{"button":{"id":"accept","sounds":{
  "hover":{"sound":"soft","min_interval":0.08},
  "press":{"sound":"click","volume":0.7,"pitch_jitter":0.04}
}}}
```

The client plays `hover` on entry, `press` on pointer down or keyboard activation,
`error` on a disabled press, `focus_move` on focus change, and `value_tick` on a changed
control value. A stack push or pop uses the root's `open` or `close`. Load the named bank
cues on the UI bus. Missing cues are silent. Linear volume defaults to one. Symmetric
fractional pitch jitter (below one) and the minimum interval in unscaled seconds per
declaration default to zero. The UI retains the first 128 events between drains and
allocates no frame storage for them. Standalone hosts call `Ui::drain_sounds` after input.
### Music timing and layers

Call `audio.music_on(Some(next), 1.0, 120.0, Boundary::Bar(4))` to crossfade over one
second at the next four-beat bar. Use `Boundary::Beat` for the next beat. The current
track's start is beat zero. The returned deadline uses unscaled seconds. Playback starts
on the first frame at or after it, subject to decoding and browser unlock. An immediate
`music` command cancels the request. With no current track, playback starts immediately.

For synchronized input to multiple intensity layers, start predecoded music cues
(`"stream":false`) in the same frame with `music_stem(pad, 0.2, 0.8)`. A stem loops
independently in a regular voice slot until stopped or stolen. Its linear gain rises
from zero at 0.2 to full at 0.8. Ramp the shared parameter with `set_intensity(0.9, 1.5)`.
Stems persist across track changes. Use the returned voice handle to fade them out.

`duck_music(Some(Bus::Voice.into()), 0.35, 0.1, 0.5)` lowers music to 35% over 100 ms
while dialogue voices are active and restores it over half a second. Any bus can drive
this rule, including its children. The strongest duck applies alongside existing rules.
### Voice policies and mix snapshots

Cue limits reject excess plays by default. Set `"limit":3,"steal":"oldest"` or
`"steal":"quietest"` to replace one instance. Pair `set_voice_limit` with
`set_bus_steal(Bus::Sfx, Some(Steal::Quietest))` for a family quota. Explicit policies
ignore priority. At simultaneous limits the sound policy chooses a victim inside the
full bus. Without a bus policy the priority rules still apply to bus-only steals.

Set `"no_repeat":true` to vary files even with a constant seed. Only accepted voices
advance the sequence. A cue needs two distinct files to avoid immediate repeats.
For world and rig voices, `"attenuation":{"near":2,"far":40,"exponent":1}` sets distance
falloff. `set_occlusion(Some(Box::new(trace)))` multiplies this by the transmission
returned by `trace(listener, source)`, from zero for blocked to one for clear.

Store a slice of `BusMix` entries per state, for example a paused mix containing
`BusMix { bus: Bus::Sfx.into(), gain: 0.4, low_pass_hz: 900.0 }`.
Call `audio.snapshot(paused, 0.3)` to interpolate gain and one-pole cutoff from the
current mix over 300 ms. Gain ranges from zero to one and multiplies the slider.
Cutoff ranges from 20 Hz to 24 kHz (bypass). Omitted buses return to a gain of 1 and their configured cutoff.
Use `audio.snapshot(&[], 0.3)` to clear all overrides, including during a transition.

Register buses at init with `Audio::register_bus` and look them up with `Audio::bus("impacts")`.

```rust
let impacts = audio.register_bus(
    BusSpec::new("impacts").parent(Bus::Sfx).voice_limit(6).gain(0.8),
)?;
audio.set_bus_volume(impacts, 0.5);
```

Omitting the parent puts the bus under Master. A bus's gain, slider, ducking and voice limit
apply to its entire subtree. Master mute applies to the whole tree. `bus_volume` reports the
local applied gain, and the mixer multiplies it by the gain of every ancestor. The registry
holds 64 buses including the five built-ins. The built-in `Bus` variants still work wherever a
`BusId` is accepted. Use `mixer_buses()` for slider IDs, specs and current positions.
Register your own buses for game-specific mixes.

Cues name a bus with `"bus": "impacts"`, and ducking rules use the same names. A wrapped bank can
register buses in a `buses` array alongside `sounds` and `ducking`. For example,
`{"name":"impacts","parent":"sfx","voice_limit":6,"gain":0.8}` declares the bus above.
Optional `volume` sets the slider from zero to one. Optional `low_pass_hz` sets the cutoff from 20 to 24000 Hz.
List parents before children. A bank that loads again reuses a bus it declared before when the
parent is the same; a name already registered under another parent is a load error. Declare a name only once per bank.
Reloads validate all settings but keep the original gain, voice limit, initial volume and cutoff.
The current slider position survives reloads. Unknown cue, ducking target and parent bus names are load errors.

### Checking audio assets

Run `amper audio-check .` from a project root to check each `sounds.json` recursively,
or `amper audio-check data/audio/bank.json --scan .` for a single bank. Each bank must
declare the custom buses it uses. The checker resolves relative asset URIs and decodes
each distinct file in memory without opening an audio device. It prints the absolute
sample peak and a K-weighted integrated LUFS estimate with 400 ms blocks, 100 ms hops
and absolute and relative gates. Short clips use their actual length. Silence reads
`-inf`. Peaks at or above 32767/32768 flag possible clipping. This measures samples
and excludes intersample peaks and playback gain.

Invalid banks, missing files, decode errors and clipping produce a nonzero exit.
Unused names warn only. The scan looks for literal strings in JSON values, source
and configuration files under the input directory or `--scan`, skipping bank files,
symlinks, hidden directories, `target` and `node_modules`. Dynamic references may
be missed and unrelated matching strings can suppress warnings.

<!-- ANCHOR_END: audio -->

## 8. Input and shell

### 8.1 Action maps (`amper_input`)

- The engine's action-map schema defines actions of kind `button`, `axis1`, `axis2`, grouped in
  contexts with priorities (`menu`, `match`, `text`, `spectate`). Bindings per device class (keyboard/mouse,
  gamepad), several per action.
- `ActionState` per frame: held, pressed (count since last frame), released, axis values. `TickLatch` for predicted
  ticks (2.3).
- Move: WASD or left stick (radial dead zone, inner 0.15, outer 0.95, from data), camera-relative.
- Aim: the cursor's ground point (ray against the ground plane through last frame's camera), or the right stick as a
  direction times the ability's range, which the game supplies.
- Rebinding: `rebind(action, slot, binding)` with conflict detection inside a context; bindings saved in settings;
  `reset_defaults()`.
- Last-used device switches prompts and cursor visibility.
- Chords: a press goes to one binding of the control, the one with the most held modifiers; of two with equally
  many (`Shift+KeyQ` and `Control+KeyQ`, both held) the action earlier in the file takes it.
- Handoff: when a control that is already held gets a new owner (a context switches on or off, a rebind or
  reset moves the binding, or a Steam Input action set changes), the new owner's `handoff` decides what the
  hold does. `"release"`, the default, ignores it until the control is released and pressed again, so a key
  still down from the last screen never casts, buys or accepts. `"carry"` lets the hold drive the action at
  once, with its current value and no press edge: for movement, aim and other actions that read the held
  state. The hold goes to the one binding a press would take (modifiers as for chords). If it ends before a
  consumer has seen it (the frame state or the tick latch), that consumer sees no release either; once seen,
  it ends with an ordinary release, and losing focus ends it as it ends any hold. `Input::set_handoff` sets
  the same policy from code, for the next change of owner.

  ```json
  "match": {"priority": 10, "active": false, "actions": {
    "move_right": {"kind": "button", "handoff": "carry", "bindings": [
      {"device": "keyboard_mouse", "control": "KeyD"}
    ]},
    "move": {"kind": "axis2", "handoff": "carry", "bindings": [
      {"device": "gamepad", "control": "LeftStick"}
    ]},
    "cast_q": {"kind": "button", "bindings": [{"device": "keyboard_mouse", "control": "KeyQ"}]}
  }}
  ```

  With D and Q held through "Lock In" (the game turns `match` on), the first match frame has `move_right` held
  with `pressed == 0`, and `cast_q` stays idle until Q is pressed again.
- Touch: the first finger down is the pointer. It places the cursor and holds `MouseLeft` until it lifts, so a tap
  clicks; other fingers are ignored meanwhile, and a cancelled touch clicks nothing. A browser reports touches
  only this way, so the page must set `touch-action: none` on the canvas.

### 8.2 Gamepads and Steam Input

Native gamepads use gilrs (XInput, evdev, IOKit). Web controllers use the Gamepad API. Both support hot-plug and
standard mappings. Steam can present controllers as XInput-style pads. See [Steam Input](steam-input.md) for
action manifests, action sets and glyphs.

### 8.3 Cursor

OS hardware cursor with custom images (winit `CustomCursor`, native and web), so the cursor adds no frame of
latency; states for the reticle (default, active, disabled). Confined to the window in fullscreen and, by
setting, in matches: the game reports a match with `Input::set_in_match`, and until it does the setting applies
everywhere. Where the window system has no confined grab (macOS, the web) or refuses one for now, the cursor
stays free and the request is retried each frame. Hidden while the gamepad is the last-used device.

### Lifecycle (suspend and resume)

| Event | What the shell does | What survives |
| --- | --- | --- |
| winit `suspended` (Android surface destroyed, iOS resign active, web pagehide into bfcache) | Stops presenting and the frame loop, drops the frame's surface texture, releases the surface, silences the mixer, pauses the frame clock, then calls `Game::suspended`. On Android the window goes too. | Device, queue, renderer, pipelines, assets and game state |
| winit `resumed` | Makes a surface for the window the platform gives back (a new one on Android), configures it, restores audio and the clock, then calls `Game::resumed`. Game init does not run again. | the same, plus the game's saved state |
| memory warning (iOS, Android), in the foreground or the background | Frees the main view's buffers, the shadow atlas of the local lights, the working buffers of render targets, particle storage and idle decoded sounds, then calls `Game::memory_warning`. Submits no graphics work. The next frame makes the buffers again. | Models, textures, pipelines and the pictures of render targets. Effects that build up over frames start over. |
| browser tab hidden (`visibilitychange`) | Not a suspend: frames, audio and the net session behave as before this change (see Web visibility). | nothing |
| browser tab shown | Resumes as above. | |
| during startup | A suspend before the game exists drops the half-made surface request; the resume builds one for the window that is here. | settings, the game factory |

`Game::suspended` is where a game pauses its network session and saves:

```rust
fn suspended(&mut self, _cx: &mut ShellCx<'_>) {
    self.session.pause();
    self.save_progress();
}
```

Redundant events do nothing: each hook runs once per real transition. Audio is silenced with
`Audio::set_suspended`, which leaves the game's mute setting and the bus sliders intact for the resume. The
automatic backend is D3D12 with a Vulkan fallback on Windows, Metal on macOS and iOS, Vulkan with a GL fallback
on Android, and Vulkan on other native targets.

### 8.4 Settings (`amper_client::settings`)

Stored as JSON: native in the platform config directory (`dirs`), web in `localStorage`.

| Group | Fields |
| --- | --- |
| Display | backend (auto, D3D12, Vulkan), window mode (windowed, borderless, exclusive), monitor, resolution and refresh (exclusive), present mode, frame cap, frame latency (1 or 2), render scale or dynamic, quality preset and its rows (3.8). Display changes revert after 15 s unless confirmed. |
| Audio | master, music, sfx, voice, ui volumes; mute when unfocused |
| Input | bindings per context and device; stick dead zones |
| UI | UI scale, language |
| Accessibility | reduce motion, screen shake (0-100%), flash intensity (0-100%) |
| Game | An opaque JSON object owned by the game |

The shell passes the saved document and decoded preferences to `Game::migrate_settings`
before initialization. Use it to import legacy keys into `Settings::game`. Saves
keep unknown fields outside that object. The game decides when to request windowed
cursor confinement through `Game::lock_cursor` and `Input::set_in_match`.

### 8.5 Window, present modes, frame cap

| Setting | Values | Notes |
| --- | --- | --- |
| Window mode | windowed, borderless fullscreen, exclusive fullscreen | winit `Fullscreen::Borderless` / `Fullscreen::Exclusive(VideoModeHandle)`; web: the Fullscreen API on a user gesture |
| Windowed resolution | width × height in physical pixels | The window opens at that size and keeps it when the scale factor changes (a Wayland compositor announces its scale after the window opens; a window dragged to an output with another scale), as it keeps a size the player dragged it to. If 0.5 s after a request the window is at another size (more than one logical pixel off), the settings take the size the window system gave and `DisplayApplied::fallback` is `WindowSizeRefused`. A window without a resolution opens at a logical 1280×720. |
| Present mode | Fifo (VSync), FifoRelaxed, Mailbox, Immediate, AutoVsync, AutoNoVsync | falls back in that order of similarity when unsupported; the effective mode is shown (the spike's report) |
| Frame cap | off, 60, 120, 141, 144, 165, 240, custom | for VRR: refresh minus 3; native only (the browser paces with requestAnimationFrame) |
| Still menus on phones | 30 frames per second while the automatic cap is on | after two seconds outside a match without a scene, target, effect, UI animation, edited text field, controller, loading or change in the interface; any window event returns to the full rate for the next frame, without waiting for the low rate's deadline; `Game::slow_still_menus` turns it off |
| Frame latency | 1 (default), 2 (throughput) | `desired_maximum_frame_latency` |
| Defaults | dev PC: borderless, Fifo, latency 1; Steam Deck: fullscreen 1280×800, Medium, cap 60; web: Low on WebGL2, Medium on WebGPU | |

The Windows binary has no console window (`windows_subsystem = "windows"` in release); logs go to a file in the
user's data directory; a panic writes a report there.

### 8.6 Camera (`amper_client::camera`)

Generic top-down follow camera: perspective or orthographic, pitch, distance, follow smoothing, travel lead
(lookahead seconds, max lead), cursor bias, dead zone, bounds, and trauma shake on the camera timeline scaled by the
accessibility setting. The game supplies camera parameters. `screen_to_ground` and `world_to_screen` support input
and world UI. Screen px/s goes to the frame trace.

### 8.7 Steam and platforms (`amper_platform`)

| Feature | Steam (native) | Web | Desktop without Steam |
| --- | --- | --- | --- |
| Init | `Client::init_app(480)` in development; with the owner's app id, `restart_app_if_necessary` then `Client::init()` | | |
| Callbacks | `run_callbacks()` in phase 2b | | |
| Overlay | `GameOverlayActivated`: the game keeps rendering (the overlay needs frames), suspends game input, shows the cursor. `activate_game_overlay(page)`. Works on the native D3D12/Vulkan present with no flags. | | |
| Achievements and stats | `unlock(id)`, `set_stat`, then `store_stats()` (batched, at most once a second, and at match end) | no-op | no-op |
| Rich presence | `set_presence(key, value)` (app 480 cannot show custom `steam_display` tokens; the real app gets a localisation file) | no-op | no-op |
| User | persona name and Steam id | | |
| Steam Deck | `is_steam_deck()` (Steam utils, or `SteamDeck=1`) for defaults | | |
| Web visibility | | `visibilitychange`: hidden tabs stop requestAnimationFrame; the net session keeps its connection and recovers with a keyframe when visible (netcode 4.7) | |

Ship the game's executable and Steam runtime library (`steam_api64.dll` on Windows, `libsteam_api.so` on Linux).
Use `steam_appid.txt` during development.

### 8.8 Web build

Two wasm builds (WebGPU and WebGL2) chosen at load by `web/index.html` (a few lines of hand-written JS: check
`navigator.gpu` and request an adapter, else WebGL2), plus the ~13 kB wasm-bindgen glue. Everything else is Rust:
assets through `fetch` with progress, `.zpak` names content-hashed and served immutable, settings in
`localStorage`. The WebGPU prototype measured 0.36 MB of code with Brotli.

## 9. Testing and agent iteration

### 9.1 Headless modes

| Mode | GPU | Used for |
| --- | --- | --- |
| `gpu: None` | none | motion gates (4.6), presenter tests, UI logic and layout tests, zero-allocation of non-render phases. Nothing draws, but the UI is laid out at `HeadlessConfig::size` every frame, so `Ui::node_rect`, hit-testing and `Ui::hovered` work from the second frame on. With or without a GPU the layout follows `game.ui()`: a pass that writes a slot (a `visible` flag, a text) reads the rects that follow from it in the next pass, or in the same pass after its own `Ui::layout(size)`. |
| `gpu: Lavapipe` | Vulkan on Mesa llvmpipe (the sandbox's ICD) | golden screenshots, the full-frame allocation gate, pipeline prewarm gate |
| `gpu: Gl` | GLES on llvmpipe (surfaceless EGL), `WGPU_BACKEND=gl` | the WebGL2-limits golden set (3.10) |
| `gpu: Any` | the machine's GPU | lead runs: budgets on the dev PC, Windows, Steam Deck |

`Headless` drives the real frame with a fixed or scripted clock, scripted input (`ScriptedInput`: actions and
cursor per frame; a scripted hold lasts until a later frame releases it or its own context turns off, so
frames can be sparse), and returns screenshots and traces. A GPU-backed run follows
`HeadlessConfig::app.keep_model_pixels` like the windowed client: after a model's complete upload it drops
the CPU texture pixels unless the game sets the flag. With `gpu: None` nothing uploads, so pixels stay.

The **recorder** (`amper_client::testing::Recorder`) wraps the present-phase subsystems and logs every call (VFX spawn
with recipe and anchor, sound, clip play with alignment, hit-stop, camera kick, world UI). Presenter tests assert on
the log ("a contact event on a rig spawns the contact recipe at the victim's chest, holds the victim's timeline
50 ms, kicks the camera"), with no renderer. The API stubs (10.3) ship the recorder first. It holds 4096 calls. Then it
prints a line and drops every later one until `clear`, and `dropped` counts them.

A scene call records what the instance draws with as well as the look the caller passed:
`SceneCall::Mesh(model, xf, look, payload)`, `SceneCall::Skinned(model, lod, rig, look, payload)` and
`SceneCall::Billboard(model, mode, xf, look, payload)`. The payload is `look.payload()` unless the game packed its own
rows for a custom material (`mesh_with_payload`, `skinned_at`, `attach_mesh`), so a test of a game whose shader reads
its own packing asserts on the payload, not on a look that could not carry it.

A scripted run moves the mouse with `ScriptedInput::set_cursor_pixels(frame, pixels)`, in physical pixels of the
frame. It goes through `Input::queue_cursor`, the call a window's `CursorMoved` makes, and stays until moved again.
The UI hovers what is under it, a scripted press of the game's pointer action clicks it, and the frame's ground
point is the one under the cursor unless its `ScriptFrame` gives a `cursor_ground`. The practice example's headless
test clicks a HUD button this way with no GPU and no allocations.

### 9.2 Golden screenshots

| Suite | Owner | Content | Size |
| --- | --- | --- | --- |
| `tests/golden/render/` | C2 | skinned models in idle at a fixed time, red and blue team, hit flash peak, dissolve 50%, rim; terrain, props, shadow; MSAA on and off; render scale 0.7; the WebGL2 set on GL | 640×360 |
| `tests/golden/vfx-engine/` | C5 | each layer kind and telegraph shape at three ages | 640×360 |
| `tests/golden/ui-kit/` | C6 | each widget, text cases, focus ring | native size |

- **Comparison.** A pixel differs when any channel differs by more than 8/255. Pass when differing pixels are at most
  0.2% (UI), 0.5% (3D), 1.5% (VFX), and no 8-connected cluster of differing pixels exceeds 64 px (UI) or 400 px (3D).
- **Reference backend.** Goldens are lavapipe Vulkan. The GL set uses its own goldens with 3x the tolerance. Real
  GPUs run the suites as smoke tests (non-blank, no validation errors), not comparisons.
- **Stability.** Fixed clock and seeds, analytic particles, dynamic resolution off.
- **Blessing.** `z golden --bless <suite>` rewrites goldens; a worker blesses only its own suite and says so in its
  report with before/after images.

### 9.3 Frame and motion traces

| Trace | Columns | Where |
| --- | --- | --- |
| `frames.csv` | frame, start (real wall clock), logical clock time, input sampled, per-phase ms (1-9), present return, GPU ms (where available), draws, instances, particles, UI quads, allocations per phase, pipelines created, buffer growths, render scale, camera px/s | `capture/trace.rs`; on in dev and tests, off at runtime in release unless `--trace` |
| `summary.json` | p50/p99 per phase, late frames (> 1.5 × the target interval), startup times, adapter, effective present mode, GPU memory on exit | same, matching the spike's format |
| `bones.csv`, `motion.json` | 4.6 | `amper_anim::trace`, `amper_tools::motion` |

**Heap log.** With `heap-scopes` and a global `heap::Scoped` allocator, `heap::report()` captures one
snapshot before formatting. It lists nonzero named scopes by descending live bytes, breaking ties by name,
then `unscoped` (the snapshot's `other` row) and `total`. Prefix overhead is excluded. The structured
snapshot keeps its existing order and keys.

**The latest frame.** `Headless::frame_stats()` returns the renderer's `FrameStats` for the latest stepped frame
(draws, instanced draws, pipeline and bind-group switches, state calls, upload bytes, kept jobs, CPU ms per stage)
with tracing off, so a long run reads it every frame without sizing `trace_capacity` for the whole run. It is all
zero without a GPU and for a frame that drew nothing. The trace rows carry the same value as `FrameRow::render`.

**Heap attribution.** With `heap-scopes` and the scoped allocator, direct data reads and sidecar parsing
charge assets, and palette and rig storage charge animation. Existing shared buffers keep their allocation tag.
`Snapshot::unscoped()` aliases the `other` row. Count it once. The native embedded scene test requires named
rows to cover at least 90% of live requested bytes.

**GPU memory.** `GpuMemory` (`amper_client::gpu_memory`) summarises wgpu's allocator report
(`Device::generate_allocator_report`, D3D12 and Vulkan; `None` elsewhere): bytes reserved in blocks, bytes
resources occupy, block and resource counts, and the largest blocks (size, occupied bytes, resources) and resources
(label, size). A game reads it with `cx.render.gpu_memory(top)` and a headless run with `Headless::gpu_memory(top)`;
the window shell prints it as an `amper:gpu-memory` line at the first present and on exit, and a traced run writes
the exit report to `summary.json` as `gpu_memory`. Reading it locks the allocator and copies every resource's label,
so it is for a load screen, a bench or exit, not for every frame. A block is a driver heap of GPU-only, upload or
readback memory; the report does not say which, and resources the driver allocates outside a block are not in it.

Native devices are created with `MemoryHints::MemoryUsage` (`shell/gpu.rs`). On D3D12 each bind group with a sampler
owns a 64 KiB buffer in an upload-heap block (wgpu-hal 30 `dx12/device.rs`, "Internal Sampler Index Buffer"), and
the allocator returns a block only when it is empty. A load's staging buffers open upload blocks, the models' bind
groups leave one such buffer in each, and the blocks stay reserved in system memory for the life of the models.
With wgpu's default hints the blocks are 64 to 128 MiB of upload memory and 128 to 256 MiB of GPU memory;
`MemoryUsage` opens 4 to 32 MiB and 8 to 64 MiB and gives a larger resource its own block, which is returned with
the resource. Measured on D3D12 (RTX 3080, 512 MiB of textures loaded at startup, working set after the load): 1,328
MB with the default hints and every model uploaded in the first frame (704 MiB of upload blocks holding 2.6 MiB);
943 MB once the decode backlog (3.9) spreads the uploads; 764 MB with `MemoryUsage` as well. Vulkan has no such
buffer and returns its staging blocks: 815 MB in the first configuration.

`time_s` is elapsed logical time in seconds, not a replay tick. With a fixed clock, consecutive `time_s` deltas are
the logical step durations, and a bench that advances one frame per replay tick maps `frame` to its replay tick with
its replay start offset (`tick = start_tick + frame`). Successive `start_ms` deltas are the real redraw intervals.

When the browser shell is tracing (`?trace`), it registers `window.amperTraceCsv()`. A headless-Chrome bench calls
it with `Runtime.evaluate` after a batch of frames or at the end of the run to retrieve the buffered rows as the same
CSV text. Native runs write `frames.csv` on exit.

For matched runs, use the same steady frame range from one replay. Read `draws` and
`instanced_draws` as draw-call counts. `pipeline_switches` and `bind_group_switches` include initial binds per pass.
`state_calls` counts the pipeline, bind group, vertex buffer, index buffer and stencil reference calls the draw
recorders make; `state_calls_forwarded` counts those that reach wgpu, because a pass skips a call that repeats what
it already has bound. `FrameStats::passes`, which has no column, counts the render passes of a frame. One without
outlines, silhouettes, fog, occlusion or transparent parts has no pass for them, and otherwise they share one (3.1). `attachment_loads` and
`attachment_stores` count the attachments those passes read from memory and write to it, resolve targets included. The
final picture and the overlays share a pass too. While pass timers run, each step has its own.
`uniform_bytes` and `instance_bytes` cover frame buffer writes, while `palette_bytes` covers skin matrices.
The `render_*_ms` columns measure CPU preparation and command encoding. Depth and outlines count toward opaque,
and fullscreen effects count toward post. `render_finish_ms` is closing the frame's command encoder and
`render_submit_ms` is the queue submit; both are part of `phase_8_ms`. `model_upload_ms`, `pipelines` and
`pipeline_ms` cover the time since the previous frame was encoded. Use the existing
`phase_3_ms` for simulation and prediction and `phase_4_ms` for client presentation preparation. Compute p50 and
p99 over the per-frame sum of those two phases, `anim_total_ms`, and `render_prep_ms` for prediction, animation,
and prep. To compare against the 36-rig benchmark, use `anim_total_ms` where `anim_rigs` is 36, and use
`anim_sample_ms`, `anim_blend_ms`, and `anim_ik_ms` to locate the cost.

Frame traces support timing gates. Counts such as draws, allocations and pipelines created after ready can gate CI.

### 9.4 Capture to video

`amper capture --scenario <file> --fps 60 --size 1920x1080 --out x.mp4` (and the game's `--capture` flag): the headless
frame at a fixed step, the scene rendered offscreen, read back through a ring of three staging buffers (no stall),
raw RGBA piped to `ffmpeg` (or a PNG sequence). Because the sim, prediction, presentation and display share the
fixed clock, a capture is the live motion. Highlight search and the director camera are `amper_tools` (arch 1).

### 9.5 Hot reload (`dev` feature, native)

| Change | Reload |
| --- | --- |
| WGSL | Recompile the affected pipelines; on error keep the old pipeline and show the error in the debug overlay |
| Recipes, anim graphs, sound banks, input maps, camera | Re-parse and swap by id; live instances keep running on the new data where shapes match |
| Screens, fragments, theme, strings | Rebuild the screens that read the file in place, keeping state by node `id`; on error keep the old tree and show the error (6.9) |
| glb, KTX2, audio files | Re-import and replace GPU buffers or sounds behind the same handle |
| Rust | Rebuild (9.6) |

`notify` watches `data/`, `assets/` and the shader directories; reloads apply at frame start. The web build has no
watcher (reload the page). A unit test per reload kind runs in the sandbox (edit a temp file, step a frame, assert
the swap).

### 9.6 Build times

| Measure (Linux, warm, debug unless noted) | Target | How |
| --- | ---: | --- |
| One line in a game leaf crate → running binary | ≤ 6 s | small leaf crates; `amper_client` linked as a dylib (`dynamic`); `debug = "line-tables-only"` for our crates in dev |
| One line in `amper_anim` or `amper_ui` | ≤ 12 s | |
| One line in `amper_render` | ≤ 15 s | |
| WGSL, data, screens, assets | 0 s rebuild; ≤ 200 ms reload | 9.5 |
| `cargo check` for a game leaf crate | ≤ 4 s | |
| Motion gate suite | ≤ 90 s | release, no GPU |
| Clean debug build of a game client | ≤ 300 s | spike 4 measured 320 s for its wgpu stack |
| One line, release | ≤ 60 s | thin LTO, `codegen-units = 16` for our crates in a `release-dev` profile; the shipping profile keeps `codegen-units = 1` |

Profiles as in the spikes: our crates at `opt-level = 1` in dev, dependencies at 3. The linker is Rust's default
`lld` on x86_64 Linux. C1 adds `tools/build-times.sh`, which measures the table and is re-run at each landing; a
regression over 50% blocks the landing.

## 10. The API boundary and the work breakdown

### 10.1 Boundary rules

- **The engine owns** the frame order, every GPU resource, every data schema in this file, timelines, pools and
  capacities, and the meaning of sidecar contacts and markers.
- **The game owns** what to show: presenters, the content of recipes, graphs, banks, screens and action maps, HUD
  logic, match flow, camera framing values.
- Game rules and visuals live above the engine. Games provide their own presentation data and choose how to
  turn view state and events into scene submissions.

### 10.2 Signatures

These signatures describe the interface between the game and the client crates. `R` is the rules type
(the game world), `P` the replicator. `P::View`, `P::Event` and `P::Input` stand for
the associated types W3 gives `amper_net::Replicate`.

```rust
// ---- amper_client::app ------------------------------------------------------------------------------
pub struct AppConfig { pub title: &'static str, pub data: DataRoot, pub assets: DataRoot,
                       pub settings_key: &'static str, pub steam_app_id: Option<u32>,
                       pub clock: Option<Clock>, pub capacities: Capacities }
pub fn run<G: Game>(config: AppConfig, make: impl FnOnce(&mut InitCx<'_>) -> Result<G, Error> + 'static);
pub trait Game: 'static { /* 2.1 */ }

pub struct InitCx<'a> { pub assets: &'a mut Assets, pub anim: &'a mut Anim, pub vfx: &'a mut Vfx,
    pub audio: &'a mut Audio, pub ui: &'a mut Ui, pub input: &'a mut Input, pub render: &'a mut RenderSetup,
    pub settings: &'a mut Settings, pub platform: &'a mut dyn Platform }
pub struct SimCx<'a> { pub time: FrameTime, pub input: &'a mut Input, pub platform: &'a dyn Platform }
pub struct PresentCx<'a> { pub time: FrameTime, pub assets: &'a mut Assets, pub anim: &'a mut Anim,
    pub vfx: &'a mut Vfx, pub audio: &'a mut Audio, pub camera: &'a mut Camera, pub scene: &'a mut Scene,
    pub timelines: &'a mut Timelines, pub world_ui: &'a mut WorldUi, pub input: &'a Input }
pub struct AfterAnimCx<'a> { pub time: FrameTime, pub events: &'a [AnimEvent], pub sockets: &'a dyn Sockets,
    pub vfx: &'a mut Vfx, pub audio: &'a mut Audio, pub timelines: &'a mut Timelines, pub camera: &'a mut Camera }
pub struct UiCx<'a> { pub time: FrameTime, pub ui: &'a mut Ui, pub input: &'a mut Input,
    pub settings: &'a mut Settings, pub platform: &'a mut dyn Platform, pub audio: &'a mut Audio,
    pub shell: &'a mut ShellRequests /* window mode, present mode, quit */ }

// ---- amper_client::net (feature "net") --------------------------------------------------------------
pub struct MatchLink<R: Predicted, P: Replicate<R>> { /* ClientSession + Predictor + scheduling */ }
impl<R: Predicted, P: Replicate<R>> MatchLink<R, P> {
    pub fn connect(config: &ConnectConfig, seat_hint: Option<Seat>) -> Self;
    pub fn local(authority: LocalAuthority<R, P>, netsim: Option<NetsimProfile>) -> Self;  // practice, capture
    pub fn spectate(config: &ConnectConfig) -> Self;                                         // no predictor
    pub fn simulate(&mut self, cx: &mut SimCx<'_>, map: &mut dyn FnMut(&TickInput<'_>) -> P::Input);
    pub fn present(&mut self, presenter: &mut dyn Presenter<R, P>, cx: &mut PresentCx<'_>);
    pub fn after_anim(&mut self, presenter: &mut dyn Presenter<R, P>, cx: &mut AfterAnimCx<'_>);
    pub fn view(&self) -> MatchView<'_, R, P>;
    pub fn state(&self) -> LinkState;  // Connecting, Joining, Live, Reconnecting, Ended(Result)
    pub fn stats(&self) -> &LinkStats; // rtt, transport kind, corrections by cause, snaps, clock resyncs
}
pub trait Presenter<R: Predicted, P: Replicate<R>> {
    fn present(&mut self, view: &MatchView<'_, R, P>, cx: &mut PresentCx<'_>);
    fn after_anim(&mut self, _view: &MatchView<'_, R, P>, _cx: &mut AfterAnimCx<'_>) {}
}
pub struct MatchView<'a, R: Predicted, P: Replicate<R>> {
    pub render_tick: f64,                               // R(t)
    pub input_tick: f64,                                // I(t)
    pub remote: &'a Interpolated<P::View>,              // amper_net::client: views around R(t), spawns, despawns
    pub local: Option<LocalView<'a, R>>,                // None when spectating or not predicting
    pub events: &'a [Due<P::Event>],                    // remote events reached by R(t); own receipts on arrival
    pub predicted: &'a [Due<R::Event>],                 // from this frame's new predicted ticks, never replays
    pub stats: &'a LinkStats,
}
pub struct LocalView<'a, R: Predicted> {
    pub world: &'a R, pub seat: Seat,
    pub prev: &'a R::Checkpoint, pub curr: &'a R::Checkpoint, pub frac: f32,  // draw between ticks
    pub render_offset: [f32; 2],                        // netcode 6.4, decaying
    pub reconciled: Option<Reconciled>,
}
pub struct Due<E> { pub tick: Tick, pub source: DueSource /* Remote, Receipt, Predicted */, pub event: E }
pub struct TickInput<'a> { pub tick: Tick, pub state: &'a ActionState, pub edges: TickEdges,
                           pub aim_ground: Option<Vec2>, pub first_in_frame: bool }

// ---- amper_client::clock, amper_client_core ------------------------------------------------------------
pub struct FrameTime { pub index: u64, pub now: f64, pub dt: f32, pub real_dt: f32, pub fixed: bool }
pub enum TimelineId { World, Ui, Camera, Rig(RigId) }
impl Timelines { pub fn dt(&self, t: TimelineId) -> f32; pub fn scale(&self, t: TimelineId) -> f32;
                 pub fn hold(&mut self, t: TimelineId, h: HitStop) -> bool /* false when capped */; }
pub trait Sockets { fn socket(&self, rig: RigId, s: SocketId) -> Option<Affine3A>;
                    fn root(&self, rig: RigId) -> Option<Affine3A>; }
pub enum AnimEvent { Marker { rig: RigId, layer: LayerId, name: MarkerId },
                     FootContact { rig: RigId, foot: u8, speed: f32 } }

// ---- amper_anim -------------------------------------------------------------------------------------
impl Anim {
    pub fn load_graph(&mut self, path: &DataPath, vars: &GraphVars) -> Result<GraphId, Error>;
    pub fn add_rig(&mut self, model: ModelId, graph: GraphId, cfg: &RigConfig) -> RigId; // springs, lean, look
    pub fn remove_rig(&mut self, rig: RigId);
    pub fn rig(&mut self, rig: RigId) -> RigMut<'_>;
    pub fn param(&self, graph: GraphId, name: &str) -> ParamId;      // init time
    pub fn clip(&self, model: ModelId, name: &str) -> Option<ClipId>; // init time
    pub fn events(&self) -> &[AnimEvent];
    pub fn clip_seconds(&self, model: ModelId, clip: ClipId) -> Option<f32>;
    pub fn rig_count(&self) -> (usize, usize);                        // alive, capacity
    pub fn refused_rigs(&self) -> u64;                                // add_rig calls a full pool refused
}
pub struct RigConfig { pub springs: Option<String>, pub lean: Option<String>, pub look: bool,
                       pub foot_placement: Option<String>, pub model_space: bool /* a pose rig, 4.7 */ }
pub enum UpdateRate { EveryFrame, Half, Quarter }
pub struct PoseKey { pub model: ModelId, pub clip: ClipId, pub bucket: u32 }
impl PosePool {                                                       // 4.7
    pub fn new(graph: GraphId, layer: LayerId) -> Self;
    pub fn rig(&mut self, anim: &mut Anim, key: PoseKey, play: &Play) -> RigId;
    pub fn looped(&mut self, anim: &mut Anim, model: ModelId, clip: ClipId, bucket: u32, buckets: u32) -> RigId;
    pub fn end_frame(&mut self, anim: &mut Anim);                     // once a frame, after the asking
    pub fn set_idle_frames(&mut self, frames: u32); pub fn clear(&mut self, anim: &mut Anim);
}
impl RigMut<'_> {
    pub fn set_root(&mut self, xf: Affine3A);
    pub fn set_param(&mut self, p: ParamId, v: f32);
    pub fn play(&mut self, layer: LayerId, clip: ClipId, opts: &Play);
    pub fn stop(&mut self, layer: LayerId, blend: f32);
    pub fn look_at(&mut self, target: Option<Vec3>, weight: f32);
    pub fn planted_foot(&self) -> Option<u8>;
    pub fn set_update_rate(&mut self, rate: UpdateRate);
    pub fn set_seen(&mut self, seen: bool);
}
pub struct Play { pub align: Option<(MarkerId, f64 /* render-clock seconds */)>, pub speed: f32,
                  pub blend: f32 /* ≥ 0.1 */, pub looped: bool, pub start: f32 }

// ---- amper_render -----------------------------------------------------------------------------------
impl Scene {
    pub fn skinned(&mut self, model: ModelId, lod: Lod, rig: RigId, look: &Look);   // palette by rig
    pub fn mesh(&mut self, model: ModelId, xf: Affine3A, look: &Look);
    pub fn billboard(&mut self, model: ModelId, mode: Billboard /* Facing, Axis */, xf: Affine3A, look: &Look,
                     payload: InstancePayload);                                      // 3.4, camera-facing
    pub fn set_world(&mut self, world: StaticWorldId);                              // built at init or from a frame
    pub fn watch(&mut self, pos: Vec3, radius: f32);                                // occlusion apertures, ≤ 6
    pub fn light(&mut self, light: PointLight);
}
pub struct Look { pub color: Rgb, pub flash: f32, pub flash_color: Rgb, pub rim: f32, pub rim_color: Rgb,
                  pub dissolve: f32, pub dissolve_edge: Rgb, pub pulse: f32, pub opacity: f32, pub silhouette: bool }
impl RenderSetup { pub fn build_static_world(&mut self, desc: &StaticWorldDesc) -> StaticWorldId;
                   pub fn set_lighting(&mut self, l: &Lighting); pub fn prewarm(&mut self, extra: &[PipelineKey]);
                   pub fn set_emissive_material(&mut self, id: ModelId);
                   pub fn set_material_module(&mut self, id: ModelId, module: MaterialModule);
                   pub fn retained_textures(&self) -> Vec<RetainedTexture>; }                  // 3.2
impl StaticWorlds {   // PresentCx::worlds and Headless, after init
    pub fn build(&mut self, desc: &StaticWorldDesc) -> StaticWorldId;
    pub fn replace(&mut self, id: StaticWorldId, desc: &StaticWorldDesc) -> bool;
    pub fn drop(&mut self, id: StaticWorldId) -> bool;
    pub fn is_live(&self, id: StaticWorldId) -> bool;
}
pub struct MaterialModule { pub label: String, pub source: Cow<'static, str>, pub passes: Vec<MaterialPass>,
                            pub textures: Vec<ModuleTexture> }
pub struct ModuleTexture { pub texture: Texture, pub source: Option<TextureSource> }     // From<Texture>: kept
impl ModuleTexture { pub fn with_source(texture: Texture, source: TextureSource) -> Self;
                     pub fn from_source(name: impl Into<String>, source: TextureSource) -> Self; }          // 3.2
impl TextureSource { pub fn new(decode: impl Fn() -> Result<Texture, Error> + Send + Sync + 'static) -> Self;
                     pub fn in_steps(open: impl Fn() -> Result<TextureDecoder, Error> + Send + Sync + 'static) -> Self;
                     pub fn file(path: DataPath, usage: TextureUsage) -> Self; }                            // 3.2
pub trait PassContributor { fn prepare(&mut self, gpu: &GpuCx<'_>, frame: &FrameGpu<'_>);
                            fn draw<'p>(&'p self, pass: PassId, rp: &mut wgpu::RenderPass<'p>); }

// ---- amper_vfx --------------------------------------------------------------------------------------
impl Vfx {
    pub fn load_recipes(&mut self, path: &DataPath) -> Result<(), Error>;
    pub fn recipe(&self, name: &str) -> Option<RecipeId>;                           // init time
    pub fn define_recipe(&mut self, name: &str, desc: RecipeDesc) -> Result<RecipeId, Error>; // 5.4, code-side
    pub fn spawn(&mut self, r: RecipeId, at: Anchor, p: &SpawnParams) -> VfxHandle;
    pub fn keep(&mut self, h: VfxHandle, at: Anchor, p: &LiveParams) -> HandleStatus; // state-bound, 5.5
    pub fn stop(&mut self, h: VfxHandle);
    pub fn release(&mut self, h: VfxHandle);
    pub fn spawn_retained(&mut self, r: RecipeId, at: Anchor, p: &SpawnParams,
                          priority: Option<Priority>) -> RetainedHandle;            // 5.5
    pub fn update_retained(&mut self, h: RetainedHandle, at: Anchor, p: &LiveParams) -> HandleStatus;
    pub fn release_retained(&mut self, h: RetainedHandle);
    pub fn stop_retained(&mut self, h: RetainedHandle);
    pub fn telegraph(&mut self, t: &Telegraph);                                      // immediate, this frame
}
pub enum HandleStatus { Live, Stale, Unknown }                       // amper_client_core, re-exported
pub enum Priority { Ambient, Minor, Major, Critical }                 // eviction order, 5.7
pub struct SpawnParams { pub color: Option<Rgb>, pub accent: [Rgb; 2], pub tint: Rgb, pub size: f32,
                         pub life: Option<f32>, pub source: Option<RigId>, pub target: Option<RigId>, pub seed: u32 }
pub struct RecipeDesc { pub life: f32, pub looping: bool, pub release: f32, pub layers: Vec<ParticleLayer> }
pub enum ParticleLayer { Burst(Particles), Stream(Particles), Volume(VolumeParticles) }
pub struct Particles { pub style: ParticleStyle, pub count: [u32; 2], pub life: [f32; 2], pub speed: [f32; 2],
                       pub cone: f32, pub gravity: f32, pub drag: f32, pub size: [f32; 2], pub delay: f32 }
pub struct VolumeParticles { pub style: ParticleStyle, pub half_extents: Vec3, pub count: u32, pub velocity: Vec3,
                             pub pace: [f32; 2], pub sway: [f32; 2], pub size: [f32; 2] }
pub struct ParticleStyle { pub shape: ParticleShape, pub texture: Option<String>, pub blend: ParticleBlend,
                           pub color: Option<[f32; 4]>, pub secondary: Option<[f32; 4]>, pub queue: Option<i32> }

// ---- amper_audio ------------------------------------------------------------------------------------
impl Audio {
    pub fn register_bus(&mut self, spec: BusSpec) -> Result<BusId, Error>;
    pub fn bus(&self, name: &str) -> Option<BusId>;
    pub fn load_bank(&mut self, path: &DataPath) -> Result<(), Error>;
    pub fn sound(&self, name: &str) -> Option<SoundId>;                              // init time
    pub fn play(&mut self, s: SoundId, at: Emit /* Ui, World(Vec3), Rig(RigId) */, p: &PlayParams) -> Option<VoiceHandle>;
    pub fn stop(&mut self, v: VoiceHandle, fade: f32);
    pub fn music(&mut self, track: Option<SoundId>, fade: f32);
    pub fn set_footstep_surface(&mut self, f: Box<dyn Fn(Vec3) -> SurfaceId>);
}

// ---- amper_ui ---------------------------------------------------------------------------------------
impl Ui {
    pub fn load_font(&mut self, path: &DataPath) -> Result<(), Error>;                // by family name
    pub fn load_font_as(&mut self, name: &str, path: &DataPath) -> Result<(), Error>; // by a role, 6.6
    pub fn register_image(&mut self, name: &str, size: [u32; 2], rgba: &[u8]) -> Result<(), Error>;
    pub fn load_screen(&mut self, path: &DataPath) -> Result<ScreenId, Error>;
    pub fn push(&mut self, s: ScreenId); pub fn pop(&mut self, layer: LayerName); pub fn top(&self, layer: LayerName) -> Option<ScreenId>;
    pub fn model(&mut self) -> &mut Model;
    pub fn register_widget(&mut self, name: &str, w: Box<dyn Widget>);
    pub fn actions(&self) -> &[UiAction];
    pub fn focus(&mut self, node: NodeRef);
}
impl Model {
    pub fn declare(&mut self, name: &str, kind: Kind) -> SlotId;                     // init time
    pub fn set_i64(&mut self, s: SlotId, v: i64); pub fn set_f32(&mut self, s: SlotId, v: f32);
    pub fn set_bool(&mut self, s: SlotId, v: bool); pub fn set_text(&mut self, s: SlotId, v: &str);
    pub fn set_fmt(&mut self, s: SlotId, args: core::fmt::Arguments<'_>);
    pub fn set_len(&mut self, list: SlotId, n: usize); pub fn item(&mut self, list: SlotId, i: usize) -> ItemModel<'_>;
}
pub trait Widget { fn measure(&self, node: &NodeView<'_>, avail: Vec2) -> Vec2;
                   fn draw(&self, node: &NodeView<'_>, model: &Model, d: &mut Draw2d<'_>);
                   fn input(&mut self, _node: &NodeView<'_>, _ev: &UiInput) -> Option<UiAction> { None } }
impl WorldUi { pub fn bar(&mut self, at: Vec3, b: &Bar); pub fn bar_with(&mut self, at: Vec3, b: &Bar, o: BarOptions);
               pub fn number(&mut self, at: Vec3, n: &Number);
               pub fn number_with(&mut self, at: Vec3, n: &Number, o: NumberOptions);
               pub fn label(&mut self, at: Vec3, text: TextRef, style: StyleId);
               pub fn label_with(&mut self, at: Vec3, text: TextRef, style: StyleId, occlude: bool);
               pub fn marker(&mut self, at: Vec3, m: &Marker);
               pub fn marker_with(&mut self, at: Vec3, m: &Marker, occlude: bool); }

// ---- amper_input ------------------------------------------------------------------------------------
impl Input {
    pub fn load_actions(&mut self, path: &DataPath) -> Result<(), Error>;
    pub fn action(&self, name: &str) -> ActionId;                                    // init time
    pub fn state(&self) -> &ActionState;
    pub fn set_context(&mut self, c: ContextId, on: bool);
    pub fn cursor_ground(&self) -> Option<Vec2>;
    pub fn rebind(&mut self, a: ActionId, slot: u8, b: Binding) -> Result<(), Conflict>;
    pub fn last_device(&self) -> DeviceClass;
}

// ---- amper_platform ---------------------------------------------------------------------------------
pub trait Platform {
    fn kind(&self) -> PlatformKind;                          // Steam, Web, Desktop
    fn overlay_active(&self) -> bool;
    fn unlock(&mut self, achievement: &str);
    fn set_stat(&mut self, stat: &str, value: i32);
    fn set_presence(&mut self, key: &str, value: &str);
    fn user(&self) -> Option<&UserInfo>;
    fn is_steam_deck(&self) -> bool;
    fn open_overlay(&mut self, page: OverlayPage);
}

// ---- amper_client::headless, testing ----------------------------------------------------------------
impl<G: Game> Headless<G> {
    pub fn new(cfg: HeadlessConfig, make: impl FnOnce(&mut InitCx<'_>) -> Result<G, Error>) -> Result<Self, Error>;
    pub fn step(&mut self, frames: u32);
    pub fn input(&mut self) -> &mut ScriptedInput;
    pub fn screenshot(&mut self) -> Image;                    // panics without a GPU
    pub fn game(&mut self) -> &mut G;
    pub fn recorder(&self) -> Option<&Recorder>;
    pub fn traces(&self) -> &Traces;
    pub fn frame_stats(&self) -> FrameStats;                  // latest frame, needs no trace capacity
}
```


### 10.4 Work breakdown

**Before any worker starts (lead):** create the crates in 1.1 with their `Cargo.toml` and workspace entries; add
the workspace dependencies (`wgpu` 30, `winit` 0.30, `glam` 0.33 with `bytemuck` and `serde`, `bytemuck`, `gltf`
1.4, `ktx2`, `ruzstd`, `png`, `taffy`, `cosmic-text`, `kira`, `gilrs`, `steamworks` 0.13.1, `notify`, `indexmap`,
`arboard`, `dirs`, `log`, `pollster`, `console_error_panic_hook`, `web-time`, `intel_tex_2` (tool only), and the
`web-sys` features for canvas, input, composition events, storage, fetch, gamepad and audio element); `cargo fetch`;
copy the OFL fonts to `assets/fonts/`; check lavapipe and llvmpipe GL in the sandbox. Workers build `--offline` and
never edit the root `Cargo.toml`.

| Worker | Owns (only these files) | Delivers | Depends on | Lines |
| --- | --- | --- | --- | ---: |
| **C1 shell and API** | `engine/amper_client_core/**`; `engine/amper_client/src/{lib,app,clock,settings,headless,testing}.rs`, `engine/amper_client/src/shell/**`, `engine/amper_client/src/capture/trace.rs`; `engine/amper_dylib/**`; the stub `src/lib.rs` of every other client crate (ownership passes to the crate's worker when C1 lands); `web/index.html`; `tools/build-times.sh` | Day 1: every signature in 10.2 compiling with stubs and the recorder. Then: the frame (2.2-2.4), limiter, clocks and timelines, settings, window and present modes, native and web entry, `Headless`, frame trace, allocation gate harness, build-time script | nothing | 3.0k (+1.5k of stubs replaced later) |
| **C3 assets** | `engine/amper_assets/**`; `engine/amper_tools/src/pack/**` and the `pack` row in the `amper` command table | 3.9: importer, sidecar, KTX2 + zstd, CPU BC7 fallback, `.zpak`, `amper pack` (BC7/BC5 encode, `--check`, `--report`), async loading, watcher | C1 | 2.5k |
| **C4 anim** | `engine/amper_anim/**`; `engine/amper_tools/src/motion/**` and the `motion` row; `tests/motion/gates.json` (values approved by the lead) | 4.1-4.6: the anim_proto promotion, graph, warps, IK, foot lock, springs, lean, look-at, traces, `amper motion` and the gate runner | C1, C3's data model | 4.5k (2k ported) |
| **C2 render** | `engine/amper_render/**` (shaders included); `tests/golden/render/**` | 3.1-3.8, 3.10: passes, materials, skinning both ways, instancing, static world, shadows, lights, MSAA, bloom, post, dynamic resolution, prewarm, readback, WebGL2 path, shader permutation test | C1, C3 | 5.0k (1.2k WGSL) |
| **C6 UI kit** | `engine/amper_ui/**`; `tests/golden/ui-kit/**` | Section 6: tree, screens from data, model and bindings, layout, text and atlases, SDF digits, widgets, focus and navigation, IME both ways, motion, world UI, screen screenshot harness | C1, C2's contributor API | 5.5k |
| **C5 VFX** | `engine/amper_vfx/**`; `tests/golden/vfx-engine/**` | Section 5: recipes, anchors, instances, analytic particles, stateful CPU then compute, flipbooks, trails, beams, decals, lights, telegraph pipeline | C1, C2 | 3.5k (0.6k WGSL) |
| **C7 audio, input, platform** | `engine/amper_audio/**`, `engine/amper_input/**`, `engine/amper_platform/**` | Sections 7, 8.1-8.3, 8.7: kira buses, pool, limits, ducking, footsteps, web unlock and music; action maps, latch, gilrs, rebinding, cursor; Steam, Web and Desktop platforms | C1 | 3.5k |
| **C8 net link, camera, capture** | `engine/amper_client/src/{net,camera}/**`, `engine/amper_client/src/capture/{screenshot,video}.rs`; `engine/amper_tools/src/capture/**` and the `capture` row | 2.3, 8.6, 9.4: `MatchLink` (connect, local authority, spectate stub), event scheduling, local-view sampling; camera; screenshots, video pipe, `amper capture` | C1, C2, W3 (`ClientSession`, `Predictor`, and the server match loop usable over `MemTransport` without the `server` IO feature, on wasm too) | 2.5k |
The `pack`, `motion` and `capture` commands belong to the `amper` CLI.

### Design decisions

The text stack uses `cosmic-text`. The texture path uses BC7/BC5 with zstd. Pose-replacing transitions use a
100 ms blend floor. Additive layers can blend faster. The frame decodes and reconciles snapshots before prediction.
The in-process server loop uses `MemTransport` without the `server` IO feature and builds for wasm32.


## Renderer extensions

The renderer supports queue-ordered transparency and game-supplied material modules with stencil and multiple
passes. It supports reference-matrix injection for shadow cascades, SH L2 ambient light, SSAO, scene depth after
opaques, stencil, an outline sub-pass and outline-normal streams in `amper_assets`, bloom parameters, an ACES LogC
LUT, game globals, a 32 B per-instance game payload, mip bias, CPU quad batches for VFX and capture masks.
Golden bring-up builds frames from a sidecar with camera and shadow matrices, static world, model transforms,
clips and normalised times, lights and SH. It runs independently of simulation and netcode.

Build the `amper render-bringup` and `amper golden` commands with
`cargo build --offline -p amper_tools --features golden --bin amper`.

## Character shading

`RenderSetup::set_character_shading(model, rim, fresnel)` sets independent linear strengths
from 0 to 1 for stock and stock emissive materials. Both default to zero. Nonfinite inputs
become zero. For grazing factor g = 1 − |N · V|, the additive light is
`rim * base_rgb * g² + fresnel * g⁵`. The emission debug view includes both terms.
The strengths travel in the material uniform, including for streamed models and variants.
Custom material modules retain control of shading.

`register_ground_shadow` reserves a caller-selected model ID for a transparent quad.
`Scene::ground_shadow` submits it at the supplied ground position plus 0.002 m along Y.
The quad depth tests without depth writes and fades from full opacity at 10% of its
radius to zero at its edge. It does not project onto slopes or use the shadow atlas.
## Opt-in online flow

The game drives `amper_net::flow::Flow` with ordered events. Accepted supplies the party.
Hub opens Queue or Lobby. A server Check supplies the acceptance window. Advance Elapsed
even during frame stalls. Decline or local expiry returns to Hub. Acceptance waits for
server confirmation before connecting or loading. BeginLoad takes the match roster,
which can differ from the party. Report Progress and Loaded by player ID. Only the last
Loaded enters InMatch. MatchEnded returns to Hub with the current party. Report MatchRunning
when the service confirms a live match, then Resume after restoring the session.

Social exposes friends, presence and invitations. PartyChanged updates the roster and
reports leadership changes through take_notice. The binding owns all IO, authorizes
host commands and discards late events. A lobby countdown reaching zero never grants
permission to start. Use compatibility before dialing and Failure::Closed(close)
for transport failures. Retry restores the interrupted phase for the caller to restart.
Join with code is an optional fallback accepting four to six unambiguous characters.

## Online menu prefabs

`amper_ui::online::Screens` compiles the online menus into an isolated ScreenAssets set.
Only an explicit push displays a page. Use Auto scale and the normal menu input context.
At 950 logical pixels and below the introduction stacks above the controls. The default
focus follows the primary action, the first editable field or the cancel button.
The rotating mark indicates activity even when the byte total is unknown.
The bar measures completed work only. Themes supply both colours and style variants.

## Loopback verification

The native `online_flow` example uses one private room. The host registers a code over
the reliable control stream. A second connection sends that code and the server returns
per-recipient roster frames. The first roster admits the guest directly into the occupied
room. Both clients acknowledge readiness before Join, Welcome and transport Ready.
A match counts as connected once both client predictors have an authoritative tick.
Each client waits for the loader to publish the interface font and decode the arena
model before reporting InMatch. Tests assert each ordered sequence independently.

The capture mode repeats this run and retains the seat and font milestones. It draws
each menu with those values or representative form, roster and error data.
## Camera motion

Call `camera.enable_shake(Shake::default())` once and `camera.kick(0.6)` on impact.
Trauma adds up to one and decays on the camera timeline. Its square scales the
seeded translation and roll. Use `set_matrices` so picking and drawing share the
shaken view. Combined matrices and capture overrides stay exact.

For follow, seed the target with `set_target`. Each frame use the point returned
by `camera.follow(position, velocity, Follow { radius: 1.0, ahead: 0.2, rate: 8.0 }, dt)`
as the view focus. For strategy controls add `Camera::edge_scroll(cursor, size, 24.0, 8.0, dt)`
to the focus along the ground's right and down axes. Pass the result of
`Camera::smooth_zoom(distance, desired_distance, 10.0, dt)` back as distance
next frame. All deltas are seconds.
## Impact timing

In `present`, use `amper_client::core::{PresentationLayer, TimelineId, HitStop}`.
For a three-frame freeze at 60 Hz, request
`cx.timelines.hold_layer(PresentationLayer::Animation, HitStop { seconds: 0.05, scale: 0.0 })`.
Repeat for `Vfx` or `Simulation` as needed. Use scale 0.25 for quarter speed.
Each request returns false for invalid parameters or exhausted hit-stop limits.

Animation and VFX ages consume their layer automatically. The slowest local or
layer hold wins during overlap. VFX release cleanup still uses real time.
For displayed simulation motion, advance a presentation copy with
`cx.timelines.layer_dt(PresentationLayer::Simulation, TimelineId::World)`
after requesting holds. Keep authoritative steps on the original simulation clock.
UI and camera clocks remain independent.
## HUD feedback

Declare `score` as an integer and `hp` as a float in the model. These nodes
can go in a screen's `children` array.

```json
[
  {"text":{"bind":"score","pop":{"scale":1.3,"seconds":0.2,"flash":[1,0.8,0.1,1]}}},
  {"bar":{"id":"health","bind":"hp",
    "drain":{"delay":0.1,"seconds":0.3,"colour":[1,0.6,0,1]},
    "shake":{"pixels":6,"seconds":0.2}}}
]
```

The initial value is quiet. A changed number enlarges around its centre and
flashes, then returns to the normal scale and colour. A falling bar or progress
value leaves a coloured segment behind. After the delay it shrinks linearly.
Another decrease starts from its current edge. Healing clears the segment.

Shake follows binding changes or an explicit `ui.shake(node)` call. It moves
the node and its children in reference pixels. Times use the UI clock in seconds
and colours are linear RGBA. Reduced motion suppresses all three effects.
The feedback state is stored per instance. Warm the font and numeric glyphs
before measuring allocations.

Social exposes friends, presence and invitations. PartyChanged updates the roster and
reports leadership changes through take_notice. The binding owns all IO, authorizes
host commands and discards late events. A lobby countdown reaching zero never grants
permission to start. Use compatibility before dialing and Failure::Closed(close.code)
for transport failures. Retry restores the interrupted phase for the caller to restart.
Join with code is an optional fallback accepting four to six unambiguous characters.

## Online menu prefabs

`amper_ui::online::Screens` compiles the online menus into an isolated ScreenAssets set.
Only an explicit push displays a page. Use Auto scale and the normal menu input context.
At 950 logical pixels and below the introduction stacks above the controls. The default
focus follows the primary action, the first editable field or the cancel button.
The rotating ring indicates activity even when the byte total is unknown.
The bar measures completed work only. Themes supply both colours and style variants.

The hub shows the current party, open invitation slots and leader notices. Invitations
are modal toasts. The queue, lobby and ready check bind their timers to the current
phase. The lobby and loading views use indexed lists for variable rosters. Games supply
slot permissions and live progress. Only an explicit fallback action opens code entry
or sharing. The lobby host never needs to display a code to start a match.

## Loopback verification

The native online_flow example supplies party and lobby snapshots in process.
It does not implement a social service. Two clients accept the ready check,
then connect to an ephemeral engine match on localhost. Each needs a seat
and an authoritative tick. Both loaders publish font and model milestones
to both views. Only after both finish does each client enter InMatch.
The test verifies the full sequence and the retained party after MatchEnded.

The offscreen gallery replays connection and loading milestones with sample
social, countdown, fallback and error states.
## Character outlines

Before registering a closed opaque mesh material, use
`let material = material.with_screen_outline(3.0, [0.04, 0.03, 0.07]);`.
The width is in scene render pixels before upscaling. The colour is display RGB.
The extra pass expands the back faces along projected, welded normals after skinning.
It preserves clip depth and tests against opaque geometry per sample. The opaque pass
marks stencil bit 7 so the rim cannot paint inside outlined actors. Reserve that bit
across the scene. The method leaves modules with an existing outline, stencil-enabled
opaque passes, no opaque pass or a nonpositive width unchanged.

Use standard `mesh_vertex` geometry with outward winding. For cutouts, mirrored meshes
or custom vertex deformation, supply a matching custom outline pass. MSAA smooths the
silhouette. Very coarse meshes still show their polygon edges.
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
Larger priorities go first across eligible packs. Equal priorities follow
declaration order. Use the near ID until `model_complete(far)`, then select
the far ID when appropriate. Register custom materials for both IDs. Standalone
textures and audio use `defer_file`. Read `FileState::Ready` via `assets.file`,
pass bytes to the texture decoder or audio bank and release the file.
Check `assets.error(far)` and `FileState::Failed` to keep a fallback on errors.
## Choosing browser texture formats

For RGBA input, `amper pack --color-encoding bc7` uses the default BC7 color
encoding. Choose `legacy` for BC1 opaque color and BC3 with alpha, or `rgba8`
for uncompressed color. The pack stores KTX2 mip levels with independent zstd
frames. Compression is lossy. Check fine text and gradients on the target device.

The client requests BC support if the adapter advertises it. Both streamed and
whole textures use GPU blocks when the selected top level is block aligned.
Without BC the loader decodes to half-resolution RGBA8. A BC-capable device
with a misaligned top level decodes at full resolution. The same file serves
both paths. No variant manifest is required.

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
