# Look bench

Run `cargo run -p amper_client --example look_bench` for a looping ten-second
fight. The camera, 40 actors, seed and 60 Hz clock stay fixed. For a comparison,
save the same nine images twice from the repository root.

```sh
cargo run -p amper_client --example look_bench -- --720p --frames --out .scratch/proof/before
cargo run -p amper_client --example look_bench -- --720p --on soft-fade --frames --out .scratch/proof/after
```

Each set covers one tick before, contact and half a second after hits at
2, 6 and 9 seconds. The largest lands at tick 360. Inspect the near left
column at tick 120 at full size. With `--off soft-fade` it discards pixels.
With `--on soft-fade` it blends the stone over the actor. This comparison
uses a convex column with back faces culled. Check transparent draw order
and depth effects before using blending on overlapping scenery.

- Use `--frames 1.5,2,6.5` to select seconds in [0, 10), rounded to ticks.
  PNG names include height and tick. The default directory is `.scratch/proof`.
- Use `--native` for the shot’s 1920 × 1080 master or `--720p` for
  1280 × 720 (default). These sizes apply to headless runs.
- Add `--timing` to render all 600 ticks and report the sum of timestamped
  GPU passes per tick, mean, nearest-rank p95 and worst tick. This excludes
  PNG encoding and uninstrumented work. Compare the same adapter and build.
- Use `--help` to list registered switches. All start off. Add a name in
  `main.rs` and read `features.on(name)` in scene setup to wire a new option.

On Linux with Lavapipe, run
`cargo test -p amper_client --example look_bench repeat_clip -- --ignored`
to compare the raw RGBA8 SHA-256 [clip digests](clips.md) across two fresh
clients without keeping a golden image.

### Foot and base shading

Time the pair with `--timing --interleave off,contact+short-ao,crevices`.
Compare the baseline with `--on contact`, `--on short-ao` and both together.
The bench uses a 0.36 world-unit radius, half the actor body depth.
Try `--on crevices` alone for a coarse static alternative. It bakes wall
and plinth proximity into 320 tile colours at startup, with no extra draw
or depth lookup. It cannot follow actors or shade part of a tile.

Set `setup.contacts = Some(ContactSettings::for_preset(setup.preset, 0.3))`
for a 30 cm base. Tune `length` and `radius` independently (zero disables
each), `gain` for AO and `cap` for the combined loss of lit colour.
High uses eight fixed AO taps, Medium four. The sun ray uses six steps.
The stronger effect wins and preserves at least 68% of existing colour on
High or 76% on Medium. This replaces ordinary screen AO and its bounce
history. Mobile, fallback and captured shadows retain their existing paths.
Only visible opaque depth can cast. Offscreen casters still need shadow maps.

For local lighting, compare the default shot with `--on lights`. This adds
one warm light per impact. Use `--on lights`,
`--on lights-16` and `--on lights-100` to submit one, 16 and 100 simultaneous
events at each contact. The extra events follow a seeded spread around
the main hit. Only the primary hit has critical priority. Sparse frame
captures warm up the previous ten ticks to include the lighting fades.
Add `--on shields` to both sides of a comparison to check the light on shield faces and trim.

## Compare GPU times under shared load

Run this for each resolution. Replace `--720p` with `--native` for 1080p.

```sh
cargo run -p amper_client --example look_bench -- --720p --timing --interleave off,1,16,100
```

One process keeps a separate warmed client per configuration so camera
history and fading lights never carry across cases. Round zero renders
ticks 0–59 in each configuration, in list order. Round one renders ticks
60–119 and so on through ten rounds. Each line reports the summed GPU
pass time and the number of local lights in the main view uniform (`used`).
`winners` and `retiring` count effect lights before the renderer's shared
limit. Tile rejections can include events merged into another light.

Each block reports wall time and the median of 60 GPU samples. The final
median and nearest-rank p95 summarize the ten block medians. For ten rounds
this p95 is the highest block median. Check host load and clocks alongside
these values. The opening block has no hits.

For other comparisons use registered feature names, for example
`--timing --interleave off,soft-fade`. Pass `--on shields` to include
shields in every case. The base retains non-light flags. Each case starts
with all light switches cleared. Use separate runs for PNG capture.

## Choose a game budget

Effect lights start off. In game initialization choose settings for each
tier, including any adapter fallback. These are the default winner counts
with the feature enabled. Lower the count to leave more room for lamps.

```rust
for (tier, count) in [(Preset::High, 16), (Preset::Medium, 4), (Preset::Mobile, 2)] {
    let mut settings = tier.effect_lights();
    settings.enabled = true;
    settings.budget = count;
    cx.render.set_effect_light_settings(tier, settings);
}
```

The budget limits new and continuing winners. Overlap in any screen tile
can reduce that number. Retirement fades may briefly exceed the budget,
up to the renderer’s hard local light limit shared with lamps. The default
limits are 32 on High, eight on Medium and four on Mobile. A host quality
override can lower the limit.

For highlight comparisons use `--on hits` as the baseline. Add one of
`--on pin`, `--on shoulder`, `--on selective` or `--on overlap`. Compare
`--on no-bloom` with and without overlap. The cores are yellow at 2 s,
cyan at 6 s, orange at 8 s and white at 9 s. Include all four with
`--frames 1.983333,2,2.5,5.983333,6,6.5,7.983333,8,8.5,8.983333,9,9.5`.
Use `--timing` so automatic exposure sees all intervening frames.

Use `--timing --interleave off,16,highlights,contact,combined` for the full comparison.
The highlights case enables hits, pin, shoulder, selective and overlap with
bloom left on. The contact case enables sun contacts and short AO together.
Use `contact-only` to time sun contacts alone, equivalent to `--on contact`.
Combined enables highlights, both contact effects and 16 light events.
Baked crevices remain off in all five cases.

## Earlier run on the GPU test host without contact

At revision `5a3aa462`, the ten round medians gave these median / p95
GPU times in milliseconds. Load is the host one-minute average at the
start and end on 20 logical CPUs. The runs shared the host with other jobs.

| Adapter and size | Off | 16 events | Highlights | Combined | Load |
| --- | ---: | ---: | ---: | ---: | ---: |
| RTX 3080 720p | 0.177 / 0.227 | 0.245 / 0.400 | 0.210 / 0.268 | 0.278 / 0.438 | 22.8 → 21.7 |
| RTX 3080 1080p | 0.292 / 0.307 | 0.443 / 0.595 | 0.340 / 0.356 | 0.490 / 0.644 | 13.1 → 12.5 |
| Lavapipe 720p | 47.99 / 72.20 | 63.92 / 78.78 | 55.97 / 62.38 | 75.43 / 100.99 | 14.6 → 21.8 |

At both RTX sizes the yellow, cyan and white core samples had the same
median RGB with and without the 16 lights in the highlights case. The
six-second hit kept its cyan halo over the warm floor. The bench uses
the same fire colour for rings and local lights, so enabling hits also
triples the light colour values. Use highlights versus combined to see
the effect of adding lights with the rest of the scene held fixed.

When effect lights are active, the forward pass checks the world-space
bounds of the selected lamps and effects together. Surfaces outside those
bounds skip local lighting. Inside, each light contributes only within its
radius. A large lamp or scattered hits can widen the bounds. Use the
per-frame `used` counts alongside GPU times when comparing arenas.

## One scene per point

`look_points` renders fourteen still scenes. Choose from `occlusion`, `edges`,
`shadows`, `room`, `gloss`, `mist`, `glow`, `gradient`, `texture`, `outline`, `foliage`,
`hair`, `cloth` and `drawn`. Each scene renders without a window and produces one PNG per preset.

```sh
cargo run --release -p amper_client --example look_points -- \
    --point outline --preset medium,mobile --out .scratch/before
cargo run --release -p amper_client --example look_points -- \
    --point outline --preset medium,mobile --on smooth-edges --out .scratch/after
```

- `--on` takes a list of `ssao`, `gtao`, `taa`, `contact`, `upscale`, `smooth-ao`,
  `smooth-edges`, `dither`, `round-shadows`, `sun-size`, `soft-cutouts`, `weave`, `stylised`
  and `ink`. Use `ink` together with `stylised`.
- `--size 2340x1080` sets the output size.
- `--timing 80` renders 80 frames and prints the adapter and the median GPU time of each pass.
  Check the adapter name. A machine with two cards may pick the other one.
- `--clip 90` writes numbered frames of a slow camera move, for edges that crawl.
- `--software` uses the software adapter.

Compare the pictures at full size, without scaling.
