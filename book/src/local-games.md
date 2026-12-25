# Play four local games

Run one command at a time from the checkout after [setup](getting-started.md).
Each game opens its own window. Press **R** at any time to restart.

```sh
cargo run -p amper_client --example ice_mail
cargo run -p amper_client --example luna_port
cargo run -p amper_client --example tidal_dash
cargo run -p amper_client --example three_high
```

- **Ice Mail** · Tap an arrow to slide until the edge or a snow block stops you.
  Pick up the three gold parcels along the way and stop on the mint pad in
  twelve slides. A blocked direction costs nothing.
- **Luna Port** · Press Space to launch. Steer with Left and Right. Hold Up
  to burn fuel and slow your descent. Land with both feet on the mint strip
  at 1 m/s or less. Try starting your burn about three seconds into the fall.
- **Tidal Dash** · Press Space to start. Tap Left or Right to change lanes.
  Each gate checks your lane as it reaches the boat. Collect at least eight
  pearls in twelve gates. Three reef hits sink you.
- **Three High** · Pick a column with Left or Right and drop a mint ball
  with Space. The computer plays coral blocks. Connect three horizontally,
  vertically or diagonally. A full board without a line is a draw.

## Follow one move

Start in `crates/amper_client/examples/ice_mail.rs`. The board, slide rule,
drawing code and a winning route are in the same file. Change `LIMIT` from 12 to 10,
then to 9. Run the test below after each change. The winning route takes
ten slides, so the second change should fail the delivery assertion.
Restore the original limit when done.

The four games share `field/mod.rs`. Its `Round` implements Amper's `Game`.
The small `Play` trait belongs to the examples. Each game supplies a fresh
state through `Default`, a tick, a score and a drawing function.

1. The constructor loads [actions](controllers.md#bind-a-key) from
   `field/actions.json` and declares the [HUD slots](ui.md#binding-values)
   before loading `field/hud.json`. The font, screen and bindings are embedded.
2. `simulate` [consumes input at 60 Hz](the-frame.md#read-input-on-a-local-tick).
   Ice Mail reads presses for a single turn. Luna Port reads holds for thrust.
   Returning a result freezes the game until the next restart.
3. `present` sets an orthographic camera and submits coloured boxes and
   spheres using [stock materials](your-first-scene.md#a-material).
   `ui` updates the score and the instruction or result.

## Replay a round without a display

```sh
cargo test -p amper_client --example ice_mail --example luna_port --example tidal_dash --example three_high
```

These tests use `Headless` with `Gpu::None`. Each game's `DEMO` lists
zero-based frame numbers, buttons and hold lengths. In `field/replay.rs`,
set the action's `held` flag on the first frame and clear it on the release
frame. It stays down between changes. Group changes for one frame in one
`ScriptFrame`. A second `set_frame` for the same index replaces the first
action list. Luna Port launches and steers on the same frame.

Scripted actions bypass physical bindings. To check a binding, send a physical
key before stepping the client. For example, the restart test presses and
releases R before the next frame.

```rust,ignore
use amper_client::{input::keyboard::KeyCode, ui::KeyStroke};

client.key(&KeyStroke::text(KeyCode::KeyR, "r", true));
client.key(&KeyStroke::text(KeyCode::KeyR, "r", false));
client.try_step()?;
```

To save the 90th frame as a PNG, use a native adapter.
Software Vulkan also works.

```sh
cargo run -p amper_client --example ice_mail -- --screenshot ice.png
```

## Measure frame time

```sh
for game in ice_mail luna_port tidal_dash three_high; do
    cargo run --locked -p amper_client --example "$game" -- --bench
done
```

The benchmark replays the same opening twice at 960 × 540 with a 60 Hz
logical clock. Each run skips 24 warm-up frames and measures the next 180
with a wall clock. It reports nearest-rank percentiles in milliseconds.

- **No device** runs the regular callbacks, scene submission and UI layout.
- **Render + wait** requests the Mobile preset, draws offscreen and waits
  for completion each frame. **Wait alone** times the blocking call within
  that interval. Work can already be running when the wait begins.

Both runs exclude startup, PNG readback and display pacing. For a shipping
estimate use `--release` and measure on the target device. See
[The frame](the-frame.md#time-a-headless-frame) for window measurements.
