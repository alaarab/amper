# Status effects

Give each target an `amper_core::effects::Effects<K, Source>`. Call
`advance(tick, emit)` before applying effects at that tick. The callback receives
the scheduled tick, `Event::Pulse` or `Event::Expire`, and the stack, including its
source. If several ticks pass between calls, events arrive in tick order.
Ties follow insertion order.

## Longest stun wins

```rust
use amper_core::effects::{Effects, Policy, Spec};
use std::num::NonZeroU32;

let mut effects = Effects::default();
let stun = |ticks| Spec {
    kind: 1_u8,
    source: 7_u32,
    duration: NonZeroU32::new(ticks).unwrap(),
    interval: None,
};
assert!(effects.apply(stun(60), 10, Policy::Longest));
effects.advance(30, |_, _, _| unreachable!());
assert!(!effects.apply(stun(20), 30, Policy::Longest));
assert_eq!(effects.iter().next().unwrap().expires, 70);
```

At tick 30 the first stun has 40 ticks left. The second would end at 50.
`Longest` keeps the first source and deadline, including on a tie.
`Refresh` would end the stun at 50 and `Add` at 90. Accepted replacements
take the incoming source and restart the pulse clock.

## Unstoppable rejects hostile control

Use the target's state and the incoming source to decide immunity. Here kind
1 is control and source 7 is hostile.

```rust,ignore
let accepted = effects.apply_unless(stun(90), 30, Policy::Longest, |_, spec| {
    unstoppable && spec.kind == 1 && spec.source == 7
});
```

An immune target keeps its existing timers. Play the apply stinger only
when the call returns true.

## Stacks and replays

Use one policy per kind. With `Policy::Stacks { cap: 2, shared_expiry: false }`,
ten-tick stacks added at 2 and 5 expire at 12 and 15. Set `shared_expiry`
to true and both expire at 15. A third application at 6 changes nothing.
Each stack pulses independently. An interval of 5 on the stack added at 5
gives one pulse at 10, with none on application or expiry. For a shield
charge, `take(&kind)` consumes the oldest stack immediately.

Clone the list at a checkpoint and restore by assignment. Feed
`effects.digest(|&kind| u64::from(kind), |&source| u64::from(source))`
into the world hash for the numeric IDs above. Include the world tick separately.
Use stable IDs across builds. The digest includes stack order, sources,
deadlines, intervals and next pulses. The list retains storage after expiry.

## Reading a unit

Run `cargo run -p amper_client --features net --example status_effects`.
The example uses the client's net feature to access the rules crate.
Append `-- --capture` to save 1080p frames in the working directory.
Compare `effects.png`, `effects-grass.png` and `effects-stone.png` for the
three grounds. Compare `effects-stun.png` with `effects-cvd.png` for the
same frame before and after a deuteranopia simulation.

Register `Pips::new(cx.vfx, cx.ui.world(), "Inter")?` after loading the font.
Only the overflow count needs text. Set the camera before calling
`Pips::draw` so the row faces the viewer. Set `Unit::feet` on the ground
and supply height and radius in world units. The ring projects onto scene
geometry within 18% of the radius above or below the feet.

Map active kinds into a fresh `amper_client::status::Markers` per unit each
frame. Repeated roles share a slot. The cap selects up to three roles in
the order below. Zero hides the row and ring. The pips scale with projected
unit radius, from 18 to 24 pixels at 1080p. In `effects-crowd.png` the middle
unit has six roles. Control, taunt and burst appear first, followed by `+3`.

| Role | Icon | Ring when first |
|---|---|---|
| Control | Violet stars | Solid |
| Taunt | Pink badge with an exclamation point | Pulses |
| Burst | Amber starburst | Breathes slightly |
| Shield | Blue crest | Double |
| Heal | Mint cross | Solid |
| Damage over time | Orange droplet | Dashed |
| Debuff | Lavender downward chevron | Solid |
| Buff | Lime upward chevron | Solid |
| Overheal | Grey hollow cross | None |

The left unit's taunt has a dark exclamation point cut into its badge.
The middle unit's burst has a solid centre and pointed rays. When stun
joins taunt, stars take the first slot and the ring holds steady.

On the right, regeneration adds five HP every 15 ticks. The first pulse
takes 95 HP to 100. The next would waste all five, so the example replaces
the solid cross with a muted hollow cross for 15 ticks. The shield stays
visible in `overheal.png`.

Call `Pips::stinger` once per transition. Application flashes a larger ring
and expiry draws a smaller, dimmer one. Pass a callback for extra feedback
or `None` for the ring alone. Overheal skips both the flash and callback.
The reduced motion setting freezes the rings and suppresses stingers,
including their callbacks.
