# Amper architecture

The [client spec](specs/client.md) describes loading, mixing and presentation.
The [netcode spec](specs/netcode.md) defines the prediction hooks.
Keep bank paths, mixer trees, contact rules, settings migrations and motion
rosters in the game repository. The engine accepts these through data and
callbacks.

## Summary

| Area | Decision |
| --- | --- |
| Shape | Games build on four reusable layers (`amper_core`, `amper_net`, `amper_client`, `amper_tools`). |
| Client | **Amper's Rust client** uses winit and wgpu. The same codebase builds for Windows and Linux on Steam, and for WebGPU and WebGL2 in the browser. Section 2 records the client decision. |
| Rules | Plain Rust shared by the server and client. It runs on the server, in the native client and as WASM, with the same bits everywhere: f32 with a strict float discipline, not fixed point. |
| Netcode | WebTransport (QUIC datagrams plus streams), with a WebSocket fallback. Snapshots are deltas against the last acknowledged baseline. |
| Art | Blender exports `.glb` models with sidecars for foot contacts and markers. |

## 1. Layers

Dependencies point one way: `amper_core` ← `amper_net` ← `amper_client`. `amper_tools` uses all three.
Games depend on the engine crates. The `cargo metadata` gate checks the engine's dependency boundary.

| Layer | Crate | Owns | Does not own |
| --- | --- | --- | --- |
| core | `amper_core` | Fixed tick; deterministic math (`det`: f32 rules, `Vec2`, libm, .NET-compatible min/max/round); seeded RNG streams; state hashing; the `Rules` and `Predicted` traits; the `Predictor` (restore, replay pending inputs, report error); replays (`replay`: record per-tick inputs with state hashes, play back unpaced, seek, report the first divergent tick) | Game concepts, IO, and presentation |
| net | `amper_net` | Transport (WebTransport native and web, WebSocket fallback); the delta codec (`#[derive(Delta)]`, quantisation, baselines, acks, priority accumulator, entity slots, an acknowledged event ring); the server loop (fixed tick, matches owned by one thread, input jitter buffers); rooms, codes, tickets, reconnect, spectators; the client session (clock sync, input lead, interpolation buffer) | What a game replicates or who sees what. The game supplies its `View` and interest rule. |
| client | `amper_client` | The shell, frame loop, clock, settings, camera and capture. The client integrates assets, rendering, animation, VFX, UI, audio, input and platform crates (section 7). | Game screens, model appearances and effect visuals |
| tools | `amper_tools` and the `amper` CLI | Generic over `R: Rules`: `oracle` (seeded match matrix, state and snapshot-byte hashes), `replay` (verify, native vs WASM), `scenario` (scripted-input QA with assertions), `fuzz`, `parity` (trace compare with tolerances), `capture` and `showcase` (headless fixed-step video, highlight search, camera director), `motion` (slip, pops, freezes), `bench` | Game-specific parity fixtures |

The game implements `Rules` for deterministic ticks and `Predicted` to capture and restore the predicted seat.
`Replicate` builds what each recipient sees. The client owns the frame loop and calls the game's simulation and
presentation hooks. Each rules world is a plain struct stepped in tick order.


## 2. Client

Amper targets native desktop integration and browser play.
`amper_client` is built from small single-purpose crates: wgpu (render), winit (window and input), gltf (assets),
its own skinning, shadows, VFX and UI, Kira for audio, gilrs for gamepads and steamworks-rs for Steam. Sections 3
and 7 describe the resulting stack. At the time of the spike, 144 Hz VSync pacing still needed a measurement on
a visible, focused window.

## 3. Stack

| Layer | Pick | Rejected |
| --- | --- | --- |
| Rules and server | Rust. The rules compile natively and to `wasm32-unknown-unknown`. The server uses `tokio`. | C# adds a WASM runtime and GC. TypeScript uses f64, and `Math.sin` can differ by engine. |
| Client | `amper_client` on wgpu + winit + gltf + our own renderer, UI and VFX: native for Steam, WASM for the web | A desktop webview would depend on platform-specific browser support. |
| Audio | `amper_audio` uses Kira on native and web | |
| Steam | `amper_platform` uses steamworks-rs for achievements, stats, overlay, rich presence, invites, Steam Input and Web API tickets | |
| Transport | WebTransport over HTTP/3 through the `web-transport` crates (quinn natively, `web-sys` on wasm), with a WebSocket fallback. The native client speaks WebTransport too, so the server speaks one protocol. | WebRTC DataChannel adds ICE, DTLS and SCTP on the server. Under loss, a WebSocket stalls snapshots behind a lost packet. |
| Art | Blender to glTF 2.0 (`.glb`) with a sidecar | FBX loses additive emission. |

QUIC uses TLS 1.3.

## 4. Determinism (`amper_core`)

### 4.1 Native and WASM give the same bits

f32 `+ - * /` and `sqrt` are correctly rounded on x86-64, aarch64 and wasm32. Rust never fuses `a*b+c` into an FMA
unless `mul_add` is called. LLVM does not reassociate floats without fast-math flags. `clippy.toml`
`disallowed-methods` and a CI grep enforce these rules:

| Rule | Why |
| --- | --- |
| Every transcendental goes through `amper_core::det`, which uses pure-Rust glibc ports and the `libm` crate. `f32::sin` and the like are banned. | Natively, std calls the platform libm; on wasm32 it calls its own port. The two differ in rare ulps. |
| `min`, `max`, `clamp` and `round` follow .NET semantics: `-0 < +0`, NaN propagates, and `round` is ties-to-even (`round_ties_even`). | Rust's `f32::min/max` do not promise which zero comes back for ±0, and `f32::round` rounds half away from zero. Either one breaks bits and C# parity. |
| No NaN in state. Inputs are checked as finite at decode, and debug builds assert after each step. | WASM leaves NaN payload bits nondeterministic. |
| No `HashMap` or `HashSet` iteration in rules. Use sorted `Vec`, `BTreeMap`, or an insertion-ordered map with a fixed hasher. | Iteration order is part of the result. |
| Wrapping arithmetic is explicit in the hash and RNG; checked arithmetic elsewhere in the test profile. Float-to-int casts saturate. | C# wraps silently. .NET 9+ float-to-int casts saturate, as Rust's do. |
| No SIMD intrinsics or `relaxed-simd`, no threads or wall clock inside a match, and only seeded RNG streams. | `relaxed-simd` is nondeterministic by spec. The WebGPU build's `simd128` only lets the compiler vectorise rules code, which keeps every f32 result. |
| Every commit runs the scenario set natively and as WASM in Node and compares per-tick hashes. A weekly pass repeats it in Firefox and WebKit. | This is the proof. |

### 4.2 Fixed point: no

The C# rules and every tuned number in `data/` are f32. The classic float hazards (x87, FMA contraction, fast-math,
differing libm) are all avoidable in Rust. Fixed point would cost overflow handling, trig tables and a slower port,
and it would rule out even behavioural parity with C#.

### 4.3 Math reference coverage

The engine also compares native and WASM on 10,000 fuzz scenarios. Tests compare `amper_core::det` against the Linux C# `MathF` reference across every finite unary f32
input and a stream of 2^28 pairs for `Atan2`. The glibc ports reproduce the x86-64 FMA results
using explicit `mul_add` where that build fuses operations. The LGPL contribution to glibc's
`asinf` leaves `det::asin` on `libm`, with known differences from the reference. See
[third-party math](third-party.md).

## 6. Netcode (`amper_net`)

### 6.1 Channels and transport

| Traffic | Channel |
| --- | --- |
| Snapshots, 30 Hz | datagram |
| Inputs, 60 Hz, each with the last 4-6 ticks | datagram |
| Reliable game events | In snapshots, in a sequenced ring resent until acknowledged |
| Presentation cues | Datagram, droppable, by priority |
| Control messages and large keyframes | Reliable QUIC streams |

- **Size.** Each datagram stays under `maxDatagramSize`, and under 1,100 B in any case.
- **Fallback.** The same framing runs over a WebSocket on TCP 443, for networks that block UDP.
- **Certificates.** Production uses ACME certificates per host name. Dev uses self-signed ECDSA certificates of 14
  days or less, through `serverCertificateHashes`.

### 6.2 Timing

A 60 Hz simulation can send snapshots at 30 Hz.
- **The client clock** slews at most ±2% and hard-resyncs only above 250 ms of error.
- **Input lead** is half the RTT plus an adaptive jitter reserve.
- **The server** buffers 1-2 ticks of input, repeats the last input when one is missing, and marks it so the client
  reconciles.

### 6.3 Snapshots: delta from day one

- **Baselines.** The server keeps the last 32 quantised views per client. The client acknowledges the newest
  snapshot it holds in every input datagram. The server encodes against the newest acknowledged view, or sends a
  keyframe. The match generation in the header keeps reconnects and rematches apart.
- **Entities.** Each gets a per-connection slot (7-9 bits) when it enters view. An unchanged entity costs nothing;
  a changed one costs its slot, a change mask and the changed fields.
- Games choose their quantisation, entity IDs and replicated fields.
- **Local checkpoint.** XOR-delta coding keeps changed f32 fields exact across restore.
- **Overflow.** A priority accumulator defers entity updates to later snapshots.

### 6.4 Prediction and reconcile

The client uses `Predictor` to restore the game's checkpoint and replay pending inputs. The game chooses the
state it predicts and supplies the context for each step. Remote entities sample the interpolation buffer.
See the [netcode spec](specs/netcode.md) for timing, correction and extrapolation.

### 6.5 Transport overhead

QUIC and UDP add about 55–60 B per datagram.

### 6.6 Server

- **Threads.** One process per vCPU. `tokio` handles IO on one QUIC endpoint and TCP 443. One sim thread owns its
  matches and steps them at 60 Hz, with lock-free queues to IO. The steady state allocates nothing, and snapshots
  encode into reused per-recipient buffers.
- **Output.** The host can record a replay of each match through `ServerMatch::set_replay_writer`: the seed,
  per-tick inputs and periodic state hashes, in the `amper_core::replay` format.

## 7. Client design (`amper_client`)

### 7.1 Frame and budget

`amper_client` owns the frame loop. An interactive frame runs in this order.

1. Poll platform callbacks, start the frame clock, and process asset updates and timelines.
2. Sample input and latch edges for the next tick. Steam Input is sampled here when it supplies the active action set.
3. Call `Game::simulate`. In a networked game, poll and reconcile snapshots before predicting, then update remote interpolation.
4. Call `Game::present` to submit the scene and update rig and effect state.
5. Update animation, publish joint palettes, and resolve socket attachments. Call `Game::after_anim` with the final poses and events.
6. Update the camera, VFX and spatial audio. Call `Game::ui` and compose the UI.
7. Encode and present the frame, then record frame and motion traces when enabled.


Native display settings include present mode, a frame cap for VRR, windowed, borderless and exclusive fullscreen modes,
frame latency (1 by default), render scale and quality preset.

The 36-rig bench measured 0.227 ms p50 / 0.349 ms p99 on native Linux and 0.410 ms p50 / 0.783 ms p99 on single-threaded Node WASI on the GPU test host.
The WASI run is the browser CPU proxy. [Animation benchmark](perf/anim-bench.md)



### 7.2 Rendering

- **`amper_render` uses wgpu.** The forward renderer handles opaque and skinned meshes, custom WGSL materials,
  instanced props, cascaded directional shadows, MSAA, render scale, bloom and post-processing. The game supplies
  materials. Render targets let UI display independent scenes such as model previews.
  [Render target spec](specs/render-targets.md)
- **Cosmetics.** Material variants share model geometry and shaders. Instances batch with matching variants, and
  socket attachments follow the final animated pose in both the main scene and preview.
  [Cosmetic variants spec](specs/cosmetics.md)
- **Startup.** Native and WebGL2 prewarm pipelines before drawing the scene. Browser WebGPU presents a UI-only
  frame before building and warming the full renderer. Native Vulkan can reuse a persistent pipeline cache.
  [WebGPU startup](specs/pipeline-startup.md) · [Vulkan pipeline cache](specs/pipeline-cache.md)
- **Diagnostics.** Frame traces record draws, instancing, state switches, upload bytes and CPU time by pass.
  Debug views isolate material terms and both shadow cascades in the client and in headless captures.
  [Render debug views](render-debug-views.md)

### 7.3 Animation, and the motion gaps closed by design

`amper_anim` evaluates poses and publishes palettes for skinning in `amper_render`.
- **Who does what.** The game defines each unit's state machine from data. Animation handles clip sampling, layers and masks,
  inertialization, speed and orientation warping, two-bone IK and foot locking using exported contact intervals. Pose hooks
  let the game resample or edit a pose. The game authors locomotion clips and sets blend, warp and contact parameters.
  The client spec describes the 100 ms inertialization floor, orientation warping up to ±60° and foot-lock easing of at least 60 ms.
   `amper motion --gate` checks exported motion. The foot-slip harness passed 32/32 profiles in PR #63 (`c22e827`).
   Fixed-step showcase and replay capture use one stepped clock for input, prediction and display.
   [Animation graph format](specs/anim-graph.md)

### 7.4 VFX, UI, audio, input

- **`amper_vfx`.** JSON recipes describe effects such as particles, flipbooks, trails, decals, lights and
  telegraphs. Effects can resolve against animated sockets and follow per-instance timelines. The game defines
  cues, appearance and timing. [VFX recipe spec](specs/vfx-layers.md)
- **`amper_ui`.** The retained UI loads data-defined screens, lays them out with Taffy and shapes text with
  cosmic-text. It supports focus and gamepad navigation, world-space UI, and images backed by render targets.
  Screens can be exercised in headless captures.
- **`amper_audio`.** Kira mixes buses and spatial cues with voice limits. The client passes animation contact
  events to audio for footsteps. Web Audio unlocks on a trusted input gesture. Review 3 skips pre-unlock
  one-shots and holds loops and music until unlock.
- **`amper_input` and `amper_platform`.** Action maps handle keyboard, mouse, gamepad, contexts and rebinding.
  Steam Input supplies actions and controller glyphs for the active context. The native gilrs and browser
  gamepad paths supply physical bindings. Focus loss and Steam overlays neutralize gameplay input.
  [Steam Input packaging and verification](specs/steam-input.md)

### 7.5 Shipping

The engine shipping checks budget 20–40 MB for the native executable and up to 6 MB Brotli for web code.

- **Steam.** The Windows build uses D3D12 or Vulkan and the Linux build uses Vulkan. The release pipeline
  cross-builds the Windows client and Steam integration and records Linux example size. The platform layer
  exposes Steam achievements, overlay, joinable presence, invites and Web API auth tickets. App 480 is the
  development app. Verify both desktop and Steam Deck before shipping.
  [CI build details](ci.md)
- **Browser.** The web build uses WebGPU with a separate WebGL2 fallback.
  [Shipping profile and wasm size report](wasm-size.md)
- [Shipping profile and native size report](native-size.md)

## 8. Art pipeline

- Export models as `.glb` with a skeleton, meshes named `<unit>_LOD0/1/2` and `socket_*` nodes under their joints.
  Use quaternion sign continuity on baked animation takes. Models can carry albedo, normal and ORM textures.
- The asset pipeline imports glTF and writes APAK v2. It reads APAK v2 and ZPAK v1.
  It supports KTX2 BC7 and BC5 textures.
  Where block-compressed uploads are unavailable, streamed textures can decode on the CPU.
- The `<unit>.anim.json` sidecar describes per-clip, per-foot contact intervals, strike and footstep markers,
  root travel, loop flags and run-cycle speed. glTF also supports `KHR_materials_emissive_strength`.

## 9. Toolchain and repo layout

### Toolchain

| Tool | What |
| --- | --- |
| `rustup` | The stable toolchain, pinned in `rust-toolchain.toml` with `rustfmt` and `clippy`. Targets `wasm32-unknown-unknown`, `wasm32-wasip1` and `x86_64-pc-windows-gnu` (built with Zig and `cargo-zigbuild`, `ci/windows-build.sh`). |
| `cargo install` | `wasm-bindgen-cli` (locked to the crate). `cargo-deny` and wasmtime are in the CI image (`docs/ci.md`). `cargo-nextest` and `cargo-xwin` were planned and are not used. |
| apt | `mold` or `lld`, `mesa-vulkan-drivers` (lavapipe, for headless render under WSL), binaryen (`wasm-opt`) |
| meshoptimizer | `gltfpack` |
| npm | `gltf-validator` |
| Playwright browsers | for the web build tests (planned: no job runs a browser) |
| Steam | The Steamworks SDK (redistributable libraries), and a Steamworks partner account when the owner is ready |

Keep the repo on the Linux filesystem on WSL. Cargo over `/mnt/d` is several times slower.

### Layout

```
amper/
  Cargo.toml  rust-toolchain.toml  clippy.toml
  crates/
    amper_core/                fixed tick, det math, RNG, hash, Rules/Predicted, Predictor, replays
    amper_net/                 transport, delta codec + derive, server loop, rooms/lobby, client session
    amper_client/              shell, frame loop, settings, clock, camera, capture
    amper_assets/              glTF import, APAK loading, asset streaming
    amper_render/              wgpu rendering, materials, skinning and render targets
    amper_anim/                clip sampling, blending, IK and sockets
    amper_vfx/                 effects recipes and rendering
    amper_ui/                  screens, layout, text and widgets
    amper_audio/               Kira mixer and sound banks
    amper_input/               action maps and tick input
    amper_platform/            Steam, desktop and web platform services
    amper_tools/               library + `amper` CLI: oracle, replay, scenario, fuzz, parity, capture, showcase, motion, bench
  docs/architecture.md
```
