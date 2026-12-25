# Play a startup intro

Enable the `intro` Cargo feature on `amper_client`, then opt in when
creating the window. The feature is off by default so the embedded atlas
and sound stay out of builds that do not use them. Without the feature,
requesting `Intro::Amperhall` logs a startup warning and runs as `Intro::None`.

```rust
use amper_client::app::{AppConfig, Intro};

let config = AppConfig { intro: Intro::Amperhall, ..AppConfig::default() };
```

The default is `Intro::None`. Add that field explicitly if you list every
field in an existing configuration. The window shell owns the animation.
Returning to the title screen or changing scenes cannot restart it.

| Seconds | Picture |
|---|---|
| 0–0.25 | Coal, then a warm glow and faint bronze outline |
| 0.25–0.85 | Heat climbs the four strokes and meets at the crown |
| 0.85 | The strike lights the apex, then the shoulders |
| 0.95–1.55 | The lettering settles and the rule extends |
| 1.55–2.15 | Embers have faded. A glint crosses the resting gate |
| 2.15–2.42 | Publisher artwork fades to coal |
| 2.42–2.60 | The backdrop clears to reveal the game |

The gate and lettering fit the short side inside the safe insets. The
backdrop stays opaque until the artwork is gone, so a title cannot overlap
the publisher name. If the game is still loading at 3.00 s, a rivet fades
in over 180 ms and pulses near the lower right of the safe area. When the
game is ready the rivet fades out over 200 ms before a 450 ms reveal.
The first UI frame counts as ready, including with staged renderer startup.

A key, mouse button, touch or controller button requests a skip. Once a
game frame is available, the artwork fades over 150 ms and then the backdrop
fades over 150 ms. The shell consumes the press. Native window
events queued during construction are handled when the event loop resumes.
The embedded stereo WAV plays on the UI bus with the saved UI and master gains.
Skipping fades it over 150 ms. A muted mixer or missing output is silent.

## Launch background

Generated web pages and iOS launch screens default to coal (`#120f0e`)
independently of `AppConfig::intro`. Use `--launch-background '#203040'`
with `amper export web` or `amper export ios` to change the initial sRGB
color. The option applies to generated files. A site copied with `--from`
keeps its own styling. Keep coal for a seamless transition into the intro.

## Platform behavior

Native builds other than Android present coal and lend the surface to a rendering thread during
game construction and renderer setup. The thread keeps presenting at 30 fps
during a long load. The first game acquisition takes back
the surface, pipeline and clock. The shell composites the remaining animation
over the game before presenting. If the intro loses its surface, the shell
keeps the animation clock and recreates the surface under the same retry
limit as a game frame.

Android keeps the surface on the event-loop thread so it can release the
window before suspension returns. It shows coal during synchronous setup,
then starts the animation and sound together.

In the browser the shell yields after presenting coal. The synchronous game
factory and initial renderer setup run while that still frame is on screen.
Animation starts as the frame loop takes over, so asynchronous asset requests
can progress during the reveal. Long synchronous work blocks browser input.
If browser audio is locked at the start, the mixer drops the sting to avoid a late hit.
For a custom page, set the page and canvas backgrounds to `#120f0e` in the
initial HTML and hide any loading overlay on the canvas's `intro` status event.

## Capture

Run the native capture example from the repository root. The positional
arguments are the output directory, width, height, frames per second and
time in seconds when the game is ready. Optionally append left, top, right
and bottom insets in physical pixels.

```sh
cargo run --locked -p amper_client --features intro,capture --example intro_capture -- frames 1920 1080 60 0
ffmpeg -framerate 60 -i frames/%05d.png -i frames/sting.ogg -c:v libx264 -pix_fmt yuv420p -c:a aac intro.mp4
```

Capture uses the live shader with a fixed clock and a coal stand-in for the
game. To review a late load on a landscape phone, use
`frames-phone 2532 1170 60 4 141 0 141 63`. Use a fresh directory per run.

## Record a windowed launch

Build the native client with the `intro` and `capture` features. Install FFmpeg with
H.264 and AAC support and choose a new output file in a writable directory.
To record the sample entry screen from the repository root, run

```sh
AMPER_RECORD_STARTUP=launch.mp4 AMPER_RECORD_STARTUP_SECONDS=6 \
  cargo run --locked -p amper_client --features intro,capture --example intro_capture -- --launch
```

For your own application set the same environment variables before starting
its executable. The duration defaults to six seconds. Allow enough time for
startup on the recording machine. The shell closes after the requested
number of frames even when the game is still loading.

Recording advances the intro and game in 1/60 s increments. The surface
owner copies each presented frame after the overlay and sends it to
`VideoPipe`. Slow readback can extend wall-clock time. The encoder starts
the sting at the first coal frame using the launch gains. It records the
embedded track, excluding subsequent mixer changes and gameplay audio.
The encoder temporarily places the audio beside the destination.

To see a delayed handoff with a real entry screen, set
`AMPER_RECORD_STARTUP_READY_AT=6` and `AMPER_RECORD_STARTUP_SECONDS=7.5`.
The intro stays over the running game until the later of the first game
frame and the requested time in seconds. This option only applies during
native recording with the intro enabled.

Keep the window size fixed during recording. The adapter must support
copying the window surface in RGBA8 or BGRA8 format. For a reproducible
loading interval independent of construction speed, use the offline
capture above.
