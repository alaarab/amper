# Animation events

Suppose a model row has `"strike": 0.7` and a rule applies damage 42 ticks after
a swing starts. Editing the swing can leave the flash and damage out of sync.
Remove the float and put a `hit` event on the clip. Use that event for both.

## Author the swing

For a Blender action, put a pose marker named `hit` on the contact pose.
`amper art export` subtracts the action's first frame. You can also add
`"events": [{"name":"hit","frame":21}]` to the clip in `art.json`.
The exporter combines both lists, so enter each occurrence once.

Here is a complete `actor.anim.json` beside `actor.glb`.

```json
{
  "version": 1,
  "fps": 30,
  "clips": {
    "swing": {
      "frames": 30,
      "events": [
        {"name": "cast_point", "frame": 0},
        {"name": "hit", "frame": 21},
        {"name": "release", "frame": 25.5}
      ]
    }
  }
}
```

Frames start at zero. A span of 30 frames includes frame 30. Names are
case-sensitive. You can repeat `footstep` at different frames and use custom
names such as `sleeve_rustle`.

A glTF animation can carry the same array in `animations[i].extras.events`.
Import adds those events to the sidecar at its frame rate (30 fps by default).
For embedded events, use the imported model's `sidecar` or serialize it for
rules builds. The original JSON file alone only contains its own events.
APAK stores the merged sidecar.

Run `amper anim-graph actor.graph.json --model actor.glb --clips` to check the
model and graph. A duplicate name at the same frame or an event past the end
fails the check. Add `--script inputs.txt --markers` to see playback events.

## Schedule damage

A rules crate can load just the JSON with `amper_assets`. Resolve the timing
when loading the move and cache the offset. The entry pose is tick zero.

```rust,ignore
let data = amper_assets::AnimSidecar::from_json(bytes)?;
let events = data.clip_events("swing", 60, 1.0)?;
let hit = events.iter().find(|event| event.name == "hit").ok_or("missing hit")?;
assert_eq!(hit.normalized, 0.7);
assert_eq!(hit.tick, 42);
let damage_tick = start_tick.checked_add(hit.tick).ok_or("tick overflow")?;
```

The tick is the first one at or after the event. Amper computes
`ceil(frame × ticks_per_second / (fps × speed))` in binary64 using the supplied
`f32` frame and speed. At 1.5× the hit falls on tick 28. Use the same data,
rate and speed on every peer. For a fixed schedule start at frame zero and
advance once per tick at constant positive speed. If the rules pause, change
speed or cancel the move, adjust or cancel the scheduled damage too.

## Flash on the client

Resolve `let hit = anim.marker("hit").ok_or("missing hit")?;` after registering
the model. With a registered `ClipId`, `anim.clip_events(model, clip, 60, 1.0)`
returns the same schedule. After animation update, forward each matching
event to the game's flash or feel handler. In the client shell, read
`cx.events` in `Game::after_anim`. Damage stays on the rules clock.

```rust,ignore
for event in anim.events() {
    if matches!(event, amper_client_core::AnimEvent::Marker { rig, name, .. }
        if *rig == actor && *name == hit)
    {
        flash_at_hand(actor);
    }
}
```

`LayerView::events()` gives just that layer's markers, including inside
`PoseHooks::edit_pose`. Read one list to avoid handling a marker twice.
Entry fires markers at the starting sample. Subsequent updates exclude the
old position and include the new one, even in reverse and across multiple
loops. Seeking emits nothing. A transition starts the destination clock.
In a blend tree a leaf needs at least half the total tree weight. The right
leaf wins a tie. Skipped pose updates deliver crossings on the next evaluation.

With [hot reload](hot-reload.md) enabled, saving a watched sidecar rebinds
the model's rigs. Rebuild a watched pack after editing its source. Reload
cached rules data separately at a synchronized boundary.

Run `cargo run -p amper_anim --example swing` in a terminal to see the
character swing twice. Each hit lights a star at the hand for three frames.
