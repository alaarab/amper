# Replays and fast-forward

A game built on `Rules` gives the same bits for the same configuration,
seed and inputs. `amper_core::replay` stores exactly that: a header, every
seat's input for every tick, and state hashes along the way. Playing a replay
needs no clock, no window and no GPU, so a test that only needs the outcome of
a match can run it as fast as the CPU allows.

## Record a match

The input type must implement `Wire`, `PartialEq` and `Default`. Build a
`Header` with the game's own fingerprint (for example its protocol schema),
the seed, the seat count and the game's encoding of its `Rules::Config`.
Then record each step right after it runs:

```rust
use amper_core::replay::{Header, Recorder};

let header = Header::new(GAME_SCHEMA, seed, 2, config_bytes);
let mut recorder = Recorder::new(header, 60); // a state hash every 60 ticks
let mut world = MyRules::new(&config, seed);
let mut events = Vec::new();
while !world.finished() {
    let inputs = [bot_a.input(&world), bot_b.input(&world)];
    world.step(&inputs, &mut events);
    recorder.record(&world, &inputs)?;
}
let bytes = recorder.finish(world.hash()).to_bytes();
```

`Recorder::push(inputs, hash)` does the same when the caller computes the
hash itself. A hash interval of zero keeps only the final hash.

A tick on which no seat changed its input costs nothing: the replay stores
only the ticks that change, each after a run length. It compares the exact
wire bits and their lengths, so a change between positive and negative zero
survives playback when the input preserves the sign bit. A one-minute duel in
which each seat changes input a few times a second stores a few kilobytes.

### Record a server match

`ServerMatch::set_replay_writer(writer, every)` journals each step as a
`ReplayStep`: the pre-step tick, the inputs the world stepped with and the
hash after every `every` steps. The match must start from `R::new` at tick
zero with the header's seed and configuration. Drain the consumer on the
writer's thread:

```rust
let (writer, mut steps) = rtrb::RingBuffer::new(4096);
server_match.set_replay_writer(writer, 60);
// on the writer thread
while let Ok(step) = steps.pop() {
    step.record(&mut recorder)?;
}
// once the match ends
let replay = recorder.finish(server_match.world().hash());
```

`ReplayStep::record` refuses a step out of order. A full queue truncates the
journal as `set_journal` does: check `journal_truncated_at` before keeping
the replay.

## Play it back

```rust
use amper_core::replay::{Player, Replay};

let replay = Replay::from_bytes(&bytes)?;
let config = MyConfig::decode(&replay.header.config)?;
let mut player = Player::<MyRules>::new(&replay, &config)?;
player.seek(1_800)?;            // the world at 30 s
let ticks = player.play_to_end()?;
assert_eq!(player.world().winner(), expected);
```

The player rebuilds the world with `Rules::new` and steps it with the
recorded inputs. After each step that has a recorded hash, and after the
last step, it compares the world's hash. For an empty recording the player
checks the initial world against the final hash at construction.
The first mismatch is an error,
`ReplayError::Diverged { tick, expected, actual }`. With a hash every N ticks
the reported tick is the first checked tick after the change in behavior;
record with a hash every tick to name the exact step. Seeking backward
plays again from tick zero.

`Player::new` rejects a replay whose inputs were encoded by another input
type (`Wire::SCHEMA`). The header's own schema is for the game to compare
with its rules version before it plays. The reader checks that the declared
hash table fits the platform and grows it as complete records arrive.

A game that feeds recorded inputs to its own authority, for example to show
a replay through the client, reads them without a world through
`Replay::inputs`:

```rust
let mut inputs = replay.inputs::<MyInput>()?;
while let Some(step) = inputs.next_step()? {
    authority.queue(step);
}
```

## Fast-forward a client test

A test that drives the client headlessly does not need a picture to check
the outcome of a match. `Headless` never waits for wall time: its clock is
scripted, and with `Gpu::None` there is no device. `Headless::fast_forward(n)`
also skips the work after the game's `present` hook, as a minimized window
does: posing, VFX, `after_anim`, UI layout and rendering. The game's
`simulate` and `present` still run every frame on the scripted clock.

```rust
let mut run = Headless::new(HeadlessConfig::default(), make_game)?;
while !run.game().match_over() {
    run.fast_forward(60)?;
}
```

A game that sleeps or polls wall time in its own code, for example while it
waits for assets, is still paced by that code.

For a server match in the test, step it on virtual time. `MemServer` and its
`MemTransport` links deliver on the clock the test passes to
`MemServer::advance_to`, and `ServerMatch::advance(server, now)` steps every
tick due by `now`. Advancing `now` by one tick per loop runs the match as fast
as the CPU allows; nothing sleeps.

## Film a replay with sound

A replay renders offline at a fixed step: nothing ties rendering to real
time, so on a fast machine it runs faster than real time. See
[Replay clips](clips.md) for the clip request and the tone example.

1. Create the headless client or `Capture` with
   `HeadlessConfig { offline_audio: true, .. }`. The game's mixer then renders
   into an offline 48 kHz backend instead of a device.
2. After each frame, mix that frame's share of samples. With `Capture`, call
   `frame_audio(&mut samples)` after every `push_frame`. With `Headless`, ask
   the clip recorder: `render_audio` into a buffer of
   `recorder.audio_due()` samples after each `push`.
3. Pass the samples to `clip::Recorder::push_audio`. When the clip finishes,
   FFmpeg muxes them as an AAC track.

Frame `i` covers samples `floor(i * 48000 / fps)` to
`floor((i + 1) * 48000 / fps)`, so the track is exactly as long as the video,
and a sound starts on the frame whose step played it.
