# Status and roadmap

Amper is early access. This chapter is the honest version of what that means: what you can rely on, what will
change, and what the engine does not do yet.

## Version and distribution

This book covers 0.3.26, tagged `v0.3.26`, and later development on `engine`.
See the [0.3 release notes](release-notes-0.3.md).
Publication is controlled per crate. For example, `amper_tools` sets `publish = false`.
`amper_client` omits that setting. That alone does not mean it is on crates.io.

For the [setup tutorial](getting-started.md), use this development dependency.

```toml
amper_client = { git = "https://github.com/alaarab/amper.git", branch = "engine" }
```

For a game outside this workspace, include the matching `wgpu-hal` patch in the
workspace root. [Set up Amper](getting-started.md#6-write-a-game-crate-by-hand)
shows both Git and local path versions.

For a released game, use an exact release tag. Read the [release policy](release-policy.md)
before changing versions. The development branch can change APIs and data formats.

## What to try in 0.3

1. Open the [live scene editor](editor.md). Move a block in the viewport,
   edit its position in the inspector and save. Review the changes in the scene JSON.
2. Step a [3D physics world](physics.md) with `amper_physics`. Try the rigid bodies,
   hinged door and raycast. For 2D, build a [platformer](physics-2d.md).
3. Run the [self-hosting example](self-hosting.md). `amper_lobby` keeps parties
   and listings in memory. Restarting the service clears them. Use `amper_net`
   for the match itself.

## Experimental features in 0.3

- [Parent-relative placement](editor.md#arrange-a-group) lets children follow their parent when you opt into **Local**. World space remains the default.

## Historical renames in 0.2.0

Old names keep deprecated aliases where the release could add one, and the wire formats and recipe strings still
accept the old values. New code should use the right-hand column.

| Old | New |
| --- | --- |
| `MaterialModule::textures: Vec<Texture>` | `Vec<ModuleTexture>` (`texture.into()`) |
| `Look.team` | `Look.color` |
| `Bar.shield` | `Bar.overlay` |
| `PlateLayout` | `BarLayout` (deprecated alias kept) |
| `Priority::Cast` | `Priority::Minor` (deprecated const kept) |
| `Priority::Contact` | `Priority::Major` (deprecated const kept) |
| `Priority::Ultimate` | `Priority::Critical` (deprecated const kept) |
| `Order::Signature` | `Order::Default` (deprecated const kept) |
| `Order::GameplayTelegraph` | `Order::Overlay` (deprecated const kept) |
| `Anchor::Unit` | `Anchor::RigBody` |
| `SpawnParams.team` | `SpawnParams.tint` |
| recipe colour `team` | recipe colour `tint` |
| `CursorReticle::CanCast` | `CursorReticle::Active` (deprecated const kept) |
| `CursorReticle::OutOfRange` | `CursorReticle::Disabled` (deprecated const kept) |
| `CursorImages { can_cast, out_of_range }` | `CursorImages { active, disabled }` |
| feature `practice-window-only` | feature `example-window-only` |
| `Z_CLIENT_SCREENSHOTS` | `AMPER_CLIENT_SCREENSHOTS` (old name a deprecated fallback) |

## What is reasonably stable

These parts have settled enough that a small game can build on them without expecting a redesign:

- **`Rules` and `Predicted`.** The traits are small and the kernel's determinism rules are enforced by lints and
  tests. A rules world written against them should survive most engine changes.
- **`app::run` and the `Game` hooks.** The three required hooks and the phase order are the shape of the client.
  Contexts may gain fields, but a game that uses the documented fields keeps working.
- **The scene submission API.** Registering a model and a material once, then submitting meshes, lights and a
  camera each frame, is the core rendering contract.
- **Asset loading by `ModelId`.** Requesting a model, polling for completion and registering it with the renderer
  is stable in shape.
- **The `amper` CLI's existing commands.** `netsim`, `fuzz codec`, `pack`, `motion` and `golden` are used by CI and
  change with it.

## What will change

- **Netcode APIs.** The replication traits, session configuration and
  transport setup are likely to move as more games use them. The wire format has a protocol version and can
  change with it.
- **UI data format and style keys.** New widgets and style properties are still being added. A screen file that
  works today may need a new key or a renamed node tomorrow.
- **VFX recipes.** The recipe schema grows with the effects the games need.
- **Platform and Steam integration.** `amper_platform` is feature-gated and the Steam path depends on the SDK.
  The API is likely to change when more of it is exercised outside the original game.
- **Feature names and defaults.** Browser features, `net` and the development features are stable in intent but
  not frozen.
- **Capture and tracing formats.** The tools are for the team first; their CSV and JSON output can change.

## Known limitations

**macOS is unverified.** The client selects Metal on macOS, and CI cross-lints the workspace for
`aarch64-apple-darwin`, but no job builds or runs a macOS binary. Do not treat macOS as a supported platform until
that changes.

**Windows is cross-built, not run here.** CI cross-compiles the Windows client and checks its size. That proves
the code compiles and links for the target; it does not prove a particular Windows machine runs it. Test on your
own hardware.

**The browser is single-threaded and WebGL2 is reduced.** There is no worker-based simulation or asset decode
pool. WebGL2 has no compute, no storage buffers and no float render targets without an extension, so stateful
particles run on the CPU and bloom uses a reduced pass. A WebGPU browser gets the full renderer.

**The asset pipeline is narrow.** It reads glTF and `.glb`, KTX2 textures and `.zpak` packs. It does not import
FBX, Blender files, sprite sheets or audio authoring formats beyond what Kira's decoders read. Custom
materials are WGSL or a [visual shader](visual-shader.md) graph, which the engine turns into WGSL.

**The engine ships no fonts, sounds or textures.** A game supplies its own licensed content. `hello_window`
includes one font for its example, and the UI needs a font before it can lay out text.

**Steam needs the SDK and a feature flag.** The `steam` feature is off by default so a build without the Steam
SDK still links. Achievements, the overlay and Steam Input are only present in a build that enables it.

**The docs are partial.** This book is new. `docs/` contains specifications written for the engine team, some of
which describe a design that has since changed. Read them as engineering notes, not as a tutorial. When a
specification and the code disagree, the code and `cargo doc` win.

## What comes next

The near-term work is less about new subsystems and more about making the existing ones predictable:

- Finish the missing documentation, starting with the asset pipeline and the content-authoring path.
- Stabilise the public API around `amper_client` and `amper_core`, and reduce the number of breaking changes a
  small game sees.
- Verify macOS with a real build and run, or state clearly that it is unsupported.
- Broaden the browser check and the golden images so a rendering change is caught before it reaches a game.
- Extend determinism testing to every commit, including native-versus-WASM comparisons.

None of those are promises with dates. The engine is being built alongside the games that use it, and the order
can change when a game needs something else first.

## If you build on it now

Pin a release tag. Keep your rules world behind the `Rules` and `Predicted` traits so a kernel change is local. Keep
presentation code in your own crate rather than modifying the engine, and report the places where the engine's API
made that hard. That is the feedback that shapes the next revision.

## Getting help

Search [GitHub issues](https://github.com/alaarab/amper/issues) for known problems.
[Report vulnerabilities privately](https://github.com/alaarab/amper/security/advisories/new).
