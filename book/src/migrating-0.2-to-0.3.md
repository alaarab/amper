# Migrate from 0.2 to 0.3

## Before you start

1. Back up saves, cloud copies, checkpoints, input logs and their reference hashes.
   Keep a working 0.2 build, its lockfile, source assets and packs.
   Before changing the pin, follow the [prefab checks](#editor-and-project-files)
   for instances that must keep their current children.
   Record a short replay and take a picture on each quality tier.
2. Pin the `v0.3.5` tag in your engine checkout or in every Git dependency.
   Update `AMPER_REV` if you use it. After publication, change registry
   `amper_*` requirements from `0.2` to `0.3` together. Include tools, servers,
   build dependencies and plugins. With an older lockfile, run
   `cargo update -p serde_json` first because `amper_net` requires `serde_json ^1.0.157`.
   Rebuild the editor and any dynamic libraries.
3. Use Rust 1.100 or newer. Run `cargo check`, then `cargo tree -d`.
   Resolve mixed engine versions and commit the refreshed lockfile.
   Check your development features as well as the shipping build.
   The edits below show what to add to full literals. Keep your own values.
   Add `..` to exhaustive struct patterns that ignore new fields.

## Rendering

1. Update asset constructors. Material lobes describe extra surface effects.
   Model LODs store lower detail meshes. Both default to no extra data.
   Existing literals with struct update syntax already get the defaults.
   The last texture slot holds the coat normal. Preserve the first seven
   entries in order. Append `None` to explicit arrays and add an eighth
   binding to array patterns. In wrappers around `material_file::resolve`,
   change `&[Option<PathBuf>; 7]` to `&[Option<PathBuf>; 8]`. Prefer `MAPS.len()` to a hard-coded count.

   Apply these edits inside your literals and matches.

   | Type | 0.2 | 0.3 |
   | --- | --- | --- |
   | `Material` | `emissive_texture: map,` | `emissive_texture: map, lobes: Default::default(),` |
   | `Model` | `meshes,` | `meshes, lods: Default::default(),` |
   | `Surface::maps` | `[Option<PathBuf>; 7]` | `[Option<PathBuf>; MAPS.len()]` |
   | `PostProcess` | `exposure_ev: ev,` | `exposure_ev: ev, input: PostInput::LegacyDisplay,` |
   | `DebugView` | `DebugView::ShadowMap3 => "shadow-map-3",` | Keep that arm and add `DebugView::Lod => "lod",` |

   ```rust
   use amper_assets::{Material, Model};
   use amper_assets::material_file::{Surface, MAPS};
   use amper_render::{DebugView, PostInput, PostProcess};

   fn before_geometry_edit(model: &mut Model) {
       model.lods.clear();
   }

   fn defaults() {
       let material = Material { lobes: Default::default(), ..Default::default() };
       let model = Model { lods: Default::default(), materials: vec![material],
                           ..Default::default() };
       let surface = Surface { maps: [const { None }; MAPS.len()], ..Default::default() };
       let post = PostProcess { input: PostInput::LegacyDisplay, ..Default::default() };
       let label = match DebugView::Lod {
           DebugView::Lod => "lod",
           other => other.name(),
       };
   }
   ```

2. Keep existing PBR JSON. Omit `lobes` for zero strengths.
   Check [coat and scattering](material-lobes.md) on High. WebGL2 and Mobile
   use base PBR. Reimport a rigid glTF and move the camera back in the
   [LOD view](mesh-lod.md). Automatic simplification can change silhouettes.
   Keep authored levels for precise control. If you replace, reorder or
   simplify imported geometry, call `model.lods.clear();` first. Levels
   use mesh and primitive positions as keys. Stale indices can draw the
   wrong vertices or invalidate packs. Regenerate matching levels or
   upload at full detail. Check pack compatibility below.
3. Keep `LegacyDisplay` for shaders that already encode display values.
   Bloom mixes in blur and `threshold` controls radius. For an entirely
   linear view, change `setup.post.input` to `PostInput::Linear` and present
   to an sRGB target. The flag performs no decoding. Linear bloom adds light
   above 0.75 in the brightest channel before exposure. Manual EV works
   on reduced tiers too. Use intensity 1.0 for the ramp or 0.19 for the default.
4. Medium and WebGL2 now run enabled bloom at quarter width and height
   with up to three RGBA8 levels. Values above one clip. High retains HDR.
   Mobile skips bloom. Disable bloom on Medium to match 0.2.
   Run `cargo test -p amper_render --test scene_pixels image_linear_bloom_ramp -- --nocapture`.
   Expect the first three-byte halo at 0.75 or 0.80. Prefix the command
   with `AMPER_RAMP_GL=1` to check OpenGL on a supported machine.
5. Keep constructing `Scene` and `RenderSetup` through their defaults.
   Per-frame occluders and real-time GI start empty. With fog enabled,
   High can use a volume. Set `setup.volumetric_fog` to false for analytic fog.
   Compare frame time and GPU memory with your baseline.
6. Recount fragment textures in custom passes. Scene bindings now take
   one more slot for opaque, outline, silhouette, transparent and VFX
   coverage passes. On a 16-texture device, stock opaque extensions can
   add two textures instead of three. Transparent extensions can add one
   instead of two. Combine masks into channels or remove an extra sampler
   and its texture. If you copied the scene sampling layout, add the
   fragment depth texture `local_depth` at group 2, binding 3 with WGSL
   type `texture_depth_2d`. Check the most demanding pass on WebGL2.
7. Rebase custom WGSL patches on the current stock shader. The shader's
   `Surface` now includes `coat`, `grain` and `scatter` after `mode`.
   If you call the stock helper, change `environment_brdf(b, world)` to
   `environment_brdf(b, world, baked)`. Pass `vec3(0.0)` for no baked light.
   Stock PBR now includes baked diffuse for materials below full metallic.
   Remove any duplicate baked contribution from custom lighting.
   Check that startup uses the quality you chose in `InitCx`. Native pipeline
   creation can run on a worker. Keep window operations on the main thread.
8. If you copied the WGSL `Frame` uniform, append these fields after
   `decal_count` in order. Keep the CPU buffer layout in sync.

   ```wgsl
   local_clip: array<mat4x4<f32>, 12>,
   cone_widths: array<vec4<f32>, 8>,
   gi: array<vec4<f32>, 768>,
   ```

9. Replace the six-argument `Brdf` constructor in stock shader extensions.
   The helper computes the extra tangent axis and coat normal and supplies
   the three new lobe vectors. Pass the geometric normal before normal mapping.

   ```wgsl
   // Before
   let b = Brdf(base, metal, rough, n, view, max(dot(n, view), 0.0001));
   // After
   let b = material_brdf(v, geometric, base, metal, rough, n, view,
                         surface.coat, surface.grain, surface.scatter);
   ```

   A validation failure can substitute the stock material. Inspect shader
   diagnostics and confirm a distinctive custom effect is visible on each backend.
   The watcher now waits 25 ms after a WGSL change, down from 100 ms.
   Generate into a temporary file and replace the shader atomically so
   the watcher sees a complete file.

## Editor and project files

1. Audit every `prefab` string in scenes and nested prefabs. The loader
   rejects empty paths and paths rooted on the host. Windows also rejects
   drive prefixes such as `C:props`. Unix may read a Windows path as a
   filename. Remove drive letters on every platform. Resolve each link relative to the file
   containing it. For `scenes/main.json`, change `C:/work/props/tree.json`
   to `../props/tree.json` if both folders sit under `work`.
2. Check all eight texture keys in standalone materials. A texture path is
   relative to the project root, even for a nested material. The reader
   refuses empty paths, paths rooted on the host and Windows drive prefixes.
   Replace `"normal_texture": "C:/art/rock.png"` with a project-relative path
   such as `"normal_texture": "textures/rock.png"`. `../` paths to an
   external asset root on the same drive still work, and the editor's picker
   writes them. The picker refuses a texture on another Windows drive: copy
   it onto the project's drive.
3. In 0.2, compare each instance's stored child IDs with its source prefab.
   Look for deleted children and local copies under new names. The old loader
   resolved only stored entities. Now it adds missing source children at
   `instance/child` with the instance's translation offset. This can bring back
   a removed entity or duplicate a local copy. To freeze a branch, select
   its instance root in 0.2, choose **Make Local** and save a scene copy.
   Repeat for separately linked nested instances. This stops future inheritance.
4. Open the copy in 0.3. Compare entity IDs, child counts and transforms.
   A missing source child with no overrides can disappear. For an edited
   child, restore the source or point its `child` link at the new name.
   Restore missing inherited fields or retarget their overrides. Save and reopen.
   New sparse overrides can include `placement` and `angles`. Keep originals
   for older editors. The environment editor reads `.sky.json` when there is
   no `.environment.json`. Save and ship the new file beside the scene.
5. Review export tools that call `tree::save_branch`. The exported JSON
   can preserve prefab links and omit unchanged descendants. Package every
   referenced prefab recursively. Keep their relative locations. Break
   cycles and keep each chain to at most 32 files. Make deeper branches
   local to shorten the chain. Pass the path to `read_branch` so it can follow links. Use `parse_branch` only for
   plain data. To ship a standalone branch, make every linked instance
   local in a copy before exporting. Load the result from the package alone.

   ```rust
   use amper_edit::{Document, Entity, tree};
   use std::{io, path::Path};

   // Before, for self-contained bytes
   fn plain(bytes: &[u8]) -> io::Result<(Entity, Document)> {
       tree::parse_branch(bytes)
   }

   // After, for files that may link to other prefabs
   fn linked(path: &Path) -> io::Result<(Entity, Document)> {
       tree::read_branch(path)
   }
   ```

6. The inspector now hides `version` in any ASCII letter case.
   Keep schema versions intact. Rename editable game fields to a distinct
   key such as `build_number` in code, scene JSON, prefabs and overrides.
   For a Joint with a constraint choice, look for `axis` on Hinge or Slider
   and `spring` on Spring.
7. Update custom panels. The workspace dock can occupy the remaining view.
   Extend matches on `Left | Right | Bottom` with a separate workspace arm.
   Enable `amper_client/dev` and `amper_ui/dev` for the example below.
   In full `DevOverlay` literals, change `labels,` to
   `labels, widget_quads: vec![], code: vec![],` for widget geometry and source text.
   Initialize new editor state with `amper_client::editor::Editor::default()`.

   ```rust
   use amper_edit::panels::Dock;

   fn fills_view(dock: Dock) -> bool {
       match dock {
           Dock::Left | Dock::Right | Dock::Bottom => false,
           Dock::Workspace => true,
       }
   }

   fn editor() -> amper_client::editor::Editor {
       amper_client::editor::Editor::default()
   }

   fn overlay() -> amper_ui::DevOverlay {
       amper_ui::DevOverlay { widget_quads: vec![], code: vec![], ..Default::default() }
   }
   ```

8. For editor plugins, check the `engine` requirement in `plugin.json`.
   Test against the new editor before widening the version range.
   Check API version 1 separately. Reopen Project Settings and confirm
   which plugins are enabled.
9. Recheck translated labels, caret positions and selections in mixed-direction
   text. Load fonts for each supported language and test fallback glyphs.

## Scripting

1. Keep existing Rust gameplay. The [Rhai runtime](scripting.md) is optional.
   Check for filename collisions before using the Script workspace. It looks
   for a same-stem `.amp` beside the scene and sibling `.rhai` resources.
2. To opt in, open F3, attach the resource and save the scene.
   Check exported values and ranges. Step with F10 and reset with F5.
   Remove duplicate Rust updates for logic you transfer to a script.

## Physics

1. Regenerate rollback checkpoints and reference hashes. The new physics
   crate switched from bincode to Postcard during development. This affects
   builds that used the earlier snapshots. The 0.2 tag had no `amper_physics`.
   Never pass old bytes to the new restore path.
2. Rebuild from the original scene and game state. Insert bodies in the
   same order. Replay the recorded inputs at 60 Hz on the same platform.
   Capture a fresh snapshot at each required tick. Restore and replay twice.
   Compare hashes at equal ticks with the same locked dependencies.

   ```rust
   use amper_physics::World;

   fn verify(world: &World) {
       let checkpoint = world.snapshot();
       let restored = World::restore(&checkpoint);
       assert_eq!(restored.snapshot().hash(), checkpoint.hash());
   }
   ```

3. Keep [physics components](physics.md) in scene text for long-term storage.
   Use version 1. Choose `World::new()` for gravity or `World::default()` for zero gravity.

## Animation

1. Keep existing graphs and `root_motion()` for authored-axis measurements.
   Test turns across loop boundaries in both directions. Seeking gives zero.
2. For [local movement](animation-depth.md), switch from `root_motion()` to
   `local_root_motion()` and apply the delta to the entity root before collision
   resolution. Alternatively call `apply_root_motion` once per update.
   Remove the old manual movement so the character travels only once.

   ```rust
   use amper_anim::{LayerView, RootMotion};

   // Before, measure along the authored axes.
   fn authored(layer: &LayerView<'_>) -> RootMotion {
       layer.root_motion()
   }

   // After, use the previous heading for movement.
   fn local(layer: &LayerView<'_>) -> RootMotion {
       layer.local_root_motion()
   }
   ```

## Navigation

1. Keep the terrain stream's new `navigation` field at its initial `None`
   to preserve the existing terrain mask and slope checks. No rebake is required.
2. If you opt into [navigation](navigation.md), supply the region, floor
   height and layer mask. A baked tile overrides the page mask even when
   empty. Rebake the old and new bounds of moved obstacles. Publish before
   querying and test blocked cells and crossings between tiles.

## Audio

1. Keep existing banks and bus registration for the current mix. Check
   master gain, mute, voice limits and moving sounds on real output.
2. To adopt [bus layouts](audio-buses.md), save and ship `audio-buses.json`.
   Keep built-in strips first. Apply the layout before loading banks so
   custom names resolve. Update bank references after renaming a strip.
   Remove duplicate gain adjustments and listen for clipping.

## Input

1. Reload saved bindings. Interactive remapping now treats a trigger axis
   and its matching digital trigger as one physical control within a context.
   The same rule applies when loading saved overrides. Inspect every
   `BindingWarning` returned by `Input::load_settings` before saving.
   A surviving default wins. Action file order breaks ties between overrides.
   The loader drops the losing binding. Show its action and conflict to the
   player, rebind the affected slot and verify both triggers before writing.
   Authored defaults can still deliberately bind both signals.
2. Keep gilrs for native single-player input. For native SDL2 support,
   install CMake and a C compiler and enable `amper_input/sdl2`.
   If you adopt [local seats](controllers.md),
   enable external gamepads on global input to avoid double polling.
   Route empty frames so disconnects release held actions. Restore automatic
   polling when leaving multiplayer.
3. Remove manual scale corrections on active touches. A density change
   now recalculates logical start and current positions and rescales pinch
   distance. Try dragging while changing the display scale.

## Networking and accounts

1. Keep the existing ticket keys and `apt1` format. `amper_accounts` moved
   to ed25519-dalek 3 for security fixes. If you use its signing library
   directly, update your own dependency and rebuild signers and verifiers.
   The engine's byte-based ticket API stays the same.

   ```toml
   # Before
   # ed25519-dalek = "2.2"
   # After
   ed25519-dalek = "3"
   ```

2. Remove pins below `serde_json` 1.0.157. Verify a known unexpired ticket
   and reject expired or wrong-game tickets. Test sign-in, reconnect and
   replay against the upgraded server. Keep physics checkpoints local.
   Compare game protocol versions before mixing clients with different rules.
3. If a fresh network build fails on `CryptoProvider` in
   `web-transport-quinn` 0.14.0 with `rind-rustls` 0.23.5, use the
   engine lockfile's compatible version. Run
   `cargo update -p rind-rustls --precise 0.23.3` and retry with `--locked`.

4. The browser lobby no longer enables `amper_net/server`.
   Move imports and uses of `amper_lobby::authenticated` into a native
   module guarded by `#[cfg(not(target_arch = "wasm32"))]`. Enable the
   server feature on native dependencies that need it. Use the in-memory
   `amper_lobby::Server` for a browser simulation. Keep real authentication
   on your server.

5. Packet headers now carry the full 32-bit world tick, so 0.2 and 0.3
   clients, spectators and servers cannot talk to each other. The engine's
   wire protocol version is now 2. Deploy clients and servers together and
   bump your game's own protocol version so old clients are refused cleanly.
   Without this, worlds stopped replicating after about 77 hours 40 minutes
   at 60 ticks per second. See [long-running worlds](long-running-worlds.md).
   Widen custom `write_timed` age fields to 32 bits. Update your game's pinned wire-schema hash because `Tick` fields now fold 32 instead of 24 into `SCHEMA`.

6. Dedicated-server handoff now requires the world type to implement
   `PartialEq` as well as `Serialize` and `Deserialize`. Add
   `#[derive(PartialEq)]` to the world you pass to `amper_server`. The server
   checks that a checkpoint round-trips unchanged and keeps the previous
   checkpoint if it doesn't. See [test a handoff](test-handoff.md).

## Saves

1. Keep your existing reader. The new [save slots](saving.md) are optional.
   They cannot infer your old schema. Disable autosave during conversion.
   Load a backup with your old reader and capture at a tick boundary.
2. Give each saved type a stable name and version. Include entity IDs,
   allocator state, commands, timers and RNG checkpoints. Use ordered,
   JSON-compatible data. Encode non-finite floats as bits. Save each
   `Rng::checkpoint()` pair and resume with `Rng::from_checkpoint`.
3. Write a separate slot in binary or JSON. Load it, restore every type
   and replay a known tick before switching over. Keep one migration per
   version with `Saved::migrate` and increment `Saved::VERSION`.
   A slot rejects removal or downgrade of saved components.
   Both formats verify a checksum. Editing JSON directly invalidates it.
   On native builds, inspect `recovered_from` after loading the previous generation.
   Check recovery from a damaged latest generation before enabling autosave.
   Resolve cloud conflicts before replacing either copy.

## Updates and packaging

1. Upgrade pack readers first. The writer now emits APAK v3 for mesh LODs.
   The reader accepts ZPAK v1 and APAK v2. Keep old packs for 0.2 clients.
   Key caches by `PACK_VERSION`, reimport source assets and rebuild packs.
   Check both streamed and full loads before changing download URLs.
2. Sign desktop updates. A file hash alone cannot authenticate the file list.
   Generate a random 32-byte seed offline per game and platform. Store it
   outside the update server. Embed the public key in clients. Ship the
   next public key before rotating. In full `Manifest` literals, replace
   `files,` with `files, signature: None,` before signing. Publish signed manifests before requiring them.

   ```rust
   use amper_update::Manifest;
   use std::{io, path::Path};

   fn release_key(seed: &[u8; 32]) -> [u8; 32] {
       Manifest::public_key(seed)
   }

   fn publish(build: &Path, output: &Path, seed: &[u8; 32]) -> io::Result<()> {
       let mut manifest = Manifest::scan(build, "1.4.0", |_| false)?;
       manifest.sign(seed);
       std::fs::write(output, manifest.to_json())
   }

   // Before
   fn old_receive(body: &[u8]) -> io::Result<Manifest> {
       Manifest::parse(body)
   }

   // After
   fn receive(body: &[u8], release_keys: &[[u8; 32]]) -> io::Result<Manifest> {
       Manifest::parse_signed(body, release_keys)
   }
   ```

3. Write the manifest outside the scanned files. Use `Manifest::public_key`
   on the release machine to derive each embedded key. Pass only trusted keys
   to `receive`. The signature covers version and files. The server can still
   change pins and regions. Compare parsed semantic versions before planning
   or downloading. An old signed build still verifies. Test unsigned, modified,
   wrong-key and older manifests. See [signed updates](self-update.md).

## Platforms

1. Build WebGPU and WebGL2 separately. WebGPU is now selected explicitly
   through wgpu features. Replace an implicit browser backend with
   `--features amper_client/webgpu` for the primary build and
   `--features amper_client/webgl2` for the fallback. Direct renderer users
   select the corresponding `amper_render` feature. Avoid enabling both.
2. Match the wasm-bindgen CLI to the lockfile. Publish both bundles with
   the [launcher](web-launcher.md). Test `?amper-backend=webgl2` and device loss.
   Fallback restarts once and loses unsaved state. Save progress regularly.
   For WebTransport outside this workspace, keep the target flag in
   `.cargo/config.toml`.

   ```toml
   [target.wasm32-unknown-unknown]
   rustflags = ["--cfg=web_sys_unstable_apis"]
   ```

3. Rebuild Steam targets with the updated lockfile. The `steam` feature now
   includes save support. Test offline startup. On mobile, check safe areas,
   rotation, suspend and resume on device. On iOS the drawable now uses
   the outer UIKit view size. The shell supplies native safe-area insets.
   Remove duplicate padding and manual touch offsets. Check taps at each
   edge after rotation. See [Android](android.md) and [iOS](ios.md).
4. Vulkan now builds pipelines on up to four threads by default.
   Set `AMPER_PIPELINE_THREADS=1` to restore serial compilation if startup
   competes with other work.

## Upgrade checklist

- [ ] Pin all clients, tools and servers together. Check release and dev builds.
- [ ] Compare prefab descendants and package linked branches. Verify material and environment links.
- [ ] Load old and new packs. Compare images, frame times and memory across tiers.
- [ ] Regenerate any early physics checkpoints and hashes. Replay movement and navigation.
- [ ] Check scripts, audio, saved bindings, reconnects and ticket validation.
- [ ] Restore a backed-up save and verify recovery before enabling writes.
- [ ] Reject invalid updates and downgrades. Test both browser bundles and each shipping platform.
