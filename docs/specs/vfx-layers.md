# VFX recipes and layer schema

The client owns one `Vfx` instance. During initialization, call `load_recipes`
with a recipe, an array of recipes, or a bundle with a `recipes` array.
`recipe(name)` finds the stable ID used by `spawn`. A game’s look compiler can
send its current output directly to this loader. Unknown content metadata is
preserved by the compiler and ignored by the engine.

```json
{
  "recipe": "example/windup",
  "anchor": "area",
  "clock": "actors",
  "priority": "minor",
  "life": 0.75,
  "state_bound": true,
  "release": 0.09,
  "layers": [
    {
      "decal": {
        "primitive": "Glyph",
        "color": "accent2",
        "tint_alpha": 0.55,
        "clock": "world",
        "projection_height": 0.45
      }
    },
    {
      "telegraph": {
        "shape": "ring",
        "dimensions": "simulation_footprint",
        "radius": 1.25,
        "width": 0.1,
        "outline": 0.04,
        "color": "#FDE09ACC",
        "draw_order": "overlay"
      }
    }
  ]
}
```

## Anchors, timing, and draw order

- `anchor` describes the placement expected from the presenter. The actual
  `Anchor` is passed to `spawn` and `keep`. Use `Point` or `Ground` for
  world positions, `RigBody { rig, ground }` or `AboveRig` for a rig root,
  and `Socket { rig, socket, upright }` for an animated socket. `Area`,
  `Segment` and `Velocity` carry simulation dimensions or facing. Positions
  are renderer world metres, with +Y up and -Z local forward. Ground positions
  use `Vec2(x, z)`.
- Recipe and optional layer `clock` values are `world`, `source`, `target`,
  `actors` and `ui`. Supply source and target rig IDs in `SpawnParams`.
  `actors` uses the slower of the two actor deltas for the frame. A missing
  actor selects the world timeline. Every layer can set `time_scale` (default
  1), `delay`, and an optional `seconds` limit in its own clock. A zero
  scale holds the layer at age zero. Delay and duration are measured in
  scaled seconds.
- One-shots expire at `life`, or at the spawn's positive life override.
  `state_bound: true`, mesh `holdUntil` or mesh `playback: "state"` lets
  the recipe continue while `keep(handle, anchor, params)` is called each
  rendered frame. The presenter decides which state transitions end a hold.
  The first unkept frame starts the release fade. `release(handle)` also
  starts the fade, `stop(handle)` removes the instance immediately, and
  `keep` can recover a releasing instance until it retires. Release time
  advances on the unscaled frame clock and defaults to 0.09 s. `keep`
  returns `HandleStatus::Stale` once the instance has ended or been evicted,
  and then changes nothing. `spawn_retained` holds a recipe with no `keep`
  calls and spawns it again after an eviction (client spec 5.5).
- Every layer accepts `color` as a hex sRGB `#RRGGBB` or `#RRGGBBAA`,
  a linear RGB or RGBA array, or `cue`, `accent`, `accent2`, `tint`.
  `team` is still accepted as the old name for `tint`.
  Hex alpha is linear coverage. `tint_alpha` and `Vfx::set_tint_alpha`
  multiply that alpha without changing RGB. `keep` supplies live size,
  cue RGB and fill progress.
- Recipe and layer `draw_order` accept `default` (3010) and `overlay`
  (3024); `signature` and `gameplay_telegraph` are still accepted as their
  old names. Layers inherit the recipe's order unless overridden. The
  renderer interleaves contributor and material-module draws by queue and
  depth. Overlay warnings draw after base geometry. `Vfx::telegraph(&Telegraph)`
  sends a one-frame indicator directly to the overlay queue. Put custom
  base-order transparent materials below 3024.
  Opaque mesh slots use the opaque pass and write depth.
- `priority` is `ambient`, `minor`, `major` or `critical`; the old names
  `cast`, `contact` and `ultimate` are still accepted.

## Layer fields

Each layer uses a single key such as `{"beam": {...}}`. Widths, radii and
lengths are in metres. `size` and light `intensity` can be numbers or
ordered `[[progress, value], ...]` curves. Time-independent recipe fields are
resolved at initialization or interpreted from retained recipe data during
presentation. The frame path reuses pre-sized storage.

| Layer | Fields and behavior |
| --- | --- |
| `mesh` | `asset` names a static GLB or APAK. Alternatively, `boxes` contains `{material, center, size, yaw?}` in Blender coordinates (yaw in degrees). A box whose material the layer does not list is an error. Material slots are keyed by exported name and accept `color`, `blend` (`opaque`, `additive`, `alpha`, `alpha_over`), `emission`, `emission_limit`, `opacity`, `tint`, `falloff`, `rim`. Mesh `alpha` adds light with a +0.30 emission bias. Opaque coverage below 0.35 is clipped, including in the depth pass. |
| `mesh` scale and lifetime | `scale: {mode, referenceMeters, tileMeters?}` supports `fixed`, `uniform` (`cueSize`), `areaRadius`, `beamWidth`, `beamSpan`, `lineFootprint`, `beamTile`, and `length`. The result multiplies retained `mesh_scale` (`meshScale` alias, XYZ in renderer coordinates) and optional unit root scale with `model_relative`. The layer accepts `scaleOverLife`, `fadeOverLife`, `riseSeconds`, `pulseHz`, `hold`, `boost`, `coverage_cap` and transparent `soft_distance`. `Vfx::prepare_meshes` installs the distinct appearances into `RenderSetup` using the requested model ID range and returns missing asset names. |
| `flipbook` | `atlas`, `grid: [cols, rows]`, `fps`, `loop`, `placement` (`billboard`, `ground`, `strip`), `size`, `radius_scale`, `blend` (`additive` or `alpha`), `alpha` (`straight` or `premultiplied`), `intensity`, `random_start`, `tile_meters`, and optional `low_res: {atlas, grid, fps}`. Medium selects a registered low-res atlas when available. Frames are top-left row-major, half-texel inset, wrapped or clamped after the seeded start offset. Author one-shot sheets with a transparent last frame. Register sRGB RGBA8 pixels through `Vfx::register_texture`. |
| `quad`, `burst`, `emitter` | CPU-placed SDF quads. `shape` or `primitive` selects a built-in silhouette. `size`, `width`, `length`, `height`, `forward`, `opacity`, `texture`, `shader` and `data: [f32; 4]` are common. The `burst` and `emitter` accept `count` or `[min,max]`, ranges for `life` and `speed`, `cone` in degrees, `gravity`, `drag`, `motion` and `secondary`. Motion is sampled from seed and age on the CPU. `emitter` repeats these trajectories in place. |
| `trail` | Up to 16 recent anchor samples, kept for each layer on its own clock, contribute camera-facing ribbon sections. `width`, `texture`, `shader`, and `seconds` control appearance and the envelope (default 0.205 s). For authored stationary streaks, `length` or `reach` provides the fallback length. |
| `beam` | A `Segment` supplies start, direction, and target length. `interpolate_seconds` (default 0.045) linearly interpolates length from the last displayed span using the layer's clock. `width`, `length`, `tile_meters`, `texture`, `shader` control the strip. A strip flipbook and a span-scaled mesh can follow the recipe-clock segment interpolation. |
| `decal` | `shape` or `primitive`, `texture`, `width`, `length`, `size`, `height`, `projection_height`, `shader`, `opacity`. Reconstructs visible world position from opaque depth and accepts only pixels inside the projection footprint and vertical band. Set projection height to zero for a flat quad. |
| `telegraph` | `shape` is `circle` (default), `ring`, `cone`, `line`, `dash` or `rect`. Unknown names prevent the file from loading. Radius, range, width, half-width, length and arc (JSON degrees, `Shape::Cone` radians) describe the inside edge of the threat footprint. `dimensions: "simulation_footprint"` prefers the radius or span supplied by the anchor. `outline`, `opacity` and `projection_height` control rendering. Fill comes from live progress. The presenter supplies the relation or accessibility color. |
| `light` | A point light with `intensity`, `radius` (or `radius_meters`), `height`, `color` and optional `seconds`. Legacy light layers without intensity draw a billboard glow. Point lights affect the renderer's default material and opt-in game materials. |
| `shake` | The loader accepts legacy camera trauma metadata. Camera kick remains presenter-owned. |

When a mesh uses `boxes`, each box names a slot in that layer's `materials`.
`Vfx::load_recipes` skips boxes with unknown names and logs one warning per
recipe and material name, including across reloads. The other boxes and
recipes still load. A mesh with an `asset` ignores `boxes`.

Except with `alpha_over`, a mesh pixel darker than about `#2B2B2B` takes
the layer tint. The shader checks the brightest channel after texture and
vertex colour multiplication against 0.024 in linear RGB. If the tint is
also below that threshold, the pixel turns orange.

For smoke or a tinted shell, use a slot such as
`{"blend":"alpha_over","color":[0.1,0.1,0.1],"opacity":0.5}`.
It draws back to front with transparent effects. Each face contributes
its surface color times coverage and leaves the uncovered fraction of the
scene visible. Both sides draw. Soft intersections and `coverage_cap`
still reduce coverage. This mode ignores emission and boost.

On HDR frames, a positive finite `emission_limit` replaces the opaque
multiplier cap (normally 1.28) or limits the brightest RGB channel before
coverage for `additive` and `alpha`. By default those two modes have no
RGB limit unless `coverage_cap` is positive, in which case the limit is
`1.02 + 0.20 * coverage_cap`. For example, a capped core can use
`{"blend":"additive","emission":4,"emission_limit":3}` to reach 3
before coverage. The limit never increases coverage. LDR frames keep
the default limits.

## Game-supplied quad shapes

The built-in runtime silhouettes cover core, ring, spark, dust, shard,
ribbon, glyph and cross. Both `shape` and `primitive` must name known silhouettes when supplied.
See the [migration table](../../book/src/migrating-58-to-59.md) for replacements. For exact game-specific shapes, register source with
`Vfx::register_quad_shader(name, wgsl)`. Implement
`fn shade(v: Fragment) -> vec4<f32>` using the
[`batch.wgsl`](../../crates/amper_vfx/src/batch.wgsl) ABI and return
premultiplied RGBA. `local_uv(v)` evaluates the projected position when
applicable and `atlas_sample(v, uv)` samples the assigned rect.
A recipe references the registered `shader` by name. A presenter can also
submit a world-space `Quad` with the returned shader and texture IDs.

The batch has 2,112 quad slots. Immediate indicators and late recipe layers
are admitted ahead of cosmetic draws. Native clients default to 512 live
instances and wasm clients to 256. A higher-priority spawn can replace the
oldest instance at the lowest available priority. The renderer selects the
brightest 32 point lights in High and eight in Medium. The quad stream uses
a vertex buffer, uniform and sampled textures in both WebGPU and WebGL2.
Medium reads packed depth, while High reads resolved floating-point depth.

## Capture

Build the CLI with `cargo build --offline -p amper_tools --features golden --bin amper`.

`amper vfx-sheet --recipes <bundle.json> --assets <root> --out <dir> <recipe-id>…`
renders square stages through the fixed-step golden capture path and writes one
960 × 320 PNG per recipe. Columns are ages 0.1, 0.3 and 0.6 s. The report lists
which named assets were missing. Sampled ages after one-shot expiry show the
neutral ground. A preview uses neutral anchors, a fixed palette and a seed.
`--backend gl` exercises the Medium downlevel path.

`amper vfx-sheet --check-overlap tests/golden/vfx-overlap <out> lavapipe`
runs the overlap golden through the engine's metric runner. The cyan immediate
telegraph and the green recipe telegraph both cross the signature mesh and quad.

## Impact recipes

Load `crates/amper_vfx/recipes/impacts.json` with `Vfx::load_recipes`.
Spawn `sweep` at an `Anchor::Socket` on the same rig as the numeric
`tip_socket` in the recipe. Set that index to the second socket on your rig.
Each trail sample joins the previous pair with two triangles. Missing poses
break the strip. Ordinary trails still use a camera-facing width.

Spawn `shockwave`, `scorch` and `blood` at a point on the ground.
The ring uses a decal size curve in metres and requires opaque scene depth.
A positive `decal_limit` on a transient decal-only recipe fades it to zero
and replaces the oldest matching spawn at capacity. Retained spawns reject
these recipes. Omit the limit for the original pool and fade behavior.

## Light from a hit

Set a top-level `light_curve` on a recipe. This example places a warm light
half a metre above the anchor. It expands from one to three metres over
0.6 seconds. Set `disable_light` to true to suppress both the curve and any
legacy light layers on this recipe.

```json
{
  "recipe": "impact_glow", "anchor": "point", "clock": "world",
  "life": 0.6, "priority": "major", "layers": [],
  "light_curve": {
    "color": [1, 0.45, 0.1], "peak": 10, "height": 0.5,
    "rise": 0.02, "hold": 0.08, "falloff": 0.5, "radius": [1, 3]
  }
}
```

RGB is linear. The three durations are nonnegative seconds on the instance
clock. Height defaults to zero. Both radii must be positive. All values
must be finite. A curve runs once and stops when its instance ends.
Legacy light layers keep their original path.

Enable the curve path in game initialization. Configure each tier the game
can run, including adapter fallbacks.

```rust
for tier in [Preset::High, Preset::Medium, Preset::Mobile] {
    let mut settings = tier.effect_lights();
    settings.enabled = true;
    settings.intensity_scale = 0.8;
    cx.render.set_effect_light_settings(tier, settings);
}
```

For a code-driven hit call
`cx.vfx.effect_light(id, Priority::Major, point, age_seconds, curve)`
in each presentation frame. Use a unique stable u64 per hit and a
`LightCurve` with the same fields as the JSON. Standalone VFX users set
`set_effect_light_settings` and `set_effect_light_view` before update.

High, Medium and Mobile admit 16, four and two winners by default when
enabled. Tune `budget` and `area_per_tile` independently. The latter sums
projected bounding rectangle coverage in each tile of a 4 by 4 grid.
Defaults allow four, two and one full overlaps per tile respectively.
Priority weights of 1, 2, 4 and 8 multiply current intensity and visible
area. A steady winner gets a 5% advantage. Nearby overflow of similar hue
can contribute up to one extra winner's worth of light. Gains ramp over
four frames. Steady lights survive one missed frame before fading, so
retirement can temporarily exceed the admission budget. All samples still
compete with lamps under the renderer's final point light limit.

## Arena highlights

All controls start disabled. To opt in, set `RenderSetup::highlights` to
`Highlights::for_preset(preset)` and use `PostInput::Linear`. The preset pins
the metered contribution to zero stops before manual EV compensation. Leave
automatic exposure disabled for a fixed arena to avoid the metering pass.
With metering enabled, call `scene.set_arena_ev(-0.25, 0.25)` each frame in
an area that allows half a stop of variation. Scene clearing restores the
setup bounds. A nonzero shoulder replaces the display curve with one RGB
scale based on the peak channel. Strength 1 starts the rolloff at 0.6.
Reduced tiers cannot recover colour already clipped in an 8-bit scene buffer.

With linear bloom enabled, write the bloom weight in opaque material output
alpha. Zero excludes a surface and one gives the full highlight. The resolved
alpha includes coverage and any earlier transparent blending. Queue target
lines and transparent warnings at `OVERLAY_QUEUE` or higher to draw them
after extraction. UI already draws after grading. Mobile skips bloom.

For recipe effects, call
`vfx.set_overlap(Some((Overlap::for_preset(preset), projection * view)))`
with the current camera before the effects update. Nearby projected anchors
reduce ambient and minor RGB, including on Mobile. The same gain applies to
secondary colours, death bursts and flipbook accents. Alpha stays unchanged.
Major and critical recipes,
telegraphs and overlay layers keep their tint. The radius is in normalized
device coordinates. It estimates coverage from centers, so tune it to the
typical effect size in the shot. Pass `None` to restore all tints.
