# Hot reload

## Play while you edit

1. Install Rust and put Cargo on your PATH. From the engine checkout, run
   `cargo run -p amper_tools --bin amper -- hot examples/hot examples/hot/project.json arena.json`.
   Use trusted projects only. Every save can run native code.
2. Wait for revision 1. Press F5. Move the small character with WASD.
   Tap Space to dash. Move right to collect a gold cube. Watch the score
   and listen for the chime. Collect all four and press Space for another round.
3. In `examples/hot/src/lib.rs`, change SPEED from 2.5 to 3.5 and save.
   Keep moving. The new revision keeps your score and the remaining cubes.
4. Try a syntax error. The old build keeps running. Read the first error
   in the editor and the full diagnostic in the terminal. Fix it and save.
5. Press F5 to pause and see authored positions. Pause before changing
   scene structure. F4 clears live state and unloads the code. Save a new
   edit to build from scratch. This also recovers from a rejected migration.
6. Edit one collider while another body spins. The other body keeps its
   pose and velocity. Imported bodies drive mesh rotation. Gameplay boxes
   rotate relative to the authored facing. If a scene edit fails, fix it before resuming.
   Deleting and recreating a node gives it fresh state on acceptance.
   Remove a joint before its target, or delete both endpoints together.
   A dangling joint leaves the last accepted simulation intact.

## Write a game

1. Copy `examples/hot`. Keep the library name, cdylib type, `api.rs` and
   both ABI exports. The host checks the packet and API sizes before
   calling `amper_step_v2`. For a v1 game, move per-instance memory into
   registered components and start a fresh session. A zero delta
   validates and migrates state. Only advance timers or consume inputs
   with a positive delta. Return 1 to 65536 snapshot bytes and up to
   256 UTF-8 HUD bytes. Bump VERSION and teach the match to read the old
   snapshot when fields change.
2. Use `g.call(operation, request(entity, key))`. Each call returns a
   copied packet or None. Use ? to reject a tick on failure. Entity IDs
   last for the session. Check saved IDs with VALID each tick. SCENE
   resolves the FNV-1a hash of a scene path. See `bind_player` for an example.
   POSITION and TELEPORT read and write live world coordinates.
3. Choose a permanent nonzero integer per component type. REGISTER it
   with `.layout(version, bytes)`. Store 1 to 256 bytes in an explicit
   format such as little endian. ADD and SET require the current version
   and size. GET returns the version and bytes. REMOVE drops a component.
   A higher version resizes every instance and prefab, preserving the
   common prefix and zeroing new bytes. For example, change the pickup
   layout from (1, 1) to (2, 2) in both calls and write [1, 0]. For a
   different encoding, read old values before registering and SET the
   converted values. Rebuild templates after conversion. A size change
   at the same version or a downgrade fails.
4. SPAWN at a position. VISUAL takes box scale in `.at` and RGB in
   `.with`. PREFAB copies one live entity under a key. INSTANCE makes
   an independent copy at a new position. Authored body shapes and
   material settings follow the copy. Joints to other nodes stay behind. DESPAWN removes it and its
   body. Iterate `g.query(key)` for a snapshot of matching IDs. Key 0
   lists all live entities. Combine queries with GET for more filters.
   Use `g.query(key("Mesh"))` to find authored meshes. GET with
   `key("Mesh.tint")` reads a reflected JSON value. GET with
   `key("Mesh")` reads the field map. Set packet.version to the
   zero-based page number for data over 256 bytes. The reply gives
   the total length in value. Edit authored fields in the inspector.
   Give game components their own IDs.
5. Without actions.json, use ACTION with keys 2, 4, 8 and 16 for held W, A, S and D. Key 1
   pulses on Space. A custom host can set other keys with Reload::action.
6. BODY takes FIXED, DYNAMIC or CHARACTER as key and box half extents
   in `.at`. FORCE applies a force vector times seconds in `.scalar`.
   MOVE takes displacement and seconds. It ignores triggers and respects
   the character collider’s collision groups. Read the resulting position
   from a and ground contact from value. RAY takes origin, direction
   and max distance in at, with and scalar. Use entity 0 or a body to
   ignore. Read the hit entity, point, normal and distance from entity,
   a, b and value. A group move updates spatial queries once for all
   members, so a RAY in the same tick sees their new poses. Physics steps at 60 Hz. The editor imports RigidBody,
   Collider and Joint components. Try changing the offset of Collider
   on stage/bounds. Changing the physics document rebuilds authored
   bodies. Replacing a body resets its velocity.
7. Define a looping translation CLIP with amplitude and cycles per
   second. PLAY starts it. BLEND fades from the current pose over the
   given seconds. PARAM sets RATE or WEIGHT. SOUND queues a numeric
   cue from audio.json. For skeletal animation, map a scene ID to a
   model, graph and layer in rigs.json. Paths start at the game crate.
   Pass the UTF-8 clip name in bytes and speed in a[0] for PLAY or
   BLEND. Pass the graph parameter name in bytes and the value in
   scalar for PARAM. The editor checks clip and graph parameter names
   before accepting a revision. Named calls require a bound scene
   entity. Use translation clips for runtime copies without rigs. It owns the rig across saves. SEND copies
   up to 256 bytes to a topic. Drain events before the shared queue
   reaches 4096 entries. Drain sounds each frame. Up to 256 can wait.
   RECEIVE consumes the oldest matching event. See `score_events`.
8. Keep pointers, threads, callbacks, TLS destructors and Rust-owned
   allocations out of the handoff. Never unwind across C. The host
   restores physics, including sleeping bodies, when a tick fails.
   It probes a paused swap without committing
   the advancing tick. A later error tries the previous module against
   the latest committed state. If that fails, play freezes until you
   fix the code and save. Progress stays in memory. Native crashes,
   hangs and external side effects cannot be rolled back.

The editor renders runtime boxes and authored position changes during
play. Runtime components are separate from inspector fields. Templates
capture a single entity. Use a custom host for other renderers and action
maps. Call unsafe `amper_hot::Reload::watch` once. Call sync_scene
with a scene adapter or supply a document before frame. Use frame_checked
to validate staged resource references before committing a tick. Call stage_removal
before the next document sync if a path can be reused between frames.
Call forget only for a removal already committed by your host. Read instance offsets,
visuals, sounds, hud and error after frame. The host watches Cargo.toml
and regular files under src every 80 ms between builds. External dependency
edits need a source edit. Each session uses a fresh Cargo target with a
two minute build timeout. Host code and bank edits need a restart.
Web games still reload the page.

## Reload assets

Forward a local Cargo feature called `dev` to `amper_client/dev`. In the native debug
constructor, watch the tree that contains the files you load from disk.

```rust,ignore
#[cfg(all(feature = "dev", debug_assertions, not(target_arch = "wasm32")))]
{
    cx.watch_assets("data")?;
    cx.assets.watch_data("data/speed.txt")?;
}
```

Load models through `cx.assets`, graphs through `cx.anim.load_graph` and effects through
`cx.vfx.load_recipes`. Use `cx.watch_ui` separately for screens. The watcher waits for
100 ms of quiet per file, including when an editor replaces a file by renaming it.
Screen updates use elapsed time even when play is paused or slowed.
A failed update logs a warning and leaves the previous version available. Fix it and save again.

A watched cue can use a new effect or impact preset loaded in the same frame.
To rename a preset that a cue uses, add the new name first, update the cue,
then remove the old name. Each file must pass validation against the other loaded file.

* Requested GLBs, their external textures and animation sidecars, and APAKs retain
  their model IDs. For a packed texture or clip, rebuild the pack. Code-created textures
  and embedded bytes have no disk source.
* Material modules using `TextureSource::file` refresh PNG and KTX2 pixels in place.
  Keep the same GPU format, dimensions and mip count so existing bindings stay valid.
* Changes to clips and skeletons rebind the model's rigs. A texture-only edit leaves
  animation running. Graphs reuse their original variable substitutions. Only rigs using
  the edited graph restart. Append parameters and layers to preserve cached indices.
  Removing, reordering or changing existing parameter types requires a restart.
* Recipe bundles validate as a whole. Entries update by name, preserving IDs. Removing
  a name from the file leaves its old definition available until restart.
  Timing edits keep prepared mesh models. If you change the mesh asset, boxes,
  material slots or draw queue, the old models stay visible and a warning
  tells you to restart to see the change. A first mesh layer stays hidden until then.

## Time controls

A mode that shows one unit or one fight can give you keys for time. They exist only in native debug builds with `dev`.

```rust,ignore
#[cfg(all(feature = "dev", debug_assertions, not(target_arch = "wasm32")))]
cx.time_controls(TimeControls { step: 1.0 / 30.0, ..Default::default() });
```

| Key | Does |
|---|---|
| Space | Pause or continue |
| . | Pause, then one step per press |
| Enter | Run to the next moment, then pause |
| [ and ] | Slower, down to 0.05 times, or faster, up to 2 times |
| Backspace | Restart |

`TimeControls` has a field for each key. These keys no longer reach the game, except while you type in a field.
On a scripted clock, speed scales each scripted interval and then the fallback step.

* Set `step` to the length of your simulation tick.
* Slow motion shortens each frame's `dt`. A game that adds up `dt` and runs fixed ticks plays out the same, only slower.
* `Game::restart` starts the scene again from the same seed. A paused scene stays paused.
* For Enter, count hits, casts or other moments in `Game::moments`.
* Frames continue while paused, so a file you save is still loaded. Sounds already playing are not slowed or paused.
* "Paused" or the speed is shown at the left edge.

## Tuning files

Put shipping JSON tables in `data/tuning/` under the project root. Run
`amper export` there. Desktop and web packages include this whole directory,
so keep drafts and private data elsewhere. For prebuilt sites, supply it
either in the site or in the project. Launch native builds from the package
root. Web builds fetch relative to the page (16 MiB per table).

For example, save this as `data/tuning/units.json`. Speed is distance per
tick. Cast time and cooldown are both measured in ticks.

```json
{"speed": 5, "damage": 7, "cast": 10, "cooldown": 30}
```

Enable serde's derive feature. Use the same type for startup and reload.
Use `Tuning::load(path)` when serde alone can check the data. For rules
across fields, pass a function to `load_with` once. It runs after decoding
at startup and on every edit. Here a unit must finish casting before it
can attack again.

```rust,ignore
use amper_client::{Error, assets::Tuning};
use std::num::NonZeroU32;

#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct Units {
    speed: NonZeroU32,
    damage: u32,
    cast: NonZeroU32,
    cooldown: NonZeroU32,
}

impl Units {
    fn validate(&self) -> Result<(), String> {
        if self.cooldown < self.cast {
            return Err("cooldown must be at least cast".into());
        }
        Ok(())
    }
}

struct Battle {
    units: Tuning<Units>,
}

impl Battle {
    async fn load() -> Result<Self, Error> {
        let path = "data/tuning/units.json";
        #[cfg(target_arch = "wasm32")]
        let units = Tuning::load_with(path, Units::validate).await?;
        #[cfg(not(target_arch = "wasm32"))]
        let units = Tuning::load_with(path, Units::validate)?;
        Ok(Self { units })
    }

    fn attack(&self, hp: &mut u32) -> u32 {
        let stats = self.units.get();
        *hp = hp.saturating_sub(stats.damage);
        stats.cooldown.get()
    }
}
```

Await `Battle::load()` before starting the client. Propagate startup errors
so players see the file and either the violated rule or the JSON field
and line. In native debug builds,
forward your game's `dev` feature to `amper_client/dev`. In setup, enable
the watcher once and subscribe each table.

```rust,ignore
#[cfg(all(feature = "dev", debug_assertions, not(target_arch = "wasm32")))]
{
    cx.assets.watch_assets("data/tuning")?;
    self.units.watch(cx.assets)?;
}
```

Add this method to the game's `Game` implementation.

```rust,ignore
#[cfg(all(feature = "dev", debug_assertions, not(target_arch = "wasm32")))]
fn reload_data(&mut self, path: &std::path::Path, bytes: &[u8]) -> Result<(), Error> {
    self.units.reload(path, bytes)
}
```

The client delivers edits before simulation. Only call `reload` here.
Unrelated paths are ignored, so forward the same event to each table.
A failed edit logs a warning and keeps the last good stats. Compare
`revision()` with a cached revision to refresh derived values. It starts
at zero and advances only on a successful change to the file bytes.

**Network play.** Send each logical table name and its `content_hash()`
in the handshake. Reject missing or mismatched entries before simulation.
SHA-256 covers exact bytes, including whitespace and line endings. Distribute
identical files. Keep hot reload local by skipping subscriptions in network
matches unless every peer validates and applies identical data at the same
simulation tick. A startup hash alone cannot synchronize later edits.

Try the native example from the engine checkout. Change damage and save
the JSON in the example directory during the one-minute run. It prints
the new revision and stats. Without dev it prints startup values and exits.

```sh
cd crates/amper_assets/examples
cargo run -p amper_assets --example tuning --features dev
```
