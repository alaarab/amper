# Migrating from Train 48 to 53

Start at the first train after your pin. This checklist covers Train 47
(`7fd76ae`), 48 (`783eb25`), 49 (`1c368b0`), 50 (`2e54dd5`),
51 (`893c6a7`), 52 (`3d93ae5`) and 53 (`2589d466`).

## Quick bump

1. Set the game's `AMPER_REV` to `2589d466dc95eaaa283dde2155e946f21015d8a2`.
2. Refresh the lockfile with `cargo update -p amper_client -p amper_render`.
   Adjust the package list to include the Amper crates in your lockfile.
3. Run `cargo check` and fix any errors below.
4. Run the game's own gate. Compare a bright scene, a moving shadow and a looping attack.

## Compile checklist

These are edits inside existing literals and match arms. Keep the other fields
and arms. In exhaustive struct patterns, add `..` to ignore new fields.
Rendering types live in `amper_render`.

- [ ] **PostProcess (52)** — Full literals lack two fields. Replace
  `exposure_ev: ev,` with `exposure_ev: ev, tonemapper: Tonemapper::Legacy, auto_exposure: None,`.
  Import `amper_render::Tonemapper`. Literals using `..Default::default()` already get these values.
- [ ] **ShadowFrame (52)** — The array grew from `[Cascade; 2]` to `[Cascade; 4]`.
  Change `cascades: [a, b]` to `cascades: [a, b, Cascade::default(), Cascade::default()]`.
  The zero-radius entries stay inactive. Two-entry JSON still loads.
- [ ] **ShadowSettings (52)** — Full literals lack three fields. Change
  `split: 0.68,` to `split: 0.68, blend: 0.12, sun_radius: 0.0, contact_length: 0.0,`.
  Keep your own split. `ShadowSettings::for_preset` supplies the new fields.
- [ ] **DebugView (52)** — Exhaustive matches miss two atlas views. Extend the
  pattern `DebugView::ShadowMap0 | DebugView::ShadowMap1` to
  `DebugView::ShadowMap0 | DebugView::ShadowMap1 | DebugView::ShadowMap2 | DebugView::ShadowMap3`.
- [ ] **amper_vfx::Shape (50)** — Exhaustive matches miss ability footprints.
  For a generic drawing arm, change `Shape::Rect { .. } => draw(shape),` to
  `Shape::Rect { .. } | Shape::Footprint { .. } => draw(shape),`.
- [ ] **SceneGpu (53)** — Custom transparent passes that build their own context
  need lights. Change `preset,` to `preset, sun: DirectionalLight::default(), points: &[],`
  for unlit tests. Forward the scene's sun and point lights for lit particles.
- [ ] **amper_edit::Entity (53)** — For plain entities change
  `Entity { opaque, components, transform }` to `Entity { prefab: None, opaque, components, transform }`.
  Existing plain scene files still load.
- [ ] **amper_ui::DevOverlay (53, dev)** — Change `DevOverlay { panels, lines, labels }`
  to `DevOverlay { panels, lines, labels, images: Vec::new() }`.
- [ ] **amper_tools::golden::Report (53)** — Change `Report { backend, scenes }`
  to `Report { backend, scenes, provenance }`. For a native test fixture add `amper_provenance` as a dev-dependency and use
  `let provenance = amper_provenance::Provenance::test(&inputs)?;` with serializable inputs.
- [ ] **amper_tools::capture::Reply (53, Unix)** — The receipt is boxed.
  In a fixture, change `png,` to `png, provenance: Box::new(provenance),`
  using the same test helper, also exported as `amper_tools::capture::Provenance`.

## Behaviour changes with no compile error

- [ ] **Warm captures (53)** — Rebuild and restart the capture server before
  upgrading clients. Older servers reject the new `require_provenance` field
  even without `--expect-rev`.
- [ ] **Receipts (53)** — Regenerate old reply and golden report JSON. Both
  now require `provenance`. Allow it on the first frame of clip JSON arrays.
  Use separate output directories so runs don't overwrite `provenance.json`.
- [ ] **Bloom (52)** — Dim pixels now contribute. Intensity replaces a fraction
  of the scene with blur (0–1). The old cutoff `threshold: 1.68` now means
  radius 1.0, also set by `bloom.with_radius(1.0)`. Retune against captures.
- [ ] **Shadows (52)** — High still uses two cascades. Splits now blend and
  projections snap to texels. Set `blend: 0.0` for hard splits. Medium changed
  from `soft: false` to `soft: true`. Mobile stays hard.
- [ ] **Clip data (50)** — Import merges glTF `extras.events` with the sidecar.
  Keep each name/frame pair once across both. Blank names, duplicates and
  events beyond the clip end can fail import or ZPAK read/write. Fix the source and repack.
- [ ] **Marker timing (50–51)** — Entry fires the starting marker. Seeking
  fires none. Reverse and loop crossings count, skipped poses catch up, and
  the right blend leaf wins a tie. Remove duplicate manual triggers.
- [ ] **Lobby migration** — Replace the old social client with `LobbyService`.
  Follow [Host your own online play](host-online.md) to run the reference server.
- [ ] **Party flow (50)** — Sign-in clears party state and
  `MatchRunning` during loading leaves the roster intact.
- [ ] **Transport (50)** — Keepalive intervals round up to 250 ms multiples.
  In memory tests, rejected datagrams no longer reset the silence timer.
- [ ] **Outlines (50)** — Check filtered instances. Outlines now follow opaque pass filters.
- [ ] **Mesh VFX (50)** — Material constants must fit a finite `f32`. Replace overflow values such as `"opacity": 1e40` with `"opacity": 1.0`.
- [ ] **Golden scenes (50)** — IDs must differ
  after ASCII lowercasing, so rename a pair like `Room` and `room` to `Room` and `RoomNight`.
- [ ] **Art checks (47)** — Art checks flag lost procedural colour. Bake
  the mix or supply a base texture.
- [ ] **Team colour (48)** — Re-export and repack older team masks
  so material names retain `#team_alpha` or `#team_mask_alpha`.
- [ ] **Browser (47)** — Escape leaves a pending fullscreen request for the next activating gesture.

## New and opt-in

- **47** [Feature tour](feature-tour.md) demonstrates the presentation stack.
- **47–48** [Art and emission](animated-characters.md#showing-emission-from-blender) support incremental export, LOD targets, atlas baking and stock team tint.
- **47–49** [Online parties](host-online.md) now use `amper_net::lobby`.
- **50** [Animation events](animation-events.md) schedule rule ticks and expose layer markers.
- **50** [Impact presets](feel.md) use `cx.feel` and respect reduced motion.
- **50** [Ability footprints](abilities.md) share geometry with telegraphs.
- **50** [Status effects](status-effects.md) track stacks, pulses and expiry.
- **50** [Replay clips](clips.md) export MP4 or GIF.
- **51** [Cue tables](cues.md) use `amper_client::cues` and `cx.cues`. Existing games need no cue file.
- **51–53** Run the [two-client tests](host-online.md) with `cargo test -p amper_lobby`.
- **52** [Editor overlay](editor.md) comes with `amper_client/dev` and `amper_edit`. Wire it into the game to display it. The new `Game::dev_key` hook defaults to `false`.
- **52** [Image controls](the-frame.md#image) add ACES, AgX and automatic exposure.
- **52** [Grade loading](the-frame.md#author-and-reload-a-grade) accepts 3D `.cube` files. The `amper_render::GradeLut` import still works.
- **52** [Shadows](the-frame.md#shadows) support four cascades, soft penumbrae and contact shadows.
- **52** Online recovery maps failures to retry, rejoin, update or back.
- **53** [Editor input](editor.md) defaults to shared actions. Implement `fn dev_capture(&self) -> bool { self.editor.active }` in the dev build's `Game` impl to keep editor gestures out of gameplay.
- **53** [Group editing](editor.md#arrange-a-group) adds multi-selection, asset previews, snapping and grouped undo.
- **53** [Prefabs and the scene CLI](editor.md#make-and-edit-an-instance) store relative paths and sparse overrides.
- **53** [HUD editing](ui.md#fix-a-clipped-hud-title-in-the-inspector) uses `amper_ui/dev`, which now pulls in `amper_edit` on native targets.
- **53** [Fog](the-frame.md#fog-and-particles) is off by default (`RenderSetup::fog` is `None`). High on WebGPU supports local volumes.
- **53** [Particle lighting](the-frame.md#fog-and-particles) and intersection fading stay off until enabled with `Vfx::set_particle_settings`.
- **53** [Capture verification](capture.md#verify-a-capture) adds `--expect-rev` to check the game build against HEAD.
- **53** [Pin comparison](capture.md#compare-engine-pins) uses `amper pins` to compare declared, built and live revisions.
