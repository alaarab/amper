# Migrating from Train 58 to 59

1. Search recipe files for the old values below. Replace them in both
   `primitive` and `shape`. An unknown silhouette now fails to load on a quad,
   burst, emitter or decal. Omit both fields for the layer default. Keep event names in your own recipe lookup table.

   | Old value | New value |
   | --- | --- |
   | `Muzzle`, `Thrust`, `Hook` | `spark` |
   | `lockToken` | `shard` |
   | `projectileTrail` | `trail` |
   | `Ward`, `deathMarker` | `stamp` |
   | `Hammer`, `Surge`, `Throw` | `glow` |

2. Use `minor`, `major` and `critical` for new effect priorities.
   Existing priority aliases still load. Choose your own tint when
   calling `TelegraphStyle::contrast`.
3. If you copied the feature tour, rename `last_hit` to `medium` and
   `kill_sting` to `accent` in both the event list and the JSON file.
   The example HUD now uses `ring`, `line` and `area` for its three slots.
4. Follow the [previous migration](migrating-57-to-58.md) for
   project settings, audio routing, prediction and motion presets.
   Declare custom buses in the bank or register them in Rust before
   loading it. An existing bus with the same parent keeps its settings
   on reload. Change its gain through the mixer.
5. Set `budget.reserve_at` to `0.75` in your [feedback presets](feel.md)
   to keep one slot for heavy impacts as before. Omit it to let any
   weight use the final slot.
6. For the downstream CI job, set `AMPER_GAME_SOURCE` to the clone path
   on the runner and `AMPER_GAME_CLIENT` to your Cargo package name.

## Internal fixtures

Update browser test readers to watch for the `unit` event.
The socket in the headless sample is now `socket_tool`. Test pack
names and codec fixtures changed. Your saved data needs no conversion.
