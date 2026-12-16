# Impact presets

Load the VFX recipes and audio bank in the client constructor, then call
`cx.load_feel(include_bytes!("feel.json"))?`. In `Game::present`, submit each
contact once. Use `cx.camera.set_matrices(view, projection)` so the camera can
apply shake in view space.

```rust,ignore
use amper_client::feel::Impact;

cx.feel.impact(Impact {
    kind: "heavy",
    weight: 0.75,
    at: contact_point,
    source: Some(attacker_rig),
    target: Some(defender_rig),
});
```

`at` is a world-space `Vec3`. The optional source rig goes to the VFX recipe.

By default, `"scope": "rigs"` pauses animation on the source and target rigs.
Pass `None` for either missing rig. With neither rig set, the hit still
produces effects, sound and camera feedback but requests no hold.
Use `"scope": "layer"` to pause animation on every rig. The tour uses this
for `accent` and `structure_break`.

The shell plays the accepted hits after `present` and before animation updates.
Only animation pauses. Input sampling, simulation ticks, displayed motion and
the VFX clock continue. Keep damage and other gameplay decisions independent
of the return value. A queued hit can still lose its place to a heavier hit.

## Five cases

Run the [feature tour](feature-tour.md) to see the orb cycle through these
landings. The table shows requested animation holds with reduced motion off.

| Landing | Preset | Weight | Hold | Feedback |
| --- | --- | ---: | ---: | --- |
| Basic impact | `basic` | 0.2 | 0 ms | Small ripple, quiet cue, no shake |
| Heavy impact | `heavy` | 0.75 | 60 ms | Sparks and a camera kick |
| Medium impact | `medium` | 0.6 | 36 ms | Brief pause and a smaller kick |
| Accent | `accent` | 0.9 | 90 ms | Louder cue and stronger kick |
| Structure break | `structure_break` | 1 | 120 ms | Largest ring and full kick |

## Preset file

Each key except `budget` names a preset. This file uses the tour’s recipes
and cue. See `crates/amper_client/examples/feature_tour/feel.json` for all five.

```json
{
  "budget": {"limit": 4, "window": 0.15, "radius": 0.5, "reserve_at": 0.75},
  "heavy": {
    "scope": "rigs",
    "stop_ms": 80,
    "kick": 0.7,
    "size": 1.2,
    "volume": 0.8,
    "effect": "pulse",
    "soft_effect": "ripple",
    "cue": "ping"
  }
}
```

Weight must be greater than zero and at most one. It multiplies the hold
duration (0–120 ms), kick (0–1), positive VFX size and one-shot volume (0–1).
The camera squares the remaining kick as it decays. The tour shares one tone
across presets. Set `cue` to a different bank entry for a distinct sting.

For native debug builds with `dev`, call `cx.watch_assets("data")?` and
`cx.watch_feel("data/feel.json")?` after loading recipes and audio.
`watch_feel` reads the file and subscribes through `watch_data`. The shell
handles this path directly. An invalid edit or unknown recipe or cue leaves
the previous presets in use.

## Accessibility and limits

Set `settings.accessibility.screen_shake` to `ScreenShake::Off`, `Low` or
`Full` (see [Video options](video-options.md)). `reduce_motion` clears impact shake, quarters new
holds and selects `soft_effect`. Author that recipe without bright flashes.
The tour replaces additive sparks with an alpha-blended ring. A
`flash_intensity` below 1 also selects the soft recipe.

The optional `budget` applies to all presets on one client. Omitted fields
use the values above except for `reserve_at`, which defaults to zero. `limit` is a positive integer, `window` is a
positive duration in seconds of display time, and `radius` is a nonnegative
distance in world units.

Set `reserve_at` between zero and one. Zero lets every hit use any slot.
The tour allows four hits in any rolling 150 ms. Hits below weight
0.75 can use at most `limit - 1` slots. A hit at or above 0.75 can use any
free slot, including the reserved one. In the tour, three light hits
leave room for an accent. No hit evicts a hit that already played.

Within a frame, heavier hits win and ties keep submission order. Contacts
within `radius` of each other compete for one slot. A contact within
`radius` of an already played hit is suppressed until that hit leaves the
window, regardless of weight.

The frame uses the largest kick and the longest hold requested for each
rig or layer. Each rig and the animation layer track their holds independently.
A later hit cannot extend an active hold on the same rig or layer.
The timeline’s own hit-stop limits still apply.
