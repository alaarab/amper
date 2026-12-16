# Cue tables

Use a cue for a presentation event that can play several things together.
For example, put a `release` [marker](animation-events.md) on a clip and
raise `landing` when the rules report contact. The marker tells the client
when to play a sound at the hand. The contact already has a world position.

Save this as `cues.json`. It uses the recipes, bank and [impact presets](feel.md)
from the feature tour.

```json
{
  "release": {
    "throttle_ms": 80,
    "variants": [
      {"socket":"socket_hand", "effect":"pulse", "soft_effect":"ripple",
       "sound":"ping", "volume":[0.4,0.6], "pitch":[0.9,1.0]},
      {"socket":"socket_hand", "effect":"ripple",
       "sound":"ping", "volume":[0.5,0.5], "pitch":[1.0,1.1]}
    ]
  },
  "landing": {
    "variants": [{"impact":"heavy", "weight":0.75}]
  }
}
```

In the constructor, load the recipes and audio bank first, then call
`cx.load_feel(include_bytes!("feel.json"))?` and
`cx.load_cues(include_bytes!("cues.json"))?`. In a native debug build with
`dev`, use `cx.watch_assets("data")?` and `cx.watch_cues("data/cues.json")?`
for live editing. A bad edit preserves the table and active throttles.
A successful replacement starts with fresh throttles.

In `Game::present`, subscribe once each frame the actor is visible. Here
`actor_id` and `cast_number` are stable `u64` values. Pass the contact point
only on the frame the landing arrives.

```rust,ignore
use amper_client::cues::CueAt;

let at = CueAt {
    entity: Some(actor_id),
    seed: cast_number,
    rig: Some(actor_rig),
    ..Default::default()
};
cx.cues.listen(actor_rig, at);
if let Some(point) = new_contact {
    cx.cues.fire("landing", CueAt { point: Some(point), ..at });
}
```

Each marker crossing dispatches its exact name after pose evaluation.
Manual calls use the same evaluated pose. Cue impacts play immediately and
start their holds on the next animation interval.
A resolved socket anchors the effect and supplies a world point for audio
and impact. Otherwise the client tries the explicit point, then the rig root.
Without a position only sound plays, as UI audio. The bank still controls
the mixer bus. An impact includes its preset's own sound and effect.

The same entity and seed reproduce the variant and audio variation. Change
the seed for a new manual occurrence. While subscribed, each rig adds the
number of prior crossings of that cue to the seed, even across loops. Skipping
a frame of subscription or changing entity or seed resets the count. Volume and pitch are ordered multiplier pairs
that default to `[1,1]`. Volume and impact weight top out at one. Pitch and
weight must be positive. Reduced motion or reduced flash intensity selects
`soft_effect`, skipping direct VFX if omitted. Impacts use their own soft preset.

The optional throttle uses display milliseconds per cue and entity. Without
an entity it uses the rig, then a shared slot for unowned calls. A false
return from `fire` means unknown name, invalid point, missing position for a silent variant, or active throttle.
Playback still depends on mixer limits, VFX capacity and the impact budget.
