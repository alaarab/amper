# Play a startup intro

Opt in when creating the window.

```rust
use amper_client::app::{AppConfig, Intro};

let config = AppConfig { intro: Intro::Amperhall, ..AppConfig::default() };
```

The default is `Intro::None`. Add that field explicitly if you list every
field in an existing configuration. The window shell owns the animation.
Returning to the title screen or changing scenes cannot restart it.

| Seconds | Picture |
|---|---|
| 0–0.25 | Coal, then a warm glow from 0.10 |
| 0.25–0.85 | The gate fills from the base to the arch |
| 0.85 | The sound hits as light crosses the gate |
| 0.95–1.60 | The lettering settles and the rule extends |
| 1.60–2.15 | A glint and rising embers |
| 2.15–2.60 | Fade into the first game frames |

The gate and lettering fit the short side inside the safe insets. If the game
is still loading when the exit starts, the gate fades to coal. Coal keeps the
screen still without looping the animation or repeating the hit. The game
fades in over 450 ms when it can present. Treat the first UI frame as visible,
including when using staged renderer startup.

A key, mouse button, touch or controller button requests a 250 ms transition
when a game frame is available. The shell consumes the press. Native window
events queued during construction are handled when the event loop resumes.
The native sting plays on the UI bus with the saved UI and master gains.
Skipping fades it over 150 ms. A muted mixer or missing output is silent.

## Platform behavior

Native builds present coal and lend the surface to a rendering thread during
game construction and renderer setup. The first game acquisition takes back
the surface, pipeline and clock. The shell composites the remaining animation
over the game before presenting.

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
cargo run --locked -p amper_client --features capture --example intro_capture -- frames 1920 1080 60 0
ffmpeg -framerate 60 -i frames/%05d.png -i frames/sting.wav -c:v libx264 -pix_fmt yuv420p -c:a aac intro.mp4
```

Capture uses the live shader with a fixed clock and a coal stand-in for the
game. To review a late load on a landscape phone, use
`frames-phone 2532 1170 60 4 141 0 141 63`. Use a fresh directory per run.
