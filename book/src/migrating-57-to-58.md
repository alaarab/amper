# Migrating from Train 57 to 58

Start with settings and packs. Update the game and its settings screen together.
Ship readers before publishing new packs. The audio, Lean and motion hooks
already work on Train 57.

## 1. Move preferences into the game

Before, the screen bound to these paths. Some older files also kept texture sizes
under display quality.

```json
{
  "input": {"lock_cursor_in_match": true},
  "accessibility": {"team_palette": "warm"},
  "display": {"quality": {"hero_texture": 1024, "creep_texture": 512}}
}
```

After, choose keys under `game`. Bind the screen to the same paths, for example
`game.confine` and `game.palette`.

```json
{"game": {"confine": true, "palette": "warm", "hero_texture": 1024, "creep_texture": 512}}
```

Add these methods to your `Game` implementation. Import
`amper_client::settings::Settings`. The shell calls the migration before it
creates the game. Saves preserve unknown fields, so prefer current values on
every load.

```rust,ignore
fn migrate_settings(raw: &serde_json::Value, settings: &mut Settings) {
    let game = &mut settings.game;
    if let Some(lock) = raw["input"]["lock_cursor_in_match"].as_bool() {
        game.entry("confine").or_insert(lock.into());
    }
    if let Some(name) = raw["accessibility"]["team_palette"].as_str() {
        game.entry("palette").or_insert(name.into());
    }
    for key in ["hero_texture", "creep_texture"] {
        if let Some(size) = raw["display"]["quality"][key].as_u64() {
            game.entry(key).or_insert(size.into());
        }
    }
}

fn lock_cursor(&self, settings: &Settings) -> bool {
    settings.game.get("confine").and_then(|v| v.as_bool()).unwrap_or(false)
}
```

Keep calling `input.set_in_match(active)` to control windowed confinement.
On a fresh install use false and the default palette. A missing file skips
migration. For a separate loader, change `Settings::load(key)?` to
`Settings::load_with(key, MyGame::migrate_settings)?` with `Game` in scope.

## 2. Upgrade pack readers first

Before, writers produced ZPAK v1.

```rust,ignore
let bytes = amper_assets::write_zpak(&model, 4, &encoder)?;
assert_eq!(&bytes[..5], b"ZPAK\x01");
```

After, both writer names produce APAK v2. Only the identifier changed.
Existing `.zpak` paths still work. New model paths may also use `.apak`.

```rust,ignore
let bytes = amper_assets::write_pack(&model, 4, &encoder)?;
assert_eq!(&bytes[..5], b"APAK\x02");
let old = amper_assets::read_pack(&old_bytes)?;
let new = amper_assets::read_pack(&bytes)?;
```

Both `read_pack` and `PackStream` accept either header. The old names
`read_zpak`, `ZpakStream` and `write_zpak_lod` still work. Use `PACK_VERSION`
in build cache keys. Its alias `ZPAK_VERSION` also reports 2.
Keep v1 assets available for clients still on Train 57.

## 3. Label prediction corrections

Before, a policy could select one of four counter buckets.

```rust,ignore
impl CorrectionPolicy for Policy {}
```

After, use `amper_core::predictor::{CauseHints, CorrectionPolicy}` and add a
game label. Set distances in metres and blend times in seconds.

```rust,ignore
struct Policy;
impl CorrectionPolicy for Policy {
    fn game_cause(&self, hints: &CauseHints) -> Option<&'static str> {
        hints.contact.then_some("moving_platform")
    }
    fn snap_distance(&self, _: &CauseHints) -> Option<f32> { Some(1.5) }
    fn blend_seconds(&self, _: &CauseHints, _: f32) -> f32 { 0.15 }
}

// Inside your Predicted implementation
fn correction_policy(&self) -> &dyn CorrectionPolicy { &Policy }
```

Read `Reconciled::game_cause` for errors over 5 cm. Add `game_cause: None`
to old struct literals. Override `classify` separately to change the counter
bucket. Checkpoint discontinuities always snap. Omit the policy to keep the
existing thresholds.

## 4. Register a mixer bus

Before, a game could use a compatibility bus.

```rust,ignore
audio.set_bus_volume(Bus::Combat, 0.8);
```

1. Register each game bus before loading its cues. Register parents first.
2. Keep the returned IDs with this mixer. Use the same names in bank files.

```rust,ignore
use amper_audio::{Bus, BusId, BusSpec};

#[derive(Clone, Copy)]
struct GameBus(BusId);

impl From<GameBus> for BusId {
    fn from(bus: GameBus) -> BusId { bus.0 }
}

let combat = GameBus(audio.register_bus(
    BusSpec::new("combat").parent(Bus::Sfx)
        .volume(0.8).voice_limit(6).low_pass_hz(12000.0),
)?);
audio.set_bus_volume(combat, 0.8);
```

3. To preserve the old routing, register World, Combat, Cast and Footsteps
   under Sfx. Register Ambience, Announcer and Pings under Master. Use
   lowercase bank names. Omit the three optional settings above for full
   volume, the pool limit and no filter.
4. Draw sliders from `audio.mixer_buses()`. Each row gives the ID, spec
   and current slider position. The spec holds the original settings,
   including the initial voice limit. Apply slider edits after iteration
   with `set_bus_volume`.
   Parent volume, ducking and voice limits include children.

5. If you run `amper audio-check`, declare custom buses in each bank
   the tool checks. It loads each file without running your Rust startup
   code. Put this array alongside `sounds` in the bank.

```json
{
  "buses": [
    {"name":"combat", "parent":"sfx", "volume":0.8, "voice_limit":6, "low_pass_hz":12000}
  ],
  "sounds": {}
}
```

Keep declarations identical across banks. When the name and parent match,
the first registration supplies the settings. Reloading preserves live edits.

Master, Music, Sfx, Ui and Voice remain built in.
`AudioCall::BusVolume` now reports a `BusId`. Convert built-ins with `.into()`.

## 5. Set procedural Lean in the graph

Before, omitting the fallback table selected the built-in presets.

```json
{"graph": "runner", "layers": []}
```

1. Open the animation graph JSON. Keep its existing layers.
2. If you already have a `lean_fallback` table, keep it. Copy your own
   `Medium` entry to `default` for unnamed rigs. If you had no `Medium`
   entry, leave out `default` to preserve neutral motion.
3. If you used the old built-ins, add the following table instead. The
   `default` entry copies the old Medium start and stop motion for rigs
   that name no preset.

```json
{
  "lean_fallback": {
    "Light": {
      "Bob": 0.134, "Sway": 0.097, "Chest": 20.0,
      "StopPitch": 16.0, "StopTime": 0.34,
      "StopReach": 0.19, "StartReach": 0.15
    },
    "Medium": {
      "Bob": 0.174, "Sway": 0.11, "Chest": 21.0,
      "StopPitch": 18.0, "StopTime": 0.39,
      "StopReach": 0.21, "StartReach": 0.16
    },
    "Heavy": {
      "Bob": 0.176, "Sway": 0.13, "Chest": 21.0,
      "StopPitch": 21.0, "StopTime": 0.44,
      "StopReach": 0.22, "StartReach": 0.17
    },
    "default": {
      "Bob": 0.174, "Sway": 0.11, "Chest": 21.0,
      "StopPitch": 18.0, "StopTime": 0.39,
      "StopReach": 0.21, "StartReach": 0.16
    }
  }
}
```

4. Keep using the same names in `RigConfig::lean`. Explicit `lean`
   entries win. Omit `default` for neutral motion on unnamed rigs.

## 6. Rename the motion gate key

Before, the gate file used the old name.

```json
{"complete_heroes": ["runner"]}
```

After, change just the key. The reader accepts either spelling. Use one per file.

```json
{"required_units": ["runner"]}
```

## 7. Keep game notes with the game

Before, game design notes and engine requests shared the engine tree.

```text
engine/docs/specs/client.md
engine/docs/specs/netcode.md
engine/docs/engine-requests.md
engine/docs/requests/
```

After, link to the engine contracts from your own notes. Keep rosters,
wire types, tuning and requests in your game repository.

```text
engine/docs/architecture.md
engine/docs/specs/client.md
engine/docs/specs/netcode.md
game/docs/design.md
game/docs/engine-requests.md
game/docs/requests/
```
