# Why Amper

Amper is a Rust game engine. Games built on it run natively on Linux and Windows, and in the browser through
WebGPU with a WebGL2 fallback. The engine is game-agnostic. Your game supplies its rules, its replicated view and
its presentation code. The engine supplies rules and netcode, rendering, animation, UI, audio, input, an editor and
the tools that check a game behaves the same everywhere.

Amper is in early access. The current release is 0.3.26. The code is on
[GitHub](https://github.com/alaarab/amper) under MIT or Apache-2.0.

## Three pieces that fit together

**A deterministic rules kernel.** `amper_core` runs the simulation on a fixed tick with seeded random streams and
canonical state hashing. Every transcendental goes through pure-Rust ports of the glibc routines, so the same
inputs produce the same bits natively and as WebAssembly.

**Server-authoritative netcode.** `amper_net` carries snapshots and inputs over WebTransport (QUIC), with a
WebSocket fallback. It sends snapshots as deltas against the last state the client acknowledged. A client predicts
its own player and reconciles against the server. You write the rules once, and the client and server run the same
simulation.

**A wgpu client.** `amper_client` owns the window, the frame loop and the GPU device. A game implements `Game` with
`simulate`, `present` and `ui` hooks, and the client calls them in a fixed order every frame.
[The frame](the-frame.md) follows one frame through them.

## What is in the engine

- **Rendering.** A wgpu forward renderer with skinned and rigid meshes, WGSL materials, cascaded and local
  shadows, MSAA, bloom, post-processing, render targets and a WebGL2 path.
- **Animation.** Clips, layers, masks, state machines, inertialization, two-bone IK and foot locking. Steady-state
  updates allocate nothing.
- **UI.** Screens loaded from JSON, laid out with Taffy and shaped with cosmic-text, with keyboard and gamepad
  navigation and text input.
- **Audio and input.** Kira-backed audio buses and spatial voices. Data-driven action maps for keyboard, mouse and
  gamepad.
- **2D and physics.** Sprites, tilemaps and 2D physics. Rapier 3D physics with a character controller.
- **Editor.** A [live scene editor](editor.md) with an inspector, profiler and debugger panels,
  [Rhai scripting](scripting.md) and a visual shader editor.
- **Verification tools.** The `amper` CLI runs network simulation, replay, scenario checks, codec fuzzing, trace
  comparison, headless capture and benchmarks.

The [crate reference](crate-reference.md) lists every crate.

## Fast to the first frame

Every release is measured before it is tagged. `ci/perf-check.sh` launches the engine's `practice` example and
checks the time from process start to the first frame on screen against budgets.

For v0.3.9 the check ran on Windows, on a desktop with an Intel Core i7-12700K and an NVIDIA GeForce RTX 3080:

| Launch | First frame |
| --- | --- |
| Cold, empty pipeline cache | 405 ms |
| Warm, pipeline cache from an earlier run | 379 ms |
| Menu-first, first menu frame | 329 ms |
| Menu-first, first scene frame | 546 ms |

The cold, warm and menu-first launches use Vulkan. Direct3D 12 launches reached the first frame in under 330 ms with
either shader compiler, DXC or FXC, because the engine keeps compiled shaders on disk between launches. A menu-first
game draws its menu while the scene shaders compile; see
[The frame](the-frame.md#show-a-menu-while-desktop-shaders-compile).

Version 0.3.9 also fixed a startup cost in a shipped game with about 250 VFX mesh slots. The engine checked the same
shader once per slot; it now checks it once per quality preset. On the same hardware with Direct3D 12, median of
four runs:

| Launch | v0.3.8 | v0.3.9 |
| --- | --- | --- |
| Fresh profile | 4.29 s | 1.75 s |
| Warm | 4.19 s | 1.62 s |

These are measurements on one machine, not guarantees. Check your own game on your own hardware.

## Quickstart

Install Git and rustup. On Linux, install the packages listed in [Set up Amper](getting-started.md).

Clone the development branch and open a window:

```sh
git clone --branch engine https://github.com/alaarab/amper.git
cd amper
cargo run -p amper_client --example hello_window
```

Build the `amper` CLI and create a starter next to the checkout. The templates are `blank`, `third-person`,
`top-down`, `platformer`, `multiplayer` and `vr`:

```sh
cargo build -p amper_tools --bin amper
target/debug/amper new Orbit --template third-person --renderer high --folder ..
cd ../Orbit
cargo run
```

The starter links to your engine checkout. [Start a project](project-manager.md) covers the project manager and
each template.

A shipped game pins an exact release tag. Put both lines in the root `Cargo.toml` of the game's workspace and keep
the two tags the same:

```toml
[dependencies]
amper_client = { git = "https://github.com/alaarab/amper.git", tag = "v0.3.26" }

[patch.crates-io]
wgpu-hal = { git = "https://github.com/alaarab/amper.git", tag = "v0.3.26" }
```

The patched `wgpu-hal` lets Direct3D 12 keep compiled shaders between launches. Without it a Windows build does not
compile. Read the [release policy](release-policy.md) before changing versions.

## Where it stands

Linux with Vulkan is built and tested in CI. Windows uses Direct3D 12 by default with Vulkan selectable; CI
cross-builds it, and the numbers above come from a real Windows desktop. Browser builds use WebGPU with a WebGL2
fallback and run single-threaded. macOS is unverified.

APIs, data formats and the network protocol can change between minor releases. Each minor release ships a
migration guide, and patch releases are meant to fix bugs only, which the 0.3 line [does not follow](release-policy.md#versions). Read [Status and roadmap](status.md) and the
[0.3 release notes](release-notes-0.3.md) before you choose a version.
