# Ability footprints and telegraphs

Keep the footprint in the simulation. Pass a copy to the presenter on every
windup frame. Ground coordinates `(x, y)` map to world `(x, 0, y)`.

## Ground splash on grass

A unit with radius 0.5 at distance 3.5 just touches a radius 3 splash.
Both the rules and the indicator use the radius of the splash itself.

```rust
use amper_core::{Vec2, ability::Footprint};
use amper_vfx::{Telegraph, TelegraphStyle};

let splash = Footprint::Disc { center: Vec2::ZERO, radius: 3.0 };
let point = Vec2::new(3.5, 0.0);
assert!(!splash.contains(point));
assert!(splash.overlaps_disc(point, 0.5));

let style = TelegraphStyle::contrast([0.04, 0.6, 1.0]);
let warning = Telegraph::from_footprint(splash, style, 0.75);
assert_eq!(warning.fill, 0.75);
```

Call `cx.vfx.telegraph(&warning)` in `present`. The preset darkens the
team colour for the fill and lightens it for the stroke. A dark border
separates the stroke from light grass and grey stone. The stroke straddles
the boundary. Its thickness has no effect on hits.

In a recipe, a `telegraph` layer accepts `circle`, `ring`, `cone`, `line`,
`dash` or `rect` as its `shape`. Omit the field for a circle. An unknown
shape prevents the file from loading and the error names the shape.

## Line query on the hit tick

For a cast that starts at tick 40 and resolves at 100, drive the fill from
the same ticks the server checks. The capsule has eight units between cap
centres and a half-unit radius. The full sweep spans nine units, from
x = −0.5 to x = 8.5.

```rust
use amper_core::{Vec2, ability::{Cooldown, Footprint, Target, first_hit}};
use amper_vfx::{Telegraph, TelegraphStyle};

let from = Vec2::ZERO;
let to = Vec2::new(8.0, 0.0);
let path = Footprint::Line { from, to, radius: 0.5 };
let cast = Cooldown { start: 40, ready: 100 };
let style = TelegraphStyle::contrast([1.0, 0.12, 0.05]);
let frame = |tick| Telegraph::from_footprint(path, style, cast.view(tick, 60).fill);
assert!(frame(99).fill < 1.0);
assert_eq!(frame(100).fill, 1.0);

let target = Target { id: 7, center: Vec2::new(5.0, 0.0), radius: 0.5 };
assert_eq!(first_hit(from, to, 0.5, &[target]), Some((0.5, 7)));
```

Resolve this cast once at tick 100. The hit fraction measures travel along
the segment. Equal fractions select the lower id. For integer coordinates,
use `IntFootprint` and `IntTarget` with `[i32; 2]` coordinates and offsets
and `u32` radii. Use one scale for all lengths. Both `sweep_disc_int` and
`first_hit_int` round contact time up to a multiple of 2⁻²⁴. Divide the
returned time by `FRACTION_ONE` to get the fraction of the segment.

## Query a ring

Wind up for 120 ticks at 60 Hz. On the impact tick, query the ring and
stun the returned ids for one second. Units entirely in the hole stay safe.
Contact with either rim counts.

```rust
use amper_core::{Vec2, ability::{Cooldown, Footprint, Target}};
use amper_vfx::{Telegraph, TelegraphStyle};

let ring = Footprint::Ring { center: Vec2::ZERO, inner: 1.55, outer: 3.5 };
let cast = Cooldown { start: 0, ready: 120 };
let style = TelegraphStyle::contrast([1.0, 0.32, 0.06]);
let warning = Telegraph::from_footprint(ring, style, cast.view(80, 60).fill);
assert_eq!(warning.fill, 80.0 / 120.0);
let units = [
    Target { id: 1, center: Vec2::ZERO, radius: 0.32 },
    Target { id: 2, center: Vec2::new(2.5, 0.0), radius: 0.32 },
];
let stuns: Vec<_> = ring.query(&units, units.len()).into_iter()
    .map(|id| (id, cast.ready + 60)).collect();
assert_eq!(stuns, [(2, 180)]);
```

The query orders targets by centre distance, then id, before applying
the limit. A line measures distance from its start. To keep only the
nearest three hits, pass 3 as the limit. For repeated queries, keep a
`Vec<u64>` with capacity 3 and call `ring.query_into(&units, 3, &mut hits)`.
Each call clears the vector and reuses its storage.

Run `cargo run -p amper_client --example abilities` to see the ring and
ability bar. Append `-- --capture /tmp/amper-footprints` to save windup,
impact and stun frames. The example shows stunned units in orange with
a gold marker.

## Bind the HUD

`Cooldown::view(now, hz)` takes a positive tick rate and non-wrapping ticks.
It returns elapsed fill, remaining seconds rounded up and a ready flag.
Declare an `amper_ui::ability::CooldownBinding` with a float slot name,
use that name as the `bind` of a radial or bar, and call `write` with the
model and view each update.

For the full tile, load a font, register the icon, then call
`AbilitySlot::declare(ui, "ring")` before loading the screen. Insert
`slot.node("circle", "Q")` in its children and call
`slot.update(ui.model(), cooldown, charges, now, hz)`. The caller supplies
the charge count and recharge interval. The tile shows up to six pips,
then switches to a numeric count. Its rim flashes for a quarter second
rounded up to whole ticks when a nonempty cooldown ends.
