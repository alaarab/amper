# Amper

Amper is a Rust game engine built around three pieces that fit together: a deterministic rules kernel
(`amper_core`) where a fixed tick, a strict floating-point discipline and state hashing make the same inputs
produce the same bits on every target; server-authoritative netcode (`amper_net`) that sends delta snapshots and
lets a client predict its own seat and reconcile against the server; and a wgpu client (`amper_client` and its
crates) that runs natively on Linux and Windows and in the browser through WebGPU or WebGL2. The engine is
game-agnostic. A game supplies its rules, its replicated view and its presentation code, and the engine supplies
the simulation contracts, the network path, the renderer, animation, UI, audio, input and the verification tools.

**Early access.** This version is `v0.3.30`. Get the [latest release](https://github.com/alaarab/amper/releases/latest) and see the [0.3 release notes](book/src/release-notes-0.3.md).
Try the [scene editor](book/src/editor.md), [physics](book/src/physics.md) and
[self-hosted lobby](book/src/self-hosting.md). APIs may change before release.
See [status](book/src/status.md) for distribution and limitations.

[Why Amper](book/src/why-amper.md) has a short overview, startup measurements and a quickstart.

## What is in the engine

- **Deterministic rules.** `amper_core` provides the `Rules` and `Predicted` traits, a fixed tick, seeded RNG
  streams, canonical state hashing and a predictor that restores a checkpoint and replays pending inputs. Its `det`
  module routes every transcendental through pure-Rust ports of the glibc routines, and its min/max/round follow
  .NET semantics, so the same rules produce the same bits natively and as WASM.
- **Server-authoritative netcode.** `amper_net` carries snapshots and inputs over WebTransport (QUIC), with a
  WebSocket fallback, encodes snapshots as deltas against the newest acknowledged baseline, and runs either a
  server match or a client session with clock sync, input lead and interpolation.
- **A client you can build on.** `amper_client` owns the window, the frame loop and the GPU device. A game
  implements `Game` with `simulate`, `present` and `ui` hooks (plus optional hooks for final animation poses and
  shell events) and the shell calls them in a fixed order each frame.
- **Rendering.** A wgpu forward renderer with skinned and rigid meshes, game-supplied WGSL materials, cascaded
  directional shadows, MSAA, bloom and post-processing, render targets for off-screen scenes, and a WebGL2 path
  for browsers without WebGPU.
- **Animation.** Clips, layers, masks, per-unit state machines, inertialization, two-bone IK, foot locking and
  socket attachment. Steady-state updates allocate nothing.
- **UI.** Screens loaded from JSON, laid out with Taffy and shaped with cosmic-text, with keyboard and gamepad
  navigation, text input, world-space bars and numbers, and a custom-widget escape hatch.
- **Content.** glTF and `.glb` models, KTX2 textures, zstd-compressed `.zpak` packs, and asynchronous loading that
  keeps decoding off the frame thread.
- **The rest of a game.** Kira-backed audio buses and spatial voices, data-driven action maps for keyboard, mouse
  and gamepad, VFX recipes, Steam and desktop platform services, account types, and a self-updater.
- **Verification tools.** `amper_tools` and the `amper` CLI cover network simulation, replay, scenario checks,
  codec fuzzing, trace comparison, headless capture, motion measurements and benchmarks.

## Quick start

Install Git and rustup. Follow the [setup guide](book/src/getting-started.md)
for Linux packages and the pinned Rust toolchain. With a display and GPU,
run these examples from the development branch.

```sh
git clone --branch engine https://github.com/alaarab/amper.git
cd amper
cargo run -p amper_client --example hello_window
cargo run -p amper_client --example lit_scene
cargo run -p amper_client --example skinned_character
```

`hello_window` clears the window to one colour and draws a line of text. `lit_scene` draws a ground plane, three
lit shapes, a sun with shadows, a point light and an orbiting camera. `skinned_character` loads a skinned glTF
and blends idle and wave clips. Pass `-- --procedural` to build the figure in Rust.

`net_game` adds the network: one dedicated server and two windowed clients over the real transport. Run the
server, then the client command in two more terminals:

```sh
cargo run -p amper_client --features net-server --example net_game -- server
cargo run -p amper_client --features net-server --example net_game -- client
cargo run -p amper_client --features net-server --example net_game -- client
```

`-- --selftest` runs a headless server and two clients in one process instead.

Without a display, you can still build the starters:

```sh
cargo build --locked -p amper_client --features net-server \
  --example hello_window --example lit_scene --example skinned_character --example net_game
```

`lit_scene` and `skinned_character` can also render one frame to a PNG without a window (`-- --screenshot FILE`).

[Play four local games](book/src/local-games.md) covers a sliding puzzle, a lunar
landing, a slalom and a strategy game. Each has replay tests and a frame benchmark.
Start with `cargo run -p amper_client --example ice_mail`.

More programs live in `crates/amper_client/examples/`. The `practice` example is a small playable match against
bots and needs the `net` feature (it opens a window, so it needs a display and a GPU):

```sh
cargo run -p amper_client --features net --example practice
```

## Crates

| Crate | What it is |
| --- | --- |
| `amper_core` | Deterministic rules kernel: fixed tick, glibc-exact f32 math, seeded RNG, state hashing and rollback-friendly prediction. |
| `amper_derive` | Derive macros for the compact and delta wire encoding. |
| `amper_net` | Transport, delta replication, server loop and client session for deterministic netcode. |
| `amper_client_core` | Shared presentation types and fixed-capacity storage used by the client crates. |
| `amper_assets` | Asset import, packing and asynchronous loading for glTF, KTX2 and `.zpak`. |
| `amper_anim` | Allocation-free skeletal animation: clips, layers, state machines, inertialization, IK and foot locking. |
| `amper_render` | wgpu scene renderer: passes, materials, skinning, shadows, post-processing and a WebGL2 fallback. |
| `amper_vfx` | VFX recipes and presenter-facing quad batches: particles, flipbooks, trails, beams, decals and telegraphs. |
| `amper_ui` | Retained screen and world UI: data-driven screens, Taffy layout, cosmic-text shaping and widgets. |
| `amper_audio` | Game audio buses, sound banks and bounded spatial voice playback built on Kira. |
| `amper_input` | Data-driven action maps, bindings, keyboard/mouse/gamepad input and frame-to-tick latching. |
| `amper_platform` | Platform services for the client: Steam, web and desktop. |
| `amper_client` | Game-agnostic client shell and presentation facade tying the render, animation, UI, audio and input crates together. |
| `amper_dylib` | Dylib re-export of `amper_client` for fast iterative native linking. |
| `amper_update` | Self-update for a packaged game: hash manifest, download, verification, atomic swap and relaunch. |
| `amper_accounts` | Username policy, password authentication and remembered sign-in sessions shared by clients and servers. |
| `amper_tools` | Verification kit: scenarios, replay, fuzzing, parity checks, benchmarks and native-versus-WASM comparison. |

## Platforms

| Platform | Graphics | Status |
| --- | --- | --- |
| Linux | Vulkan | Built and tested in CI. |
| Windows | Vulkan by default, D3D12 as the fallback and selectable | Cross-built and checked in CI. |
| Browser | WebGPU, with a WebGL2 fallback build | Built and tested with headless Chrome. |
| macOS | Metal | The client selects Metal on macOS and the code is cross-linted for `aarch64-apple-darwin`, but no CI job builds or runs it. Treat macOS as unverified. |

The browser build is single-threaded. On the web, WebGL2 omits compute, storage buffers and float render targets,
so stateful VFX particles simulate on the CPU and bloom is unavailable.

## Requirements

- Rust 1.100 or newer. `rust-toolchain.toml` pins 1.100.0 and lists the `wasm32-unknown-unknown`,
  `wasm32-wasip1` and `x86_64-pc-windows-gnu` targets. The workspace uses edition 2024.
- A GPU and driver that wgpu supports: Vulkan on Linux, D3D12 or Vulkan on Windows, WebGPU or WebGL2 in a
  browser.
- On Linux, install `pkg-config` and the ALSA, udev and D-Bus development packages (`libasound2-dev`,
  `libudev-dev`, `libdbus-1-dev`) if your distribution does not already provide them, plus a Vulkan loader and
  driver. The Getting Started chapter of the book lists the packages CI installs.

## Documentation

- [Why Amper](book/src/why-amper.md) — what the engine is, startup numbers and a quickstart. The same
  content is in `site/`, the project's landing page.
- [The Amper Book](book/) — the guide: getting started, your first scene, animated characters, the frame, netcode,
  UI, the browser build, a crate reference and the current status. Build it with `mdbook build book`.
- [Examples](crates/amper_client/examples/) — from `hello_window` to a dedicated server and two clients.
- `cargo doc --open` — the API reference.
- `docs/` — engineering notes, specifications and the [release process](docs/releases.md).

## Licence

Licensed under either of

- Apache License, Version 2.0 ([LICENSE-APACHE](LICENSE-APACHE))
- MIT license ([LICENSE-MIT](LICENSE-MIT))

at your option.

Unless you explicitly state otherwise, any contribution intentionally submitted for inclusion in the work by you,
as defined in the Apache-2.0 license, shall be dual licensed as above, without any additional terms or conditions.

## Getting help

Search [GitHub issues](https://github.com/alaarab/amper/issues) for known problems.
[Report vulnerabilities privately](https://github.com/alaarab/amper/security/advisories/new).
