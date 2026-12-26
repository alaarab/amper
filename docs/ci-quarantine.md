# CI test quarantine

Two tests are quarantined.

| Test | Why | Owner | Back in the required suite when |
| --- | --- | --- | --- |
| `amper_tools` `editor::script::tests::editor_reload` | Measures real elapsed reload time under 100 ms. Run with `-- --ignored editor_reload`. | scripting | Dedicated timing runner. |
| `amper_net` `transport::native::tests::initial_flood_at_rate_keeps_joins_fast` (`#[ignore]`) | It bounds join latency (1 s) and flood rate (1,000 Initials per second) by the wall clock. On a host building something else the joins were reported to take longer in about one run in four (the GPU test host at load 30, 29 Nov 2026, #87). `initial_flood_from_spoofed_sources_leaves_joins_open` proves the admission property without a clock and stays required. | engine lead | CI has a runner that runs one job at a time. Until then, run it by hand on an idle host before a release that touches `crates/amper_net/src/transport`. |

```sh
scripts/with-sccache cargo test -p amper_net --features server,client-native -- --ignored initial_flood_at_rate
```

## Tests and the wall clock

`ci/test-clock.sh` runs in `scripts/precheck`. It fails on a sleep or a clock read in test
code that does not state one of its reasons: a hang guard, a poll backoff, an epoch, tokio's paused clock, or
real time. Real time is only for `#[ignore]`d tests, which are listed below:

| Test | What it measures | When to run it |
| --- | --- | --- |
| `amper_net` `transport::native::tests::initial_flood_at_rate_keeps_joins_fast` | Join latency and flood rate, quarantined above. | By hand on an idle host. |
| `amper_render` `warm_start` | High renderer same-device rebuild on Metal with no pipeline cache file. Reports WGSL, shader module and pipeline timings. | Run `cargo test --release --locked -p amper_render --test warm_start -- --ignored --nocapture` five times per build, alternating builds. |
| `amper_render` `warm_start::menu_warm_up` | Warm-up of 36 game materials behind a menu, one configuration a process. | On an idle host with `cargo test --release --locked -p amper_render --test warm_start menu_warm_up -- --ignored --nocapture`, once with `AMPER_PIPELINE_THREADS=1` and once without, and once with `AMPER_UNUSED_VARIANTS=left-out`. Set `MESA_SHADER_CACHE_DISABLE=true` and `__GL_SHADER_DISK_CACHE=0` for a cold start. |
| `amper_render` `prep_cpu` | Prep and Finish CPU time for 300 draws and 5,000 instances at 1080p High. | Run `cargo test --release --locked -p amper_render --test prep_cpu -- --ignored --nocapture` five times per build, alternating builds. |
| `amper_render` `world_cull_cpu` | Prep CPU time for static worlds of 1,000, 8,000 and 50,000 meshes, seen from outside, from street level and whole. | On an idle host with `cargo test --release --locked -p amper_render --test world_cull_cpu -- --ignored --nocapture`, alternating builds, before changing world culling. |
| `amper_2d` `tilemap::tests::dense_ten_thousand_square` | CPU time to prepare visible quads and memory on a fully occupied map. | Run by hand with `--ignored --nocapture` before changing tile culling. |
| `amper_audio` `tests::reused_decoders_decode_a_corpus_exactly_as_kira` | Decode cost on a real corpus named by `AMPER_AUDIO_CORPUS`; it asserts sample equality, and prints the times. | By hand, with a corpus. |
| `amper_client` `headless::tests::a_world_costs_less_per_frame_than_the_same_meshes_as_scene_instances` | Per-frame CPU prep and submit time for 8,000 meshes submitted as scene instances and as one static world; it prints both and asserts nothing about the clock. | By hand, in release, on an idle host, before a change to instance batching. |
| `amper_tools` `editor::anim::tests::preview_frame_budget` | Preview frame time and steady-state GPU allocation growth where available. | By hand on an idle GPU host before changing the animation preview. |
| `amper_render` `screen_effects::decal_frame_time` | Frame time with 4 and 64 decal candidates, including readback. | On an idle GPU with `cargo test -p amper_render --test screen_effects decal_frame_time -- --ignored --nocapture`. |
| `amper_render` `scatter::scatter_100k` | Frame time for 100,000 instances and the size of their GPU buffer. | On an idle GPU with `cargo test -p amper_render --test scatter -- --include-ignored --nocapture`. |
| `amper_render` `scene_pixels::pbr_lobes_frame_time` | Rotating highlights and wax with GPU readback. | On an idle GPU with `cargo test -p amper_render --test scene_pixels pbr_lobes_frame_time -- --ignored --nocapture`. |
| `amper_tools` `editor::viewport::tests::rendered_reload_and_budget` | Model reload pixels, frame time and GPU memory across presets. | By hand on a GPU host before changing the standalone viewport. |
| `amper_koob` `moments::cost` | Time of a tick, a save and a restore with up to 4,096 objects. | On an idle host with `cargo test --release --locked -p amper_koob --test moments cost -- --ignored --nocapture`. |
| `amper_ui` `text::rich::tests::chat_frame_budget` | Cold shaping time and cached scrolling time for 2,000 chat lines. | By hand on an idle host with `cargo test -p amper_ui chat_frame_budget -- --ignored --nocapture`. |

Use this list for tests that fail and then pass on the same commit. Record the
exact test, links to both attempts, an owner, and the condition for restoring
it to the required suite. Run a quarantined test separately with one retry
and keep its result visible without making it a required check.
| `amper_audio` `fx::tests::stereo_budget` | One second of 48 kHz stereo through all 13 inserts. | On an idle host with `cargo test --release -p amper_audio stereo_budget -- --ignored --nocapture`. |
