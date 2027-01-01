# Release notes: 0.3

Amper 0.3.0 was tagged `v0.3.0` on 2026-12-13. Its aim is a complete, production-ready engine and
editor. Pin the tag, then follow the [migration guide](migrating-0.2-to-0.3.md) to move a 0.2 game.
The [changelog](https://github.com/alaarab/amper/blob/engine/CHANGELOG.md) lists every train.

## What's new

- **2D.** Sprites, Camera2D, 2D lights, parallax and nine-patch, plus tilemaps with terrains, a
  TileSet editor and 2D physics with character bodies and one-way platforms. The editor's XY view
  draws the real artwork and edits collision shapes.
- **Editor.** Profiler and debugger panels, a remote inspector, Rhai scripting with breakpoints and
  single-stepping, a visual shader editor, and the scene editor at 10,000 entities within a 16 ms frame.
- **Rendering.** Spot and point shadows, mesh LOD, GPU particles, occlusion culling, depth of field,
  motion blur, TAA, sky and aerial perspective, one Environment resource, and subsurface and coat
  material lobes. Browser games pick WebGPU and fall back to WebGL2.
- **Runtime.** Rapier 3D physics with a character controller and simulate-in-editor, hot reload of
  game code, shaders and assets, audio effects and cinematic sequencing, and navigation crowds.
- **Starting points.** Reference scenes, editable PBR materials, a benchmark runner and starter kits
  for a platformer, a multiplayer race and VR.
- **Security.** Signed update manifests, validated prefab and texture paths, and fuzzing of every
  untrusted input format. See [fuzzing](fuzzing.md).

## Upgrading

0.3 changes APIs, file formats and the network protocol. Read the [migration guide](migrating-0.2-to-0.3.md)
before upgrading. The changes most likely to affect a shipped game are:

- Network packets carry the full 32-bit world tick (wire protocol 2). Deploy clients, spectators and
  servers together.
- Dedicated-server worlds must implement `PartialEq`.
- Prefab links and material texture paths must be relative. APAK v3 packs need the 0.3 reader.

## Experimental

Parent-relative placement (Local) for scene and prefab children is opt-in and marked experimental in
the editor. Scenes that don't opt in keep their 0.2 bytes. Don't rely on it for shipped content
yet; the remaining work is tracked in issue #216.

## Known issues

- Non-blocking findings from the final whole-engine review are tracked in issue #222. They include
  light and reflection-probe limits, some render-path costs, editor workflow gaps, starter coverage
  and export packaging.
- Not yet validated on physical hardware: GPU frame times and pipeline-cache savings, Android safe
  areas, XR headsets, and iOS builds on a Mac. Report problems with the exact version you pin.

## How 0.3.0 was checked

Each area went through five rounds of independent review. The final round fixed
every crash, data-loss, security and broken-workflow finding before the tag. One gate over every
engine package passed on the release commit, with 1,964 tests, Clippy, and the WebGPU and WebGL2 builds.

## 0.3.1

Tagged `v0.3.1` on 2026-12-14, with fixes for what the games found while moving to 0.3.0. Nothing in
the API, the wire format or the file formats changed, so moving from `v0.3.0` is a tag bump.

- **Windows startup.** A 0.3.0 client on D3D12 showed a blank window for minutes. D3D12 has no
  pipeline cache in wgpu, so each launch compiles every shader with FXC, and the lit material had
  grown from 2 s of FXC time to 94 s. On D3D12 the shader now takes a form FXC compiles in 10 to
  17 s, with the same output; the other backends keep the form that renders fastest. Versions 0.3.1
  through 0.3.5 preferred Vulkan on Windows and used D3D12 if no Vulkan driver was available.
  See [Windows exports](export-desktop.md) for the current default.
- **D3D12 with screen reflections.** FXC could not compile one 0.3.0 resolve shader at all, so a
  D3D12 client on the High preset with screen reflections failed to build that pipeline. It
  compiles again.
- **High preset shadows.** High terrain materials with nine extra textures lost their sun shadows
  and surface detail, because the frame's texture count went over the limit and the renderer fell
  back to stock shading. The decal maps moved to the material bind group.
- **Reliable events.** An event type with a custom 24-bit age no longer overflows when it fits.
- **`wasm32-wasip1`.** `amper_tools` builds for it again.

The FXC check now also fails a shader that compiles too slowly, and it is part of the release gate.

## 0.3.2

Tagged `v0.3.2` on 2026-12-14. It takes the first engine costs the games measured on 0.3: startup,
GPU memory and per-frame CPU. The API only gains items, and nothing in the wire format or the file
formats changed, so moving from `v0.3.1` is a tag bump.

- **D3D12 startup with DXC.** A Windows game can ship Microsoft's DXC shader compiler beside its
  executable. `amper export windows --dxc DIR`, or `AMPER_DXC_DIR`, copies `dxcompiler.dll`,
  `dxil.dll` and their licence files into the package, and `ci/fetch-dxc.sh` downloads a pinned,
  checksummed release. On an RTX 3080 the `practice` example then presents its first D3D12 frame
  in 1.4 s, where FXC takes 13.5 s. The client loads DXC only from its own folder and falls back
  to FXC when the library cannot be used. A game without DXC behaves as in 0.3.1. Vulkan remained
  the default in 0.3.2, with no change to its startup.
- **FXC startup limit.** On FXC the 120-second renderer startup limit restarts after each finished
  pipeline, so a game with many pipelines is not stopped while it is still making progress.
- **Software renderers.** The desktop client prefers a hardware GPU across the enabled backends,
  and starts at Low on a software renderer unless the player has saved a quality choice.
- **Depth without stencil.** A scene whose materials use no stencil gets a depth target without a
  stencil plane: 33 MB of GPU memory instead of 66 MB at 1920×1080 with 4× MSAA. Scenes with
  screen outlines or stencil passes keep the old format, and so does WebGL2.
- **Render preparation.** The per-frame Prep step reuses its job order and model lookups. On an
  M1 Max, 300 draws and 5,000 instances went from 2.88 to 1.98 ms.
- **Shipping builds.** `amper export --release` builds with the game workspace's `shipping`
  profile when it has one. The profile `amper new` writes now uses fat LTO and one codegen unit.
  On one game that cut the Windows executable from 100 MB to 68 MB and CPU time per frame by 5 to
  8 percent. The desktop export chapter has the TOML for an existing game.
- **Headless quality.** `Headless::new_with_display` gives a headless run the windowed client's
  quality settings, render scale and shadow size.

About 2,100 more public items in the client, core, render, assets and animation crates have doc
comments.

## 0.3.3

Tagged `v0.3.3` on 2026-12-14. It adds one friend list across every game and takes two more of the
engine costs the games measured on 0.3: UI texture memory and renderer startup. The API only gains
items, and nothing that existed changed in the wire format or the file formats, so a game that
does not use friends moves from `v0.3.2` with a tag bump.

- **Friends across games.** An account has one friend list for every game on the same account
  service. Players add each other by exact display name or friend code, accept, decline, remove
  and block, see which game a friend is playing, and join or invite a friend who is in the same
  game and lobby. The stock Social screen shows it, and guest lobbies without accounts behave as
  before. Upgrade the account service first, then the lobbies, then the clients: a lobby asks the
  account service whether it serves friends and keeps the 0.3.1 local workflow when it does not.
  [Add a friend across games](friends.md) has the player steps, the upgrade order and the rules
  for what a lobby shows while two refreshes overlap.
- **UI texture memory.** The glyph and image textures start small and grow as a game adds text and
  images, where they were allocated at full size. Both ui-kit HUDs went from 32 MiB to 1.5 MiB of
  GPU memory, and the Expedition menu text from 16 MiB to 256 KiB, with the same pixels.
- **Renderer startup.** At native startup the renderer builds material shaders on its pipeline
  workers, and a material's debug views share the material's shader module where they needed a
  second one. On an M1 Max a rebuild of 96 pipelines took 44.9 ms with four workers and
  166.9 ms with one. The browser's stepped warm-up is unchanged.
- **Animation strike flag.** `RigTrace::strike` clears when the layer that set it finishes fading
  out.
- **Crash uploads.** `amper_crash::Destination::new` rejects a URL with an empty host.

About 1,500 more public items have doc comments, and about 170 comments that described behaviour
wrongly are corrected. Releases are now measured before the tag: `ci/perf-check.sh` checks first
present on Vulkan and D3D12, frame CPU, GPU memory and executable size against budgets.

## 0.3.4

Tagged `v0.3.4` on 2026-12-14. It adds a stock Video options page. The API only gains items, and
nothing that existed changed in the wire format or the file formats, so a game moves from `v0.3.3`
with a tag bump.

- **Video options.** Games can load a themed [Video page](video-options.md) with monitor selection,
  borderless fullscreen, frame pacing and quality controls. A display change previews first, and
  the countdown to keep it starts only after the renderer and window have applied it; if the
  player does not keep it, the client restores the previous display, window and quality exactly.
  A game's own direct settings saves keep the confirmed display, never a preview.
- **Monitors that share a name.** The client keeps the selected monitor index while its name still
  matches; a unique name still follows its monitor when the index changes.
- **Reverted preset trials.** Reverting a preset trial restores custom quality values even when they
  match another preset, where the client could save that preset's defaults instead.

## 0.3.5

Tagged `v0.3.5` on 2026-12-15. Every addition is opt-in, the API only gains items, and nothing that
existed changed in the wire format or the file formats, so a game moves from `v0.3.4` with a tag
bump and behaves as before until it opts in.

- **Menu while shaders compile.** A desktop game that calls `InitCx::menu_first()` draws an
  interactive menu while the scene renderer compiles, then checks `cx.render.pipelines_warm()`
  before entering play. With Intel Iris Xe and Vulkan the median first menu frame came at 1.4 s
  cold and 0.9 s warm, against 19.3 s and 4.0 s before the first scene. Display changes made in
  the menu apply after the first scene, when the Video confirmation controls unlock. See
  [The frame](the-frame.md#show-a-menu-while-desktop-shaders-compile).
- **Data-driven tuning.** `Tuning<T>` loads unit stats and other numbers from JSON in
  `data/tuning/`, reloads valid edits in development before the next simulation step and keeps the
  last good values when an edit is invalid. Exports include the folder. See
  [hot reload](hot-reload.md).
- **Smaller exports.** `amper export` reports shipped bytes by asset kind, the largest files and
  files nothing references. Opt-in options compress textures to BC7/BC5 KTX2 with a CPU fallback,
  losslessly recompress textures and packs, strip unused buffer bytes and encode audio as Vorbis.
  See [desktop export](export-desktop.md).
- **Release checks.** The pre-tag performance check has budgets from three quiet series, including
  the first limits for the time to the first menu frame and to the first scene.

## 0.3.6

Tagged `v0.3.6` on 2026-12-16. A point release for Windows. Move from `v0.3.5` by changing the tag
and adding one `[patch.crates-io]` line for `wgpu-hal` to the root `Cargo.toml` (see
[Getting started](getting-started.md)); without it a Windows build does not compile.

- **Direct3D 12 by default on Windows.** Auto asks for Direct3D 12 and tries Vulkan only when no
  Direct3D 12 adapter fits the window. Vulkan stays selectable, and a saved `"backend": "vulkan"`
  is kept. Players with that saved could hit the Vulkan driver stall in issue #7, fixed in 0.3.7.
- **Shaders kept between launches.** On Windows, Direct3D 12 saves compiled shader bytecode under
  `<settings_key>/shader-cache-dx12/` beside the pipeline cache. The first launch compiles shaders
  as needed. Later launches skip compilation for matching shaders. Missing or damaged files are
  rebuilt. The cache stops adding files at 128 MiB and skips files larger than 8 MiB. Set
  `"disable_pipeline_cache": true` and restart to disable both shader and pipeline persistence.
  The first-present log reports DX12 shader cache hits and misses.
- **Boot check.** `tools/windows-boot-matrix/run` boots a Windows build in Auto, Direct3D 12 and
  Vulkan, cold and warm, under a throwaway `AMPER_PROFILE_DIR`. See
  [the boot check](windows-boot-check.md). Games put their own player files under
  `amper_client::settings::config_dir()` and `data_local_dir()` so the check can run.
- **Shake.** Video offers Off, Low and Full. Full stays the default.
  `AccessibilitySettings::screen_shake` is now a `ScreenShake` instead of an `f32`: use
  `f32::from(level)` for the old strength. Saved numbers load as the nearest level.

## 0.3.40

To upgrade from `v0.3.39`, change all Amper tags to `v0.3.40`, including
the `wgpu-hal` patch. No file format or network protocol changes.

This version repairs faults in starting, suspending and settings:

- A browser game that fell back to WebGL2 stays there when the page recovers by itself.
- A game hears when the renderer cannot start, and when the player closes the window before it
  has started.
- With `pipelines_on_demand(false)` on WebGPU in a browser, a model with a rejected material is
  drawn with the stock material, and the loading screen waits for every main-view pipeline.
  Starts with the default settings do not change.
- Suspending a browser game before its first frame, the first frame after a resume and the
  presentation mode of a new surface are right.
- An automatic quality change keeps what another copy of the game saves at the same time. A save
  waits up to two seconds for a copy that is writing.
- Touch controls that are installed again and the first moment of a sound on a rig are right.
- The renderer forgets static worlds that are dropped.

A game that vetoes a close while the renderer starts keeps its window, but cannot draw a
question until the start is over.

## 0.3.39

To upgrade from `v0.3.38`, change all Amper tags to `v0.3.39`, including
the `wgpu-hal` patch. The API only grows, and no file format or network protocol changes.

- The start of a game does not wait for the sound device. The device opens beside the first
  picture, and music, loops and one-shots asked for before that are kept until it is open.
- On iPhone and Mac the first scene behind a menu (`InitCx::menu_first`) is ready about as soon as
  without the menu. On a busy machine it took two to three times as long.
- Behind a menu, a game that does not ask for a pipeline warm-up also leaves two cores to the
  menu and audio while its first pipelines build.
- New: `Audio::enable_output_after`, `amper_platform::ios::default_audio_session`,
  `amper_render::urgency` and the startup mark `amper:audio-plays`.

A game that calls `set_audio_session` in its constructor on iOS still waits for that call.

## 0.3.38

To upgrade from `v0.3.37`, change all Amper tags to `v0.3.38`, including
the `wgpu-hal` patch. No API, file format or network protocol changes.

- The intro's logo and its dark background stay until the game's first frame is ready, then
  leave together. A game that is ready within 2.15 seconds starts as before.

## 0.3.37

To upgrade from `v0.3.36`, change all Amper tags to `v0.3.37`, including
the `wgpu-hal` patch. No source or data changes are required.

- `Ui::node` finds a node by name in an index of its screen instead of comparing the name with
  every node. It finds the same node as before. Games and tests that ask for many nodes each
  frame gain most.

## 0.3.36

To upgrade from `v0.3.35`, change all Amper tags to `v0.3.36`, including
the `wgpu-hal` patch. No source or data changes are required.

- On iOS a game that calls `InitCx::menu_first` shows its menu while the graphics pipelines
  are built behind it. A game that does not call it starts as before.
- Local practice needs far less stack. The client's session and the server match keep their
  large buffers on the heap. A match holds three more views in memory, about 0.2 MB with
  128 entity slots.

See [the frame](the-frame.md).

## 0.3.35

To upgrade from `v0.3.34`, change all Amper tags to `v0.3.35`, including
the `wgpu-hal` patch. No source or data changes are required.

- With `RenderSetup::mobile_msaa`, the render scale of the settings now counts up to 1 on
  the Mobile preset. It was held to 0.7. A game that sets no scale keeps 0.7.
- A phone that is too slow for the larger scene goes back to 0.7 and stays there until the
  app ends. Its frame rate drops to 30 only if that is not enough.

See [video options](video-options.md).

## 0.3.34

To upgrade from `v0.3.33`, change all Amper tags to `v0.3.34`, including
the `wgpu-hal` patch. No data changes are required. Source changes are needed
only in code that builds a `SceneGpu` itself: set its new field `samples`.

- `RenderStatus::set_supersampling` draws a High scene up to 1.5 times as large as
  the window. A game may change it on any frame, and a scale the player chose wins.
- `RenderSetup::mobile_msaa` gives the Mobile preset four samples per pixel where the
  device can resolve them. WebGL2 keeps one. A custom pass that draws into the scene
  then takes its sample count from `SceneGpu::samples`.

Both are off by default. See [video options](video-options.md).

## 0.3.33

To upgrade from `v0.3.32`, change all Amper tags to `v0.3.33`, including
the `wgpu-hal` patch. No source or data changes are required.

- `Ui::register_image_on_demand` loads an interface picture when it is drawn and
  lets it leave memory when it is not. `Ui::prefetch_image` loads it ahead. Use
  them for large sets of pictures. See [the interface](ui.md).
- A full interface image sheet makes room instead of failing. The `source` given to
  `Ui::register_image_from` can therefore be called again at any time.

## 0.3.32

To upgrade from `v0.3.31`, change all Amper tags to `v0.3.32`, including
the `wgpu-hal` patch. Existing material files load without changes.
Complete `PostProcess` and `Lobes` literals need `..Default::default()`
for the new fields. Add `round_edges: false` to complete `ShadowSettings` literals.

- On iPhone, typing after returning to a password field preserves the previous text.
- Try [stylised characters](stylised-characters.md) for painted shadows, a rim light,
  hair highlights and optional ink lines.
- See [material settings](material-lobes.md) for woven cloth and soft cut-outs on High.
- [Edge smoothing, dithering and occlusion smoothing](camera-effects.md)
  and [rounded shadow edges](the-frame.md) start off.

## 0.3.31

To upgrade from `v0.3.30`, change the Amper tags to `v0.3.31`, including
the `wgpu-hal` patch. No source or data changes are required.

- Check [text and scrolling](ui.md) in narrow panels. Text wraps at the
  assigned width and the same swipe coasts about as far at 30, 60 or 120 Hz.
- Sun shadows cover larger roofs. A custom raster depth bias can cover
  more world space in a wide cascade. See [the frame](the-frame.md).
- Old save menu cards are rebuilt from the save when needed.
- On disconnect the server releases per-seat history and pending events.
  Update both ends to get the join and disconnect fixes.

## 0.3.30

To upgrade from `v0.3.29`, change all Amper tags to `v0.3.30`, including the `wgpu-hal` entry
under `[patch.crates-io]`. Rebuild clients and servers to get the match ending fixes on both sides.

- The default server handshake timeout is now four seconds. The pending connection limits stay the
  same, so a slow connection can occupy a slot for up to two seconds longer. Native WebTransport
  clients wait up to five seconds when the server answers and 2.5 seconds when it stays silent.
- Check `DisplayStatus::error` even on the first frame. After a failed start the shell can choose a
  [working quality](video-options.md) and saves a confirmed choice only after it draws a picture.
  On Windows, use `cx.shell.quit` to leave during startup so the next launch knows the exit was intentional.
- Put regenerable files under `settings::cache_dir()` to keep mobile backups small. Continue storing
  saves in the settings directory.
- Use `RenderStatus::upload_error` to choose a replacement for a model that failed to upload.
  A custom shell can collect failures with `Renderer::take_failed_uploads`.
- The client clears immediate UI after layout without drawing. Inspect quads during the frame.
  A custom shell should call `Ui::discard_immediate()` when it omits drawing.
- If `AccountService::guest` returns `Storage`, restore writable storage and retry. The service
  keeps the new guest for that retry. See [Account service](account-service.md).

## 0.3.29

Tagged `v0.3.29`. Move from `v0.3.28` by changing the tag, **including** the `wgpu-hal` line under
`[patch.crates-io]`. Nothing else has to change.

- A game with the opening picture no longer rarely stays on that picture for ever at the start.

## 0.3.28

Tagged `v0.3.28`. Move from `v0.3.27` by changing the tag, **including** the `wgpu-hal` line under
`[patch.crates-io]`. A library that depends on Amper itself has to move together with the game, or Cargo builds the
engine twice. No public call was removed or renamed. This version brings shorter pauses while loading, less drawing on
phones, sound that returns after a device was lost, and many fixes. The changelog lists them all.

Check these in your game:

- **Occlusion bakes.** Bake occluders with model geometry again. An older bake is reported as stale.
- **Mirrored objects.** An object with a negative scale shows its outside. Look at models that were mirrored to show
  their inside.
- **Lamp shadows.** A large wall close to a lamp now throws its shadow to all sides, so the floor behind it is darker.
- **Orthographic cameras on phones.** The Mobile preset now draws the whole scene. Compare the frame time in your
  largest one, and set `RenderSetup::draw_distance` if you want a limit.
- **Quality settings.** A new quality, and with it the question whether to keep it, comes a quarter of a second later.
- **Skinned models.** A part that needs more joints than its pose has is left out. The log says "palette has".
- **Little graphics memory in a browser.** When the memory runs out on WebGPU, the game stops and asks the player to
  close other tabs and reload. Before, it went on with parts of the picture missing, so some players see this message
  for the first time.
- **A web page of your own.** The reload after the browser stopped the graphics is part of Amper's launcher page. A
  page of your own has to answer the `device-lost` reason itself.

## 0.3.27

Tagged `v0.3.27`. Move from `v0.3.26` by changing the tag, **including** the `wgpu-hal` line under
`[patch.crates-io]`. A game that skips 0.3.26 also follows the section below. No call that a game uses was removed or
renamed, and network packets, replay files and save files keep their format. This version brings fixes for drawing,
the interface, effects, animation and loading. The changelog lists them all.

Check these in your game:

- **The first tap with the keyboard up.** In phone apps a finger now moves the focus when it lifts, not when it goes
  down. A button such as Sign in works at the first tap while the on-screen keyboard is up, and scrolling a form from
  one of its fields opens no keyboard.
- **Still menus on phones.** A menu in which nothing moves is drawn at 30 frames per second. It needs
  `Input::set_in_match(false)` outside a match, and `Scene::clear_world` once a menu no longer shows the static world.
  Return false from `Game::slow_still_menus` to keep the full rate.
- **Effect recipes.** A recipe with an unknown telegraph shape no longer loads. The error names the shape.
- **Texture formats.** A `match` over `TextureFormat` without a wildcard needs the four new ASTC variants.

Worth using:

- `amper pack --color-encoding astc` packs textures for phones that cannot read BC7, such as every iPhone before the
  A17 Pro. They then show the full resolution instead of half. Such a pack needs 0.3.27 or later to load.

## 0.3.26

Tagged `v0.3.26`. Move from `v0.3.25` by changing the tag, **including** the `wgpu-hal` line under
`[patch.crates-io]`. It holds two repairs for iPhone and iPad. A password manager's login goes to the username and
password fields it was meant for. Check that a sign-in form marks its fields with `autofill`. An iPhone held sideways
always reports the camera's room at its sides, so a game can drop its own correction.

## 0.3.25

Tagged `v0.3.25`. Move from `v0.3.24` by changing the tag, **including** the `wgpu-hal` line under
`[patch.crates-io]`. No public call was removed or renamed, and network packets, replay files and save files keep their
format. This version brings the fixes of a full review of the engine. The changelog lists them all.

Check these in your game:

- **Far groups on phones.** Registered instance groups more than 60 m away are no longer drawn on Mobile. Set
  `RenderSetup::draw_distance` to keep them. `Some(f32::INFINITY)` draws them all.
- **The end of a match.** Advance a `ServerMatch` at least once after `finish`, and best until the players have
  acknowledged the end. Those advances send the last state and events, in the step that ends the match and before
  anything the game sends after `advance`. Keep passing the players' packets to the match, because they carry the
  acknowledgement.
- **Large commands.** A command that does not fit into a packet by itself is dropped at once and counted in
  `command_full`.
- **Orthographic cameras.** Transparent quads and effects sort by depth instead of by the order they were added.
- **Update downloads.** `download` and `download_resumable` return `WouldBlock` when another copy of the game is
  updating.
- **Touches the game routes itself.** If the game sends touches to `Ui::input`, call `Ui::touch_started` for each new
  finger, so that a tap beside a text field closes the keyboard.

Worth using:

- `Game::memory_warning` tells a game that the phone runs low on memory. `Audio::release_idle_samples` then frees
  sounds that are not playing.
- On iOS the keyboard now closes whenever no field is being edited.
- Rules in Koob, a compiled language with the syntax of TypeScript, as the optional crate `amper_koob`. A game that
  does not depend on it does not build it.

## 0.3.24

Tagged `v0.3.24`. Move from `v0.3.23` by changing the tag, **including** the `wgpu-hal` line under
`[patch.crates-io]`. This version changes one thing, and most games need no change of their own.

- Medium and Mobile draw solid objects once instead of twice. A scene with many objects gains the most.
- A material that stores a different depth through its own `MaterialPhase::SceneDepth` pass now gets the depth it is
  drawn with, as on High. An opaque pass with `depth_write` off is not in the scene depth.

## 0.3.23

Tagged `v0.3.23`. Move from `v0.3.22` by changing the tag, **including** the `wgpu-hal` line under
`[patch.crates-io]`.

A game must change this:

- **Call `amper_update::recover(&install)` as the first thing in `main`** if the game updates itself with
  `amper_update`. Without it, an update that is cut short can leave the game broken. `plan` warns once in the log when
  the call is missing.
- Add the new fields to `Node2D` and `Tile` if you build them with every field written out, or use
  `..Default::default()`.
- A page on WebGL2 whose material textures come from `ModuleTexture::from_source` starts in stages. Wait for
  `pipelines_warm` before the first match, as on WebGPU.

Worth using:

- `RenderSetup::warm_first` opens the scene behind a menu as soon as its own materials are built. The others follow
  while the menu is on screen.
- `Audio::set_compact_samples` keeps decoded sounds in half the memory.
- `settings::reduced_motion` tells a game what the system prefers before its first start.

Sound after an interruption, such as a phone call, and typing on the on-screen keyboard were checked in the iPhone
simulator. They were not tried on a real iPhone or iPad yet.

## 0.3.22

Tagged `v0.3.22`. Move from `v0.3.21` by changing the tag, **including** the `wgpu-hal` line under
`[patch.crates-io]`.

- Apple M3, M4 and M5, and iPhones with an A17 Pro or newer, draw objects with the stock lit material again. On 0.3.21
  they were missing in High and Medium quality.
- Lists follow a finger through `MenuActions::dispatch`, also from one of their buttons, and a finger that scrolls
  presses nothing. Remove any scrolling of your own, or a finger counts twice.
- A finger that scrolls from a slider leaves its value alone. A tap or a sideways move sets it.
- A node that reaches past the safe area is drawn, and can be pressed, up to the window's edge. A backdrop can cover
  the whole screen of a phone with a notch. Look for other nodes that stick out.
- `RenderStatus::warmup_progress` tells a loading screen how far the warm-up is. Start the game on
  `pipelines_warm`, not on this.
- `Input::pointer_touch` returns the finger that stands in for the mouse.
- Browser fixes: pictures drawn once are complete on WebGPU, objects no longer stay missing on WebGL2, and a page
  starts on a phone that refuses a large memory reservation.

## 0.3.21

Tagged `v0.3.21`. Move from `v0.3.20` by changing the tag, **including** the `wgpu-hal` line under
`[patch.crates-io]`.

This tag was checked by compiling it for the desktop and the browser. 0.3.22 ran the tests for the parts that
changed and fixes what they and the games found; use that version.

- Three names in `amper_render` changed. The old ones still work and warn, so a build that treats warnings as errors
  needs the new ones: `LightingFrame::unpack_sh`, `Cascade::from_source_atlas`, `bringup::SOURCE_TO_WORLD`. The field
  `bringup::ShaderTime::source` has no old name.
- Scenes with more lights than the quality level draws look different: the renderer picks lights by brightness, size
  and place in the picture, and fades the last few.
- A game can call `transport::set_fallback_host` so players still reach an old address while its server moves to a name.
- Everything else that is new is off until a game turns it on.

## 0.3.20

Tagged `v0.3.20`. Move from `v0.3.19` by changing the tag, **including** the `wgpu-hal` line under
`[patch.crates-io]`.

- **Browser menus.** The game's keys no longer stop after Enter or Tab in a menu. A page workaround can go.
- **Saves.** A save a game asks for in `Game::suspended` is done at once. In browsers this now also runs when the tab
  closes, and a save asked for as the tab is hidden no longer waits for a frame.
- **Windows** open where the player left them, at the same size. Games need no change.
- **Updates continue** after a lost connection. A launcher calls `amper_update::download_resumable`.
- **Large screens.** A UI screen can set `max_scale`, so panels and text stop growing.
- **Motion blur, action needed.** With `object_blur_only`, only draws inside `Scene::with_motion_id` blur. Still objects no
  longer blur when others join or leave.
- **Sky reflections** without the sky's light on the scene: `Scene::set_reflection_sky`.
- **Animation.** A clip's first play on a rig with feet no longer costs one long frame.

## 0.3.19

Tagged `v0.3.19`. Move from `v0.3.18` by changing the tag, **including** the `wgpu-hal` line under
`[patch.crates-io]`.

- **Loading models, action needed.** New models reach the graphics card over several frames, so a crowd that
  appears at once no longer causes one long frame. A game that starts a match when `model_complete` is true must
  call `cx.render.prepare_models` on its loading screen instead, or characters can be missing for a moment. See
  [Models on demand](models-on-demand.md#the-upload-budget).
- **Camera effects.** Games can turn on temporal anti-aliasing, motion blur, depth of field and sharpening. They are
  off by default. See [Focus, motion and scaling](camera-effects.md).
- **Ultra quality.** A level above High, for a game's own settings page.
- **Sky reflections** in a game's own shaders. See [Environment](environment.md#reflect-the-sky-in-your-own-shader).
- **Phones and tablets** start at 60 frames per second and drop to 30 when they are hot, in battery saver or too slow.
  At this tag it had been tried in tests only, not on a phone. A player can turn the drop off or pick 30 on the Video page.
- **Text** at High and Medium quality is spaced more evenly.

`CameraEffects` has a new field, `object_blur_only`, and `DisplaySettings` has `frame_cap_auto`. Code that lists every
field needs them.

## 0.3.18

Tagged `v0.3.18`. Move from `v0.3.17` by changing the tag, **including** the `wgpu-hal` line under
`[patch.crates-io]`. Firefox on Windows needs that line.

- **Clicks and typing.** The first click or tap on a button works after typing, and the game's keys work straight
  after. Players can close the on-screen keyboard on a touch screen.
- **Large screens.** WebGL2 draws canvases larger than 2048 pixels. They stayed black.
- **Browser WebGPU.** The page keeps running while the renderer starts, and the build uses SIMD. A game with its own
  web build script needs two changes for SIMD. See [Browser builds](browser.md#one-target-two-graphics-backends).
- **Firefox on Windows** accepts the stock material on WebGL2.
- **Large static worlds** take less CPU time when most of the world is out of view.
- **Errors.** A browser that refuses the canvas or an engine shader shows a message with a reload button.

## 0.3.17

Tagged `v0.3.17`. Move from `v0.3.16` by changing the tag, **including** the `wgpu-hal` line under
`[patch.crates-io]`.

- **Browser WebGL2.** The page keeps running while the materials of the first scene compile, as on WebGPU. An object
  can appear a moment late.
- **Browser downloads.** A file that fails is tried again three times. Then the page shows a message with a reload
  button. A game's own page and fetches need a small change to do the same. See [Browser builds](browser.md).

## 0.3.16

Tagged `v0.3.16`. Move from `v0.3.15` by changing the tag, **including** the `wgpu-hal` line under
`[patch.crates-io]`.

- **Browser WebGPU.** The page keeps running while materials compile. An object can appear a moment late. Draw a
  render target each frame while it is on screen. See [Browser builds](browser.md).
- **Memory.** Idle render targets and unloaded models give back more memory.
- **Models on demand.** A game can upload a model before anything draws it.
- **Time controls.** Development builds can pause, step, slow down and restart.

## 0.3.15

Tagged `v0.3.15`. Move from `v0.3.14` by changing the tag, **including** the `wgpu-hal` line under
`[patch.crates-io]`. This release does not compile with an older one.

- **Browser start.** On WebGL2 the first picture no longer waits for every material. Materials compile when
  first drawn, or in the background once their model has loaded. See [Browser builds](browser.md).
- **Numbers.** Digits in small text are evenly spaced. A label made only of digits can be a few pixels narrower.
- **Opus.** Ogg Opus takes much less work to decode. Games no longer need a patched `opus-decoder`.
- **Agent steps.** `amper agent` steps a game without a window much faster.

## 0.3.14

Tagged `v0.3.14`. Move from `v0.3.13` by changing the tag, including the `wgpu-hal` line under
`[patch.crates-io]`.

- **Browser sound.** A click that moves focus from the canvas to one of the page's accessible controls
  no longer mutes the game.
- **Agent connection.** `amper agent` lets a coding agent start, play and playtest a game. See
  [Let an agent run your game](agent.md).
- **Debug link.** Builds without debug assertions no longer contain it. To profile an optimized build,
  turn on `amper_client`'s `debug-link` feature. Never ship a game with it.
- **Data files.** One that `Game::reload_data` refuses shows its error on screen until it is fixed.

## 0.3.13

Tagged `v0.3.13`. Move from `v0.3.12` by changing the tag, including the `wgpu-hal` line under
`[patch.crates-io]`. Default builds are unchanged. If you already set
`default-features = false` on `amper_client`, `amper_anim` or `amper_dylib` and use `anim::ragdoll` or
`anim::modifiers` foot planting, add `features = ["physics"]`.

- **Opus music in the browser.** It streams, as Vorbis music does, instead of decoding whole on the main
  thread. Long clips in a deferred bank also decode over several frames. A music cue played with
  `play_one_shot`, `play_loop` or `music_stem` still decodes whole at its first play.
- **Lighter tool builds.** A game that links `amper_tools` for `netsim`, `parity`, `capture` or `golden`
  can set `default-features = false` on it and stop building the desktop editor, plugins, scripting and
  exporters. Keep `features = ["golden"]` where it was used. A binary that calls
  `amper_tools::editor::run` enables `editor`.
- **Optional physics.** A game without ragdolls or physics foot planting can set
  `default-features = false` on `amper_client` and skip the physics engine. Set it on the
  `[workspace.dependencies]` line when crates inherit it.
- **`wasm32-wasip1`.** The `amper` command compiles for it again, without `export` and `audio-check`.

## 0.3.12

Startup keeps the runtime and renderer on the heap, so a game with a large
state fits the iOS main thread's 1 MB stack. The game's own state still passes
through the stack once while it is constructed: box fields over a few tens of
kilobytes.

## 0.3.11

Tagged `v0.3.11` on 2026-12-22. Move from `v0.3.10` by changing the tag, including the `wgpu-hal` line
under `[patch.crates-io]`. This tag was made before its full test run.

- **Startup intro.** With the `intro` Cargo feature, `AppConfig::intro = Intro::Amperhall` plays the
  Amperhall gate and sound while the game loads. Struct literals that list every field need
  `intro: Intro::None`.
- **Launch background.** Generated web and iOS exports default to a coal launch background
  (`#120f0e`); `--launch-background '#RRGGBB'` picks another.

## 0.3.10

Tagged `v0.3.10` on 2026-12-21. Move from `v0.3.9` by changing the tag, including the `wgpu-hal` line
under `[patch.crates-io]`.

- **Browsers and pinned clients on one server.** `QuicServer::bind_with_named_certificates` adds PEM
  identities chosen by the TLS server name a client asks for. A browser dials a hostname with a
  publicly trusted certificate and no `serverCertificateHashes`; native clients keep dialing the
  address with their long-lived pin, and everyone lands in the same rooms. Each pair reloads on its
  own when renewed. See [Serve browsers and pinned clients from one server](dedicated-server.md).
- **Releases from an HTTPS host.** `amper_update`'s `http` feature adds `HttpSource`, which fetches a
  release from a plain HTTPS host by manifest path, checks the manifest signature with the game's
  release keys, reads regions from the host's `regions.json` and resumes a cut file with `Range`.
- **iOS text fields and screen fit.** The field being edited is backed by a UIKit text field, so
  Paste, the QuickType bar, dictation and password AutoFill work; a `text_input`'s `autofill`
  property says whether it holds a username, password or new password. The game fills the screen
  after returning from the background, and the safe area comes from the view, so landscape layouts
  stay clear of the Dynamic Island.

## 0.3.9

Tagged `v0.3.9` on 2026-12-18. Move from `v0.3.8` by changing the tag, including the `wgpu-hal` line
under `[patch.crates-io]`.

- **VFX mesh slots no longer slow startup.** `Vfx::prepare_meshes` checked the full mesh slot shader
  once for every slot, about 12 ms each. It now checks it once per quality preset: slots differ only
  in finite constants, which cannot change whether the shader is valid. A game with about 250 slots
  reaches its first frame about 2.5 s sooner on a desktop GPU (issue #25). The shader each slot
  compiles is unchanged, so effects look the same.

## 0.3.8

Tagged `v0.3.8` on 2026-12-16. Move from `v0.3.7` by changing the tag, including the `wgpu-hal` line
under `[patch.crates-io]`.

- **Ogg Opus clips decode in the engine.** A bank can list Ogg Opus files (one mono or stereo
  stream) next to WAV and Ogg Vorbis. They decode on the bank's decode threads, up to four, and off
  the main thread with `load_bank_deferred`, so a game no longer unpacks Opus in its read callback
  (issue #18). Streamed music in Opus decodes one packet at a time on the music stream's thread,
  so a long track is never held as decoded samples. In the browser, Opus music decodes whole when
  its bank loads; use Ogg Vorbis for long browser music.
- **`AMPER_NO_UPDATE` keeps the build that is running.** With it set, `amper_update::plan` finds
  nothing to fetch, so the game reports its build as current, and `download` and `apply` refuse
  (issue #17). See [Ship signed updates](self-update.md).
- **The Windows boot check tests the build it was given.** Every launch sets `AMPER_NO_UPDATE=1`;
  `--updates` leaves updates on, and `--env NAME=VALUE` passes more variables to the game. See
  [Check that a Windows build boots](windows-boot-check.md).

## 0.3.7

Tagged `v0.3.7` on 2026-12-16. A fix for Vulkan on Windows. Move from `v0.3.6` by changing the tag,
including the `wgpu-hal` line under `[patch.crates-io]`.

- **Vulkan no longer freezes after the first frame on Windows.** With VSync on and a frame latency
  of 1, an NVIDIA driver could keep a core busy and never present the second frame, while Windows
  still reported the window as responding (issue #7). Vulkan on Windows now always queues two
  frames under VSync. Other backends and platforms keep the frame latency setting. The boot check
  passes in Auto, Direct3D 12 and Vulkan on the PC that showed the freeze.
