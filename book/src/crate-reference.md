# Crate reference

The workspace is a set of small crates rather than one library. Most games depend on `amper_client` only: it
re-exports the presentation crates, so `amper_client::render`, `amper_client::ui` and the rest are available
without a second dependency line. Use a crate directly when you need it without the client shell — in a dedicated
server, a build tool or a test that should not compile a renderer.

Run `cargo doc --open` for the full API. The documentation build was checked for the whole workspace with
`cargo doc --no-deps`; the `--open` flag only opens the result in a browser. Every crate's `src/lib.rs` also starts
with a front page that lists its main types, features and a short example.

## The core two

### `amper_core`

Deterministic rules kernel: fixed tick, glibc-exact f32 math, seeded RNG, state hashing and rollback-friendly
prediction. It defines `Rules`, `Predicted`, `Tick` and `Seat`, the `det` math module, `Hasher64`, `Vec2`, `Rng`,
`Predictor` and the bit-packed `wire` codec. It has no IO and no rendering, and builds for native and wasm32.

Use it directly when you are writing a headless simulation, a server or a test. It has no Cargo features.

### `amper_derive`

Derive macros for the compact and delta wire encoding. `#[derive(Wire)]` writes every field; `#[derive(Delta)]`
writes a change mask and the changed fields against a baseline; `#[derive(DeltaEnum)]` implements both for a
fieldless enum. Field attributes pick the integer width, position quantisation, float XOR coding, lists, strings
and spawn-only fields.

Use it whenever a replicated type is not a primitive. It is a proc-macro crate and has no features.

## Simulation and network

### `amper_net`

Transport, delta replication, server loop and client session for deterministic netcode. It defines `Replicate` and
`PredictReplication`, `ServerMatch` and `ServerLoop`, `ClientSession`, the `Transport` and `ServerTransport`
traits, the snapshot framing, entity slots, the baseline ring, the priority accumulator and the acknowledged event
ring. It names no game concepts.

Use it directly in a dedicated server, where the renderer is not wanted. The codec and the pure-logic match loop
build with no features. `server` adds the tokio, QUIC and WebSocket server transports and certificate helpers;
`client-native` adds native WebTransport and WebSocket clients; `client-web` adds the browser clients; `acme` adds
ACME certificate provisioning; `heap-scopes` adds allocation tags.

### `amper_client_core`

Shared presentation types and fixed-capacity storage: `FrameTime` and `Timelines`, the generational `Pool` and
`Handle`, `Capacities`, `PaletteArena`, `DataPath` and `DataRoot`, socket and rig ids, and a re-export of `glam`.
It depends on no other Amper crate and performs no IO.

Use it when a presentation crate or a test needs the shared vocabulary without the shell. The `heap-scopes` feature
adds allocation tagging for heap reports. Direct asset reads and animation setup carry tags too.
Use `heap::snapshot().unscoped()` for the bytes outside a guard (the same row as `other`).

#### Log the live heap

Enable `heap-scopes` on `amper_client_core`. Install the wrapper once in the application.
If you have a global allocator already, wrap that allocator in place of `System`.

```rust
use amper_client_core::{heap, heap_scope};
use std::alloc::System;

#[global_allocator]
static ALLOCATOR: heap::Scoped<System> = heap::Scoped::new(System);

fn main() {
    let cache = heap_scope!(Game("cache"), vec![0_u8; 4096]);
    println!("{}", heap::report());
    std::hint::black_box(cache);
}
```

At readiness, send `heap::report()` to your logger. Each nonempty scope gets a line such as
`game/cache: 4096`, largest first. The final `unscoped` line covers allocations outside a guard.
The `total` includes them. Counts cover live requested Rust bytes, excluding tagging overhead,
JavaScript buffers and GPU memory. Concurrent native allocations can move during sampling.

## Presentation

### `amper_client`

Game-agnostic client shell and presentation facade. It owns the window, the frame loop, the GPU device, settings,
the camera and headless capture, and re-exports the crates below. A game implements `Game` and calls `app::run`.

The [four local games](local-games.md) use the default features. Native `Headless`
screenshots and frame statistics work without `capture`. The `net` feature
enables `amper_client::net` and the `practice` example. Use `net-server` for
`net_game` and the browser check.

Select exactly one of `webgpu` and `webgl2` on wasm32. The `steam` feature
links Steam through `amper_platform`. Use `dev` for asset hot reload,
`heap-scopes` for allocation tags, `debug-link` for optimized profiling and
`agent` for the debug playtester. The `dynamic` feature is reserved for a
dynamically linked build. Use `example-window-only` to build the practice
example without its benchmark and capture CLI. The default feature `physics`
builds `anim::ragdoll` and foot planting. A game that uses neither sets `default-features = false` and skips the
physics engine.

### `amper_assets`

Asset import, packing and asynchronous loading for glTF, KTX2, zstd and `.zpak`. One parser serves the runtime and
the import tools, so a build step and the game read the same file the same way. `Assets::request` returns a stable
`ModelId` before the data arrives. In a browser, the first load of a pack streams. `Assets::poll` reports
`GeometryReady` and then each `MipReady` before `Ready`. At `GeometryReady`, `model(id)` and `revision(id)`
are available and rigs can bind, but the texture list is empty. A failed stream withdraws that model.
Wait for `model_complete(id)` to finish loading or use `prepare_models` to wait for upload too.
For publication only at completion, use `request_path(path, None, false)`.

After the GPU has the complete revision, call `assets.release_uploaded_to_path(id, revision)` only if
the embedded model's path or browser URL serves the same content. This frees the slot's embedded source,
texture pixels and mesh upload buffers. Use `assets.reload_released(id)` to restore upload data.
Keep the default for offline content that exists only in memory.

Use it directly in an asset pipeline or a tool. The `dev` feature watches sources on native for hot reload.

### `amper_anim`

Skeletal animation: clips, layers and masks, per-unit state machines, inertialization, speed and orientation
warping, two-bone IK, foot locking and sockets. Rigs and commands live in fixed storage, so steady-state updates
allocate nothing.

Use it directly in a headless animation test or a motion tool. The default feature `physics` builds `ragdoll` and
`modifiers` foot planting.

### `amper_render`

wgpu scene renderer: skinned and rigid meshes, game-supplied WGSL materials, instancing, cascaded directional
shadows, MSAA, SSAO, bloom, post-processing, render targets and the WebGL2 path. `RenderSetup` registers models and
materials once; `Scene` is submitted fresh each frame.

To add film grain, call `setup.set_film_grain(Some(FilmGrain { strength: 0.2, rate_hz: 24.0, seed: 7 }))`
before creating the renderer. Strength runs from 0 to 1. Set `rate_hz` to zero to hold one pattern.
Every preset applies grain after grading and leaves UI and preview targets clean. Grain defaults to off.

Features: `webgpu` and `webgl2` select the browser backend; `fxc` exposes the D3D12 HLSL for offline checks on
Windows shaders. A game that only submits scenes through `amper_client` rarely needs this crate directly, but a
tool that renders without the shell does.

### `amper_vfx`

Effect recipes and presenter-facing instance calls: particles, flipbooks, trails, beams, decals, lights and
telegraphs. Recipes are JSON and instances are anchored to a point, a rig or a moving socket.

For smoke that darkens the scene, set a mesh material slot to
`{"blend":"alpha_over","color":[0.1,0.1,0.1],"opacity":0.5}`.
Mesh `alpha` and `additive` both add light. On HDR frames a positive
`emission_limit` can raise the cap on a bright core without changing its opacity.
LDR frames keep the default caps.

Use it directly when an effect tool or a test needs to spawn and advance effects without a window. Features:
`webgpu` and `webgl2` follow the renderer's browser backend.

### `amper_ui`

Retained screen and world UI: screens from JSON, Taffy layout, cosmic-text shaping, focus and gamepad navigation,
text input, images and render targets, world-space bars, numbers, labels and markers, and a custom-widget escape
hatch.

Use it directly in a UI screenshot test or a headless layout check. Features: `webgpu` and `webgl2` follow the
renderer's browser backend.

### `amper_audio`

Buses, sound banks, music and bounded spatial voice playback on Kira. A presenter asks for a sound at a UI point, a
world position or a rig; the mixer resolves distance, attenuation, ducking and fades. Native uses Kira through
`cpal`; the browser uses Web Audio.

At init, call `audio.register_bus(BusSpec::new("impacts").parent(Bus::Sfx).voice_limit(6).gain(0.8))`
to add a bus and get its `BusId`. Use `"bus": "impacts"` in sound banks or look up the handle
with `audio.bus("impacts")`. Wrapped banks can also declare buses in a `buses` array, with each
parent registered before its children. Descendants inherit their ancestors' gain, ducking and
voice limits. Existing `Bus` variants and the five settings sliders continue to work.

#### UI feedback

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
#### Music timing and layers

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
#### Voice policies and mix snapshots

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
Cutoff ranges from 20 Hz to 24 kHz (bypass). Omitted buses return to a gain of 1 and bypass.
Use `audio.snapshot(&[], 0.3)` to clear all overrides, including during a transition.

Use it directly only if you are building a different mixer front end. It has no features.

#### Checking audio assets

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

### `amper_input`

Data-driven action maps, bindings and frame-to-tick latching. `Input` turns window and gamepad events into named
action values; `TickLatch` carries press and release edges to the next simulation tick exactly once. It also holds
the cursor state and the dead zones.

The optional native `sdl2` feature adds the [SDL controller driver](controllers.md#give-each-player-a-pad).
The [keyboard example](controllers.md#bind-a-key) uses the default input backend through `amper_client::input`.

### `amper_platform`

Platform services behind one `Platform` trait: achievements, stats, rich presence, the overlay, invites, join
requests, Web API tickets and optional controller actions. `default_platform` picks Steam when its feature is on
and the process runs under Steam, the web implementation in a browser, and a desktop fallback otherwise.

Use it directly in a game that already has its own window. The `steam` feature links `steamworks` and enables
Steam Input on native.

### `amper_dylib`

A dynamic-library build of `amper_client` for fast iterative native linking. A development build links this crate
so a code change does not relink every dependency. Shipping builds use `amper_client` directly. It is native only.
It forwards `dev` and the default feature `physics` to `amper_client`. Its hot-reload support always builds the physics
engine.

## Shipping and accounts

### `amper_update`

Self-update for a packaged game: a manifest of files, sizes and SHA-256 hashes; a release directory a server can
serve; planning, downloading, verification, an atomic swap with a backup, cleanup and relaunch. The transport is
the caller's, so an update fits into the game's own loading screen. Manifests are signed with an Ed25519 release key, and
clients check them with `Manifest::parse_signed` ([Ship signed updates](self-update.md)).

Use it directly in a launcher or a dedicated update binary. It has no features.

### `amper_accounts`

Account names, credentials and password sign-in shared by clients and servers: request and reply types, secret
wrappers that keep passwords and tokens out of logs, the display-name policy, and the name validation used by both
ends.

Features: `client-native` builds the remembered-session module for a native client; `server` builds the SQLite and
Argon2 account service. The base types build for native and wasm32.

## Tools

### `amper_tools`

Verification tools: network simulation, trace comparison, golden-image reports, motion measurement, asset packing
and a native-versus-WASM runner. The tools are generic over a game's rules and replicator. The `amper` binary
exposes the parts that make sense from a shell: `netsim`, `fuzz codec`, `pack`, `motion`, `third-party` and
`golden`.

Use it in CI or when you need a deterministic network run without a server. The `golden` feature builds the
golden-image module, which needs the client, PNG and glTF. It is native only.

The default features `cli` and `editor` build the `amper` command and the desktop editor. A game that links only
`netsim`, `parity`, `capture` or `golden` turns them off and skips the desktop editor, plugin and scripting packages:

```toml
amper_tools = { git = "https://github.com/alaarab/amper", tag = "vX.Y.Z", default-features = false, features = ["golden"] }
```

Add `editor` for a binary that calls `amper_tools::editor::run`. Cargo merges features across a workspace build, so
enable `editor` only through an optional feature of the crate that hosts the editor.

## Choosing a dependency

For a game, depend on `amper_client`. Add `amper_core` only if you want the rules types in a crate that does not
build the client, such as a shared rules library used by both a server and a client. Add `amper_net` for a server
binary. Everything else is reachable through the facade and does not need its own dependency line unless you are
building a tool that deliberately leaves the shell out.

## Impact recipes

Load `crates/amper_vfx/recipes/impacts.json` with `Vfx::load_recipes`.
Spawn `sweep` at an `Anchor::Socket` on the same rig as the numeric
`tip_socket` in the recipe. Set that index to the second socket on your rig.
Each trail sample joins the previous pair with two triangles. Missing poses
break the strip. Ordinary trails still use a camera-facing width.
Each trail layer keeps up to 16 samples of its own, spaced over its duration
(`seconds`, default 0.205 s) on its own clock.

Spawn `shockwave`, `scorch` and `blood` at a point on the ground.
The ring uses a decal size curve in metres and requires opaque scene depth.
A positive `decal_limit` on a transient decal-only recipe fades it to zero
and replaces the oldest matching spawn at capacity. Retained spawns reject
these recipes. Omit the limit for the original pool and fade behavior.
