# The frame

The client owns one loop. A game plugs into it by implementing the `Game` trait; it never sees the window, the event
loop, the swapchain or the browser's request-animation-frame callback. This chapter describes the hooks and the order
the shell calls them, based on `crates/amper_client/src/app.rs`.

## Starting the loop

```rust,ignore
pub fn run<G: Game>(
    config: AppConfig,
    make: impl FnOnce(&mut InitCx<'_>) -> Result<G, Error> + 'static,
) {
    crate::shell::run(config, make);
}
```

`AppConfig` carries the title, the `data` and `assets` roots, a settings key, an optional Steam app id and canvas
id, an optional clock and the capacities reserved at startup. The constructor receives an `InitCx` after the window
and GPU exist. It loads content, registers models and screens, sets up actions and returns the game value.

### Show a menu while desktop shaders compile

Call `cx.menu_first()` in the constructor to show your own menu on desktop Vulkan,
D3D12 and Metal, and on iOS. The choice belongs to this launch. Existing `AppConfig` literals
stay valid and games that skip the call keep the startup placeholder. Android, GL,
headless runs and [browser startup](browser.md#pack-material-startup) keep their usual behavior.

The first successful presentation draws the clear color, the diagnostic triangle
if enabled, and both `WorldUi` and `Ui`. Workers then prepare scene pipelines side by side,
up to four threads on Vulkan and Metal and eight on D3D12. They leave two cores to the menu
and audio. Set `AMPER_PIPELINE_THREADS` to choose the number. On Apple systems they run with the
priority of work the player waits for.
The window thread submits warm-up draws in batches between menu frames. Input, simulation,
audio and asset loading work immediately. Put the menu in `Game::ui` and gate
gameplay in `simulate` if the world should stay paused. In `present`, check both
pipeline and asset readiness before entering play.

```rust,ignore
fn present(&mut self, cx: &mut PresentCx<'_>) {
    if !cx.render.pipelines_warm() || cx.assets.model(self.arena).is_none() {
        return;
    }
    self.draw_arena(cx);
}
```

A game with many materials names the models of its first scene, and that scene opens without
the others:

```rust,ignore
cx.render.warm_first(&[self.hero, self.floor]);
```

Their materials and the stock ones are ready when `pipelines_warm` turns true. The rest is
built on other threads while the scene is on screen, with half the threads as long as nothing
waits for it. Do not draw another model before it is ready. Ask on the loading screen, every
frame, with everything the match can show:

```rust,ignore
let (ready, total) = cx.render.prepare_models(cx.assets, self.match_models());
let (effects, all) = cx.render.prepare_pipelines(self.match_effects());
self.start = ready == total && effects == all;
```

What you ask for is built next, before everything else. `Vfx::recipe_models` lists the models
of an effect. A frame that draws a model too early is still complete: it waits for the
pipelines and says so in the log. `amper:pipelines-ready` in the start-up log marks the end.

With Vulkan, D3D12 or Metal, except on Android, after a menu-first start, a change of the graphics
preset works the same way and also takes the models you last asked for with the first ones.
On Android, on OpenGL and without a menu-first start, the picture stands still until all
materials are ready. In a browser, a model is missing until its own are, and `pipelines_warm`
stays true. There, offer the preset on a loading screen or in a menu without a scene.

Before Warm, `present`, animation, `after_anim`, VFX updates and `ui` still run.
The renderer skips scene encoding, scene targets, VFX overlays, scene profiling
and capture masks. UI cannot sample a scene target yet. Submit the whole
scene again on the first warm frame. The last submission of each target waits for
that frame. Before the first scene, your game
may see a new model revision in its asset state before it is resident on the GPU.

The shell preserves static world edits and replays current asset uploads.
Before the next game callback it attempts each deferred model prewarm once.
A missing, incomplete, released or failed model can remain nonresident.
Check the assets your game needs separately.

During menu-first startup, `cx.settings.display` is the pending display.
The renderer uses the startup profile until the first scene presents.
Display and quality edits, including those in the constructor, are visible
to the game immediately. The shell folds window and presentation requests
into the same value when each callback returns. For example, `ui` sees
the window mode requested by `present` in the same frame.

The last value wins. Game Keep remembers that value and Revert restores
the last Keep, or the startup value before the first Keep. There is no
countdown yet. A Warm frame that fails to acquire an image leaves the
pending value intact. Direct saves still write immediately.

When the first scene presents, the shell submits the final change once.
It never replays the earlier requests. The normal display path fits the
current outputs and handles quality failures. A kept change is confirmed
and an unkept change starts the normal trial. A quality change can pause
the next frame while the renderer rebuilds. See [Video](video-options.md)
for the controls and save behavior.

On native startup without a menu, the window keeps processing events while
the GPU finishes its warm-up draws. A submission that stalls for more than
120 seconds ends startup with an error.

With menu-first startup, one deadline runs from stage A until the first scene presents. Only drawable
time counts. Hiding, minimizing, occluding or suspending the window pauses both
limits. The shell allows 120 seconds without progress. On FXC and iOS, completed
initial pipelines and submitted warm-up batches reset that interval.

The hard limit is 240 drawable seconds from stage A. Cold FXC startup on the
RTX 3080 took 16.6 seconds in the release check. Two full 120-second budgets
leave room for slower devices. They include the wait
for presentation, even if repeated resizes or failed acquisitions prevent a
Warm frame from reaching the screen. Neither Warm nor a new display request
starts another deadline. On expiry the shell reports `renderer startup timed out`
with the current stage to `shell_failed` and exits the event loop. After the
first scene presents, display changes follow the default path.

The startup deadline covers the engine’s own waits, but a device that stops
completing work can still block inside the graphics driver during resize or
exit, just as on the default path.

On Windows, macOS and Linux the audio device opens on a thread of its own from the
start of the shell, while the window and the graphics device are made. The constructor
gets an `audio` with its output running, as before. On a computer without a sound
device it gets one too, and sound begins once there is a device. The same happens
after the last device was unplugged: Amper looks for one while frames run, holds
loops and music meanwhile and skips new one-shots. `Audio::has_output` tells
whether a device plays.

Native timings run from shell initialization to presentation bookkeeping.
`amper:first-present` excludes the placeholder. On the default path it also
measures the first scene. Menu-first adds `amper:first-scene` for the first
presentation with scene drawing enabled, and `amper:pipelines-ready` once the
last material behind that scene is built. These three carry `pipelines=`, the
number built by then. `amper:window` is the moment the window shows, `amper:intro-surface`
the first surface image for the intro and `amper:audio` the moment sound output is enabled, which does not wait
for the device. `amper:audio-plays` is the first frame that finds the device playing. In the `practice` example,
set `AMPER_FIRST_FRAME_PROBE=1` to show the test panel and
`AMPER_PRACTICE_MENU_FIRST=1` to opt in. Unset the latter for the baseline.

These are five-launch medians in seconds for debug `practice` with the panel
enabled, High preset, Intel Iris Xe, Vulkan (Mesa 26.3.1) and a 1280×720 Weston
display. Each cold launch used fresh engine and Mesa cache directories. Its
warm launch reused them. Other builds and tests ran on the shared host during
measurement. The markers do not measure when pixels become visible.

| Cache | Menu-first | First UI | First scene |
| --- | --- | ---: | ---: |
| Cold | Off | 19.323 | 19.323 |
| Cold | On | 1.358 | 20.711 |
| Warm | Off | 4.048 | 4.048 |
| Warm | On | 0.875 | 3.262 |

For frame time, set `AMPER_FRAME_STATS=SECONDS` or `DELAY+SECONDS`. Counting from
the first present, the shell ignores frames for `DELAY` seconds, records the
interval before each presented frame for `SECONDS`, then prints one line:
`amper:frame-stats <ms> p50=<ms> p99=<ms> max=<ms> n=<intervals>`. The
percentiles are nearest-rank. Unset, it costs one cached check per frame.
`ci/game-perf.sh` uses it with `2+10` (see the CI guide in `docs/ci.md`).

## The hooks

Here are the frame and lifecycle hooks. The full trait also has methods for
debugging, agents, settings migration, cursor locking and close requests.
Run `cargo doc -p amper_client --no-deps --open` and open `app::Game` for the list.

```rust,ignore
pub trait Game: 'static {
    fn simulate(&mut self, cx: &mut SimCx<'_>);
    fn present(&mut self, cx: &mut PresentCx<'_>);
    fn pose_hooks(&mut self) -> Option<&mut dyn PoseHooks> {
        None
    }
    fn after_anim(&mut self, _cx: &mut AfterAnimCx<'_>) {}
    fn ui(&mut self, cx: &mut UiCx<'_>);
    fn shell_event(&mut self, _ev: &ShellEvent, _cx: &mut ShellCx<'_>) {}
    fn shell_failed(&mut self, _error: &Error) {}
    fn suspended(&mut self, _cx: &mut ShellCx<'_>) {}
    fn resumed(&mut self, _cx: &mut ShellCx<'_>) {}
}
```

`simulate`, `present` and `ui` are required. The other hooks shown here have defaults. `shell_failed` is called when the
shell stops on an unrecoverable error such as a lost graphics device; nothing more is drawn after that. It is called once.
iOS does not let an app exit, so there the shell shows an alert with the error over the last picture.

## Suspend and resume

The host suspends the app when Android destroys the window surface, iOS resigns active, or a browser page
enters the back/forward cache. A browser tab becoming hidden keeps its session and uses the web visibility path.
On suspend, the shell stops the frame loop, drops the
frame's surface texture, releases the surface itself on native, silences audio and pauses the frame clock, then
calls `Game::suspended`. No frame runs while the app is in the background.

`Game::suspended` is where a game pauses its network session and saves:

```rust
fn suspended(&mut self, _cx: &mut ShellCx<'_>) {
    self.session.pause();
    self.save_progress();
}
```

On resume the shell makes a surface for the window the platform gives back (a new window on Android, the same one
elsewhere), configures it, restores audio and the clock, then calls `Game::resumed`. The device, pipelines, assets
and the game value itself are never rebuilt, so a game sees the state it saved in `suspended`. Redundant background
or foreground events do nothing: each hook runs once per transition.

The first real-time frame after a resume has zero delta. Time spent in the background and in
`Game::resumed` is excluded. Fixed and scripted clocks keep their own schedules. Audio is silenced through `Audio::set_suspended`, which leaves the
game's own mute setting and the bus sliders as they were.

## The order of a frame

The runtime's `frame` function runs these phases in order:

1. **Platform and clock.** Platform callbacks are polled, the frame clock begins and advances every timeline by its
   scale.
2. **Assets.** Finished asset loads are delivered and animation models are synced. Asset polling belongs to the
   runtime, not to the game.
3. **Input.** Gamepads are polled, input is sampled, the cursor is projected through the previous frame's camera, and
   key and button edges are latched for the next tick. If a platform overlay is open, the latched input is consumed
   and a neutral frame is published instead.
4. **`simulate`.** The game advances its simulation. In a networked game this is where `MatchLink` polls snapshots,
   reconciles the predicted seat, predicts, sends inputs and advances interpolation.
5. **`present`.** The game builds this frame's presentation state: rig roots and animation parameters, effects,
   sounds, camera target and scene instances.
6. **Animation.** `pose_hooks` is borrowed, the animation rigs are updated, blended, inertialized, warped, IK-solved
   and foot-locked, and the final poses, sockets and animation events are published.
7. **`after_anim`.** The game sees the final poses and events. This is where a hit is dispatched on the sampled
   strike frame, a release cue is placed on a moving socket, or a predicted projectile is launched.
8. **Camera, VFX and audio.** The camera updates, VFX resolves its anchors against the final sockets, and spatial
   audio updates. Then `ui` runs, UI layout and composition follow, and the frame is rendered and presented.
9. **End of frame.** Traces record their row, the scene is cleared, and the timelines end the frame.

Two details matter for a game:

- **Assets finish loading between frames.** `simulate` and `present` never see a half-loaded asset. `PresentCx`
  can request a model or start a reserved one, but `Assets::poll` is ignored while presenting and logs a warning.
- **Animation happens after `present`.** A game that only submits scene instances does not care. A game that
  attaches an effect to a hand, or plays a sound on a foot contact, uses `after_anim`, where the final pose exists.

## The contexts

Each hook gets a context with only the fields that phase may touch. The contexts are ordinary structs of borrowed
fields, so the borrow checker keeps mutable render setup out of presentation and the scene out of simulation.
Both `SimCx` and `PresentCx` expose read-only startup status through `cx.render`.

| Context | When | What it exposes |
| --- | --- | --- |
| `InitCx` | Once, after the window and device exist | Assets, animation, VFX, audio, UI, input, the render setup, settings, the platform and cursor images. |
| `SimCx` | Every frame, phase 4 | `FrameTime`, input, the platform (read-only), startup render status and the previous frame's trace row when tracing is enabled. |
| `PresentCx` | Every frame, phase 5 | `FrameTime`, physical window size, render status, assets, animation, VFX, cues, impact feedback, reduced motion, audio, camera, the scene, static worlds, timelines, world UI, read-only input, shell requests and `render_target` for off-screen views. |
| `AfterAnimCx` | Every frame, phase 7 | `FrameTime`, the animation events and a read-only `Sockets`, and mutable VFX, audio, timelines and camera. |
| `UiCx` | Every frame, phase 8 | `FrameTime`, the UI runtime, render status, input, settings, display status, the platform, audio, shell requests and binding warnings. |
| `ShellCx` | On a shell event | Settings, live display status and the requests sent back to the shell. |

The fields are not just documentation. `PresentCx` has no `Settings`, so a presenter cannot change a setting while
drawing; `UiCx` has no `Scene`, so a screen cannot submit a mesh; `SimCx` has no mutable animation or renderer.
Simulation does see frame time, so a fixed-rate game must accumulate it explicitly. A wrapper game that wants to forward a context can use
`SimCx::reborrow`, `UiCx::reborrow` and `ShellCx::reborrow`; a test that calls `shell_event` itself uses
`ShellCx::detached`.

## What belongs where

**Simulation state goes in `simulate`.** Advance the world, consume the tick's input edges, run bots, poll the
network and reconcile. The hook runs once per frame, not once per tick: a game with a 60 Hz rules world and a
144 Hz display steps zero, one or several ticks by reading the tick latch. Amper's `TickLatch` carries press and
release edges to exactly one simulation tick.

**Presentation is rebuilt in `present`.** Scene instances are cleared at the end of every frame, so `present`
submits them again. The same is true for point lights and camera matrices. Animation parameters, VFX spawns and
sounds are stateful; a presenter sets them from the current match view rather than recomputing them from scratch.

**Final-pose work goes in `after_anim`.** The context carries `&[AnimEvent]` and a `&dyn Sockets`, and mutable VFX,
audio and camera. Contact dispatch, socket-attached effects and footstep sounds belong here.

**Screens and settings go in `ui`.** This hook runs after the camera update, so a screen can project a world
position through the current view. A game clears the previous frame's events with `Ui::clear_actions`, feeds
pointer and key events with `Ui::input`, and reads the resulting named actions from `Ui::actions()` in the same
hook. Changes to settings are persisted when the game asks the shell to save them.

**Shell events are rare and separate.** `ShellEvent` covers focus and overlay changes, a close request, visibility,
a display settings change and the surface status. A game uses it to pause on focus loss, release input when the
Steam overlay opens, or stop at the end of a capture.

## Read input on a local tick

Keep a time accumulator on the game, initially `0.0_f32`. Cache the
[action IDs](controllers.md#bind-a-key) in the constructor. In `simulate`,
consume one snapshot per tick and use that snapshot for all players and actions.

```rust,ignore
const DT: f32 = 1.0 / 60.0;
self.remaining += cx.time.dt;
while self.remaining >= DT {
    self.remaining -= DT;
    let tick = cx.input.tick_latch().consume();
    let jump = tick.get(self.jump).pressed != 0;
    let left = tick.state().held(self.left);
    self.step(jump, left);
}
```

A short tap can have both a press and a release even though the key is up
at the tick. A second tick in the same frame sees the hold without the
press. Leave the latch alone on a frame with no tick. The
[local games](local-games.md) cap catch-up at a quarter second after a stall.
When using `MatchLink`, read the input it passes to your sampling callback.
Consuming the latch first would take its edges.

## Fixed and real time

`FrameTime` has both a logical and a real component:

```rust,ignore
pub struct FrameTime {
    pub index: u64,
    pub now: f64,
    pub dt: f32,
    pub real_dt: f32,
    pub fixed: bool,
}
```

`now` and `dt` are the presentation clock; `real_dt` is the wall-clock step. A game that replays a recorded match
can give `AppConfig` a fixed or scripted clock. For a headless benchmark, set
`HeadlessConfig::step_seconds` or `scripted_steps`. Then animation, VFX and camera advance on
the replay's ticks and a scripted run produces the same frames every time. The frame trace records the real redraw
time next to the logical time, so a slow machine is visible in the report rather than hidden by the fixed clock.

## Headless runs use the same frame

`Headless` builds the same runtime with no window and calls the same hooks. It is used by tests, golden renders and
the capture tools. That is why a screenshot taken with `lit_scene --screenshot` matches the window, and why a
scenario script can drive a real game without a desktop. When a bug only appears in a capture, the path through
the frame is usually the same one the player takes.

Use `RenderSetup::set_capture_class` to tag models, then read the mask with
`Headless::screenshot_mask`. The mask uses the internal scene resolution.
Model classes and effect coverage both follow `Scene::viewport_clip`.
Debug views skip the mask pass, so `screenshot_mask` returns `Ok(None)` for those frames.

### Time a headless frame

`HeadlessConfig::step_seconds` advances the game clock. To measure elapsed
time, start a wall clock before `client.try_step()?`. With `Gpu::Any`, call
`client.wait_gpu()?` before stopping the timer. This includes completion
of submitted work and prevents frames from overlapping. Check
`client.frame_stats().draws` outside the timer. With `Gpu::None`, skip the
wait and expect zero draws. Use ordinary steps to include UI layout.
[Fast-forward](replays.md#fast-forward-a-client-test) skips it.

See [Play four local games](local-games.md#measure-frame-time) for paired runs.
For a window, use `AMPER_FRAME_STATS` as described above to measure intervals
between presentations, including display pacing.

## Impact timing

In `present`, use `amper_client::core::{PresentationLayer, TimelineId, HitStop}`.
For a three-frame freeze at 60 Hz, request
`cx.timelines.hold_layer(PresentationLayer::Animation, HitStop { seconds: 0.05, scale: 0.0 })`.
Repeat for `Vfx` or `Simulation` as needed. Use scale 0.25 for quarter speed.
Each request returns false for invalid parameters or exhausted hit-stop limits.
To slow one rig, use `cx.timelines.hold(TimelineId::Rig(rig), stop)`.
The clock keeps its history until the rig is removed and leaves world time unchanged.

Animation and VFX ages consume their layer automatically. The slowest local or
layer hold wins during overlap. VFX release cleanup still uses real time.
For displayed simulation motion, advance a presentation copy with
`cx.timelines.layer_dt(PresentationLayer::Simulation, TimelineId::World)`
after requesting holds. Keep authoritative steps on the original simulation clock.
UI and camera clocks remain independent.

## Image

Start with a scene that moves from a dim room into daylight. Keep middle grey near 18%,
limit the automatic correction to three stops either way, and bias the result a quarter
stop darker. Set this on the render setup before constructing the renderer.

```rust,ignore
use amper_render::{AutoExposure, BloomSettings, RenderSetup, Tonemapper};

let mut setup = RenderSetup::default();
setup.post.tonemapper = Tonemapper::AgX;
setup.post.auto_exposure = Some(AutoExposure {
    min_ev: -3.0,
    max_ev: 3.0,
    speed: 2.0,
});
setup.post.exposure_ev = -0.25;
setup.post.bloom = Some(BloomSettings {
    intensity: 0.12,
    ..Default::default()
});
```

The meter samples a 16×16 grid before bloom. It targets the geometric mean luminance,
starts at the first reading and closes about 63% of the remaining EV gap every half
second at speed 2. Zero speed freezes the first reading from the game scene.
Pipeline and effect warm-up draws leave the meter, camera history and
last frame statistics alone. Manual compensation comes
after the automatic limits. Preview targets use manual exposure only.

| Preset | Meter when enabled | Color path |
| --- | --- | --- |
| High | WebGPU compute | HDR, bloom, vignette and exposure, LUT, tone curve |
| Medium | WebGPU compute or WebGL2 mip average | 8-bit scene, exposure, tone curve, LDR hook |
| Mobile | Off | 8-bit scene, tone curve, LDR hook |

WebGL2 maps High to Medium. Reduced presets keep the original LDR hook input until
a curve or meter is enabled. Their clipped highlights cannot be recovered.
`Tonemapper::Legacy` leaves the original output alone. Try `Aces` for a steeper
highlight roll-off or `AgX` for more neutral bright colors. A grade that already
maps highlights for display should use Legacy.

Bloom now redistributes light. Intensity is the fraction of the scene replaced by
the blur, clamped to 0–1. Scatter blends progressively wider levels. The old
threshold now controls the upsample radius (1.68 gives the standard radius).
Use `BloomSettings::default().with_radius(1.25)` to set it directly in the range
0.5–2.0. This affects chains with at least two levels. Dim pixels also contribute.
Clamp still limits outliers. Quarter resolution and fewer iterations
save texture memory. Existing bloom users should compare their intensity settings.

### Author and reload a grade

Export a 1024×32 chart and open it as raw RGB data in a grading tool. Disable
automatic color management, resizing and dithering. Each blue slice is 32 pixels
wide, red increases to the right and green increases down the image.

```rust,ignore
use amper_render::GradeLut;
GradeLut::write_neutral_png(32, std::fs::File::create("neutral.png")?)?;
```

The chart represents the shader's LogC coordinates. To make a neutral linear
output, start with the inverse transform on each channel
`(10^((x - 0.386036) / 0.244161) - 0.047996) / 5.555556`. Apply the look and
export the transform as a unit-domain 3D `.cube` with linear RGB output, red
varying fastest. For a tool that only exports images, sample the graded strip
at column `blue * edge + red`, row `green`, looping over blue, then green, then
red. Write `LUT_3D_SIZE 32` followed by one RGB triple per line. Use floating
point output to preserve values above one. Supported edges are 2 through 32.

```rust,ignore
use amper_assets::CubeLoader;
use amper_client_core::DataRoot;

let mut grade = CubeLoader::new(DataRoot::new("assets").path("dusk.cube"), &mut assets);
// After the normal assets.poll call, while loading the scene
if let Some(result) = grade.poll(&mut assets) {
    setup.post.lut = Some(result?);
    // Construct the renderer with this setup once the grade is ready.
}

// On subsequent frames, after assets.poll, with the High renderer active
if let Some(result) = grade.poll(&mut assets) {
    match result.and_then(|lut| {
        renderer.update_grade_lut(gpu.queue, &lut)?;
        setup.post.lut = Some(lut);
        Ok(())
    }) {
        Ok(()) => {}
        Err(error) => eprintln!("Keeping previous grade. {error}"),
    }
}
```

Native builds with the assets `dev` feature reread the file when its modification
time changes. Keep the edge fixed during live edits. Changing it requires creating
a renderer with the new strip. Browser builds load the file once.

## Shadows

Every preset starts with PCSS and screen-space contact shadows off. High
uses two cascades and fixed four-tap PCF. To opt in on High, start with
these values in the scene constructor and profile on your target hardware.

```rust,ignore
use amper_client::render::{Preset, ShadowSettings};

let mut high = ShadowSettings::for_preset(Preset::High);
high.sun_radius = 0.055;
high.contact_length = 0.24; // metres
cx.render.set_shadow_settings(Preset::High, high);
```

Cascade count and blending are independent of those effects. For four
cascades, add these lines before the call to `set_shadow_settings`. Each
caster can cost up to four shadow draws. The 2048-wide atlas holds four
512-texel square tiles.

```rust,ignore
high.count = 4;
high.distance = 48.0;
high.split = 0.5;
high.blend = 0.12;
```

With a near plane close to zero, the four slices end at about 6, 12, 24 and
48 metres. The renderer overlaps adjacent slices and blends across the outer
12% of each split sphere. It snaps the light projection to whole texels as
the camera moves. Set `blend` to zero for a hard transition. A fixed
`world_box` uses one tile and disables distance fading.

A box suits a camera that stands far away or looks down on a level. When the
level is larger than the picture, let the map follow the view inside the box:

```rust,ignore
high.world_box = Some([Vec3::new(-2.0, -10.0, -2.0), Vec3::new(62.0, 14.0, 47.0)]);
high.world_box_in_view = true;
```

The map then covers only the part of the box the camera sees, so shadows get
finer as the camera moves in. Each tile leaves room towards the sun for large
casters such as roofs. This margin shrinks with the fitted area, down to 12 m,
so small boxes keep enough depth precision for shadows close to the ground.

Give casters a `MaterialPhase::Shadow` pass using `shadow_vertex`. In the
receiving fragment shader, multiply the direct sun term by
`shadow_visibility(v.world)` as in the `lit_scene` example. With soft filtering
and a positive `sun_radius`, WebGPU searches for blockers. The farther they
are from the receiver, the wider the filter. `sun_radius` is the tangent of
the angular radius.
Set it to zero for fixed four-tap PCF, also used for soft shadows on WebGL2.

Four taps leave the squares of the shadow map visible as lumps along the edge of a shadow,
most of all under small units. Set `round_edges` to weigh the map evenly. It works on every
preset, with nine lookups for soft shadows and four for hard ones. The edge gets a little
wider. A positive `sun_radius` keeps its own filter.

```rust,ignore
for preset in [Preset::High, Preset::Medium, Preset::Mobile] {
    let mut shadows = setup.shadow_settings(preset);
    shadows.round_edges = true;
    setup.set_shadow_settings(preset, shadows);
}
```

Inspect individual tiles with `shadow-map-0` through `shadow-map-3`.

The 24 cm contact ray in the example sees only opaque surfaces in the
current view. It darkens opaque colour before transparencies and shares
the half-resolution ambient occlusion target when available. Contacts are
independent of the atlas filter.
Set `contact_length` to zero to disable them.
WebGL2 and Mobile always skip contacts. The window's quality override also
disables contacts and blocker search when soft shadows are off or the
shadow width is below 2048.
Read `Renderer::shadow_settings()` for the effective values.

## Ambient occlusion and diffuse bounce

For a wall meeting a floor, start with a search radius of 55 cm. Place a red
panel on the wall and enable the bounce to pick up a red tint on the floor.

```rust,ignore
use amper_client::render::{Ao, RenderSetup, SsaoNormals, SsaoSettings};

let mut setup = RenderSetup::default();
setup.post.ao = Ao::Gtao;
setup.post.ssgi = true;
setup.ssao_normals = SsaoNormals::DepthMedium;
setup.post.ssao = Some(SsaoSettings {
    radius: 0.55,
    samples: 8,
    ..Default::default()
});
```

To keep corners equally dark at every quality level, use
`SsaoNormals::PrepassOnHigh`. High keeps its geometry normals, and Medium and
Low take theirs from depth, where the default setting turns `Ao::Ssao` off. Mobile
has no ambient occlusion.

All presets inherit the scene by default. A quality override selects both
the algorithm and the bounce flag together. The default algorithm is
`Ao::Ssao` and the default `post.ssao` is `None`, so scenes that never
requested occlusion still skip it. GTAO uses default tuning if omitted.
Set `display.quality.ao` to `Some(Ao::Off)` to disable occlusion, or
`Some(Ao::Gtao)` and `display.quality.ssgi = true` to force both effects.
Contact shadows remain independent. WebGL2 falls back to SSAO, Mobile
skips both effects, and SSGI runs only with GTAO on WebGPU.

GTAO searches two rotating slices at half resolution. It reprojects the
previous result, rejects depth mismatches and filters a 3×3 neighbourhood
during bilateral upsampling. The optional bounce gathers opaque colour
from the same samples. It uses the receiver’s clamped opaque colour as a
proxy for diffuse reflectance, so surfaces in deep shadow can receive too
little bounce. Off-screen surfaces cannot contribute. Fast-moving
objects can leave brief trails because reprojection uses camera motion.

Eight samples leave a woven pattern on units and floors. Set `smooth_ao` to average it out
with a filter that stays on one surface. It works for both algorithms and costs nothing on
frames without occlusion. It also clears the ragged fringe that contact shading leaves
beside thin objects.

```rust,ignore
setup.post.smooth_ao = true;
```

### GPU cost at 1920 × 1080

Apple M4 (10 GPU cores), Metal, High with 4× MSAA, depth-derived normals,
eight samples, full-screen folded mesh. Each entry is the median GPU
timestamp duration in milliseconds over 30 frames after 10 warmups.
These measurements predate the receiver colour lookup and contact history fix.

| Mode | Opaque | Estimate | Composite |
| --- | ---: | ---: | ---: |
| SSAO | 0.166 | 1.269 | 1.788 |
| GTAO | 0.194 | 0.877 | 2.022 |
| GTAO with SSGI | 0.197 | 0.910 | 2.049 |

The three pass medians add up to about 0.06 ms extra for SSGI in this run.
The opaque pass includes the extra colour resolve. History copies between
passes fall outside the timestamp pairs. At this size SSGI adds a 15.8 MiB
HDR texture. Run the ignored `corner_gpu_cost` test in `screen_effects`
with `--ignored --nocapture` on a timestamp-capable device to compare locally.

## Fog and particles

Both effects start off. In the constructor, set up a low bank of mist and a few rising
wisps. This example assumes a camera looking down the negative Z axis, with tall props
between the camera and the sun. Give the props a shadow pass, for example with
`primitives::lit_material_shadowed`. A gap between two props lets the sun cut a bright
stripe through the bank.

```rust,ignore
use amper_client::{
    app::InitCx,
    glam::Vec3,
    render::{FogSettings, FogShape, FogVolume, Lighting},
    vfx::{Anchor, ParticleBlend, ParticleSettings, ParticleShape, ParticleStyle,
          RecipeDesc, SpawnParams, VolumeParticles},
};

fn atmosphere(cx: &mut InitCx<'_>) -> Result<(), amper_client::Error> {
    cx.render.set_lighting(&Lighting::default()
        .sun_toward(Vec3::new(0.1, 0.32, -1.0)));
    cx.render.fog = Some(FogSettings {
        density: 0.025,
        distance: 45.0,
        volumes: vec![FogVolume {
            center: Vec3::new(0.0, 0.5, -5.0),
            shape: FogShape::Box { half_extents: Vec3::new(5.0, 1.5, 3.0) },
            density: 0.09,
            falloff: 0.8,
            noise: 0.7,
            frequency: 2.0,
        }],
        ..Default::default()
    });

    cx.vfx.set_particle_settings(ParticleSettings {
        lit: true,
        sprite_normal: true,
        soft_distance: 0.4,
    });
    let smoke = cx.vfx.define_recipe("mist", RecipeDesc::ambient(VolumeParticles {
        style: ParticleStyle {
            shape: ParticleShape::Dust,
            blend: ParticleBlend::Alpha,
            color: Some([0.7, 0.75, 0.8, 0.35]),
            ..Default::default()
        },
        half_extents: Vec3::new(1.1, 0.8, 0.5),
        velocity: Vec3::Y * 0.35,
        size: [0.8, 1.6],
        ..Default::default()
    }))?;
    cx.vfx.spawn(smoke, Anchor::Point(Vec3::new(-1.0, 0.7, -3.0)),
                 &SpawnParams::default());
    Ok(())
}
```

On WebGPU, the High renderer uses 8-pixel tiles and 64 depth slices. The grid
integrates light from the shadowed sun and the scene's point lights before transparencies, bloom, exposure and tonemapping. Keep `distance` near the
farthest visible prop for finer slices. `height_falloff` controls how quickly density
decreases above `base_height`. The first eight local boxes or spheres add density.
Fog blends the same cascade tiles as surfaces. Each tile uses one comparison sample
per froxel, even when surfaces use PCSS. Screen-space contacts affect surfaces only.
Set `history_weight` to zero to inspect a single frame without jitter or accumulation.

WebGL2 and the reduced renderer presets (including Low and Mobile in the client)
integrate height fog analytically. Their shafts sample visible sky
toward an on-screen sun, so frame the sun in a perspective view and leave gaps open to
the cleared depth buffer. These paths skip local volumes and point-light scattering.

Particle settings affect built-in bursts, streams and volumes simulated on the CPU.
Particles simulated on the GPU ignore lighting and soft intersection fades. Flat sprites use
a single normal. Turning on `sprite_normal` curves it over the sprite so a nearby point
light catches one edge. The preset limits how many point lights contribute. With the
settings above, smoke fades out over the last 40 cm before an opaque surface. Set
`soft_distance` to zero to disable the fade independently of lighting.

## Baking diffuse light for a static room

Baking is optional. With `Scene::baked_gi` set to its default `None`, the stock
material uses its ordinary lighting. A bake adds diffuse sky, emission and
reflections to that lighting. Keep direct point and sun lighting in the frame.
Avoid counting the same sky again in an ambient term.

For a small example, export a white, nonmetallic four-metre square floor as
`floor.glb`, centred on the origin, with two triangles facing +Y and no UV1.
Save this editor document beside it as `room.json`.

```json
{
  "room": {
    "transform": {"translation":[0,1.1,0], "rotation":[0,0,0,1], "scale":[4,2,4]},
    "components": {
      "probes": {"spacing":{"kind":"field","value":{"Number":0.5}}},
      "sky": {
        "r":{"kind":"field","value":{"Number":0.2}},
        "g":{"kind":"field","value":{"Number":0.3}},
        "b":{"kind":"field","value":{"Number":0.4}}
      }
    }
  },
  "floor": {
    "transform": {"translation":[0,0,0], "rotation":[0,0,0,1], "scale":[1,1,1]},
    "components": {"mesh":{
      "path":{"kind":"field","value":{"Text":"floor.glb"}},
      "static":{"kind":"field","value":{"Bool":true}}
    }}
  },
  "lamp": {
    "transform": {"translation":[0,2,0], "rotation":[0,0,0,1], "scale":[1,1,1]},
    "components": {"point":{
      "radius":{"kind":"field","value":{"Number":6}},
      "r":{"kind":"field","value":{"Number":4}},
      "g":{"kind":"field","value":{"Number":2}},
      "b":{"kind":"field","value":{"Number":1}}
    }}
  }
}
```

```sh
amper bake room.json --quality draft
amper bake room.json --quality final --bounces 1 --out room-final.agi
```

The first command writes `room.agi`. Both commands trace 405 probes on a
9 × 5 × 9 grid. On a Core i7-12700K with four Rayon threads in a debug build,
the draft took 3 ms (16 rays per sample, 16 × 16 atlas, 10,875 bytes).
Final took 19 ms (128 rays, 64 × 64 atlas, 26,236 bytes). These are single
runs including import and writing the file. Larger worlds cost more per ray.
Draft and one bounce are the defaults. Zero bounces sees the sky and emitters
directly. Each additional bounce, up to eight, includes another diffuse reflection.

Each probe volume uses its translation as centre and absolute scale as full
axis-aligned dimensions in metres. Rotation is ignored. The grid rounds out
to whole cells. Sampling stops at the authored bounds and the first containing
entity in ID order wins. Colours are linear RGB. Point RGB includes intensity. Attenuation matches the runtime
point light and reaches zero at its radius in metres. A `sun` component takes the same RGB fields and shines along
local −Z. Static GLB or APAK geometry is opaque and two-sided for tracing.
The baker uses material base colour, metallic and emissive factors, including
emissive strength. It does not sample material textures.

Decode once and prepare a fresh model per static placement before registration.
Use the same source model, entity ID and transform as the bake.

```rust,ignore
use amper_assets::bake::BakedGi;
use amper_render::{Look, ModelId};
use glam::Affine3A;
use std::sync::Arc;

let gi = Arc::new(BakedGi::decode(include_bytes!("room.agi"))?);
let mut floor = amper_assets::import(include_bytes!("floor.glb"), None,
    |_| Err("expected embedded resources".into()))?;
gi.layout().prepare_static("floor", &mut floor)?;
let floor_id = ModelId(42);
setup.register_model(floor_id, floor);
scene.baked_gi = Some(gi);

// Submit each frame after scene.clear().
scene.lightmapped_mesh(floor_id, Affine3A::IDENTITY, &Look::default());
scene.mesh(moving_id, moving_transform, &Look::default());
```

The scene retains the bake across clears. Set it to `None` on leaving the room.
Rigid and skinned draws interpolate eight L1 probes on the CPU at the mesh
origin or first joint and evaluate the coefficients per vertex. The stock
shader consumes the result on WebGPU and WebGL2. Custom materials can add
`baked_diffuse(v)` to their diffuse lighting. Use `lightmapped_mesh` for baked
placements, including when the rest of the level uses cached static worlds.

UV1 must be non-overlapping within each primitive and in the unit square.
Without it the loader splits triangle corners and packs one chart per triangle.
Author UV1 for dense geometry. The RGBM atlas stores values up to 16 and
never exceeds 1024 × 1024 (4 MiB). The grid budget is 262,144 probes at
24 bytes each on disk. Rebake after editing geometry, UVs, materials, static
transforms, volumes or lights. The asset carries a format version but does
not detect stale inputs.

## Measuring a model upload

On Linux, build the same example at each revision with
`cargo build --release -p amper_client --example load_peak`. Pass the two
executables and an output directory to `scripts/load-peak.sh`. Each run
loads the same generated pack on software Vulkan in a fresh process.
Compare the peak and final resident memory of the empty scene, the 8 MiB
per-frame budget and a single upload. Driver allocations count too.

Amper releases CPU mesh and texture data after upload unless the model
needs to keep it. An allocator may hold freed pages for reuse. To measure
that effect separately on glibc, set `AMPER_LOAD_TRIM=1` for the script.
This changes allocator settings for the comparison only.
