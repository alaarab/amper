# Save and load a game

1. Add `amper_save`, `serde` with the derive feature and `serde_json` to your game.
   Give each saved type a permanent name. A type can hold the whole simulation
   or just one component store.

   ```rust
   use amper_save::{Format, Metadata, Saved, Slots, Snapshot};
   use serde::{Deserialize, Serialize};
   use std::collections::BTreeMap;

   #[derive(Serialize, Deserialize)]
   struct Health(BTreeMap<u64, u32>);

   impl Saved for Health {
       const NAME: &'static str = "health";
   }
   ```

2. Capture at a tick boundary. Use stable entity IDs. For a partial save,
   collect only the IDs you want into the map. Capture each type once.
   Leave out caches and graphics handles.

   ```rust
   fn save(slots: &Slots, tick: u64, hp: &Health, png: Vec<u8>) -> std::io::Result<()> {
       let mut state = Snapshot::new(tick, Metadata {
           title: "Harbour".into(),
           thumbnail_png: png,
           ..Metadata::default()
       });
       state.capture(hp)?;
       slots.save("one", &state, Format::Binary)
   }
   ```

   For replay, include the tick, ID allocator, pending commands, timers and every
   random stream's `Rng::checkpoint()`. Resume with `Rng::from_checkpoint(pair)`.
   Keep the same rules, configuration and input order. Use ordered collections
   and JSON-compatible data. Encode non-finite floats with `to_bits()` and
   restore with `from_bits()`. Capture rejects non-finite numbers and lossy encodings such as `Some(None)`.

3. Open a directory under your game's writable user data folder.
   Slot names take 1 to 64 lowercase ASCII letters, digits, underscores or hyphens.

   ```rust
   fn load(dir: &std::path::Path) -> std::io::Result<Health> {
       let slots = Slots::open(dir)?;
       let state = slots.load("one")?;
       state.restore::<Health>()
   }
   ```

   Restore all types into a fresh world before replacing the live one.
   Call `slots.menu()?` when opening the menu. It returns a metadata result per slot
   and reads only the small `slot-<name>.card` file that each save writes beside it.
   The card checks both the metadata and the start of the save. A missing, older or
   damaged card makes the menu read the full save until the next save writes a fresh card.
   Call `slots.list()?` on a worker to read and check every complete save. Set `unix_seconds` yourself.
   Use a small PNG. The engine stores its bytes unchanged.

4. Pick `Format::Json` to inspect fields or `Format::Binary` for a zlib-compressed
   snapshot. Both verify SHA-256. Editing fields invalidates the checksum.
   The limit is 256 MiB for either the compact payload or the stored file.
   A native save syncs a temporary file before replacing its destination.
   Load falls back to the previous verified generation on damage or a missing file. Check `state.recovered_from` to warn the player.
   If the JSON format number drops to zero, the loader treats the file as damaged. A higher format number stops loading and saving. Open that slot with a newer engine.

5. Increase `Saved::VERSION` when a layout changes. Keep matching field names.
   For a new field use a serde default. Also implement a migration returning `Ok(())` for each compatible step. For a rename from version 1 to 2,
   put this code inside the new type's Saved implementation.

   ```rust
   const VERSION: u32 = 2;
   fn migrate(from: u32, fields: &mut serde_json::Value) -> std::io::Result<()> {
       if from != 1 {
           return Err(std::io::Error::other("unknown layout"));
       }
       fields["health"] = fields["hp"].take();
       Ok(())
   }
   ```

   Each call advances one version. Keep old steps for players who skip releases.
   A slot refuses writes that remove or downgrade a saved component from either generation. Use a new slot for a smaller selection or an intentional downgrade.

6. Keep one `Autosave::default()` and one pending job per slot. When
   `timer.due(tick, interval)` returns true and no job is pending, move a
   frozen copy of your game into a native worker. The interval is a nonzero
   number of ticks.

   ```rust
   let job = slots.save_async("auto".into(), Format::Binary, move || {
       let mut state = Snapshot::new(tick, Metadata::default());
       state.capture(&frozen_world)?;
       Ok(state)
   })?;
   ```

   Poll `job.is_finished()` each frame. Join the finished job and check both
   results. Call `timer.saved(tick)` with the captured tick on success.
   Surface errors and retry with a delay. Finish pending work before quitting.

7. On desktop, enable the platform's `steam` feature and import
   `amper_save::CloudSave`. Use `steam.upload("one", &state.encode(Format::Binary)?)?`
   with the concrete Steam client. Decode downloaded bytes with
   `Snapshot::decode(&steam.download("one")?)?`. Compare metadata and let
   players resolve conflicts before replacing a local slot. Keep local saves
   when cloud access fails. Steam stores a single generation. Download and verify it first. Keep divergent worlds in separate local slots until the player picks one. Upload that choice and verify the download before deleting either copy. These SDK calls are synchronous. Steam uploads are limited to 100 MiB.

8. In a browser, await `amper_save::web::save("my-game", "one", &state, Format::Binary)`
   and `amper_save::web::load("my-game", "one")`. Use a dedicated IndexedDB
   database per game. Await `web::list("my-game")` for the slot menu. Handle quota and concurrent write errors. Storage is
   asynchronous. Encoding runs on the caller, so use a web worker for large worlds.
