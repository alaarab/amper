use super::*;
use crate::Hasher64;

#[derive(Clone, Copy, Debug, Default, PartialEq)]
struct Move(i8);

impl Wire for Move {
    const SCHEMA: u64 = 0x4d6f_7665;
    fn write(&self, w: &mut BitWriter<'_>, _: &WireCx) -> Result<(), Full> {
        w.write_signed(self.0.into(), 8)
    }
    fn read(r: &mut BitReader<'_>, _: &WireCx) -> Result<Self, Bad> {
        Ok(Self(r.read_signed(8)? as i8))
    }
}

/// Two walkers on a line. A seeded drift makes the seed matter; a bug flag breaks
/// determinism from a chosen tick on.
struct Walk {
    tick: Tick,
    x: [i64; 4],
    drift: i64,
    break_at: Option<Tick>,
}

impl Rules for Walk {
    type Config = (u8, Option<Tick>);
    type Input = Move;
    type Event = Tick;
    fn new(&(seats, break_at): &Self::Config, seed: u64) -> Self {
        assert!(seats as usize <= 4);
        Self {
            tick: 0,
            x: [0; 4],
            drift: (seed % 7) as i64,
            break_at,
        }
    }
    fn step(&mut self, inputs: &[Move], events: &mut Vec<Tick>) {
        for (x, input) in self.x.iter_mut().zip(inputs) {
            *x += i64::from(input.0) + self.drift;
        }
        if self.break_at.is_some_and(|tick| self.tick >= tick) {
            self.x[0] += 1;
        }
        self.tick += 1;
        if self.tick.is_multiple_of(100) {
            events.push(self.tick);
        }
    }
    fn tick(&self) -> Tick {
        self.tick
    }
    fn hash(&self) -> u64 {
        let mut h = Hasher64::new();
        h.u64(u64::from(self.tick));
        for x in self.x {
            h.u64(x as u64);
        }
        h.finish()
    }
}

/// Seat 0 holds each move for 90 ticks; seat 1 alternates every tick for the first 30 ticks.
fn script(tick: Tick) -> [Move; 2] {
    let held = Move(((tick / 90) % 3) as i8 - 1);
    let busy = if tick < 30 {
        Move(if tick.is_multiple_of(2) { 3 } else { -3 })
    } else {
        Move(0)
    };
    [held, busy]
}

fn record(ticks: Tick, hash_every: Tick) -> (Replay, Walk) {
    let config = (2, None);
    let mut world = Walk::new(&config, 11);
    let mut recorder = Recorder::new(Header::new(5, 11, 2, vec![2]), hash_every);
    for tick in 0..ticks {
        let inputs = script(tick);
        world.step(&inputs, &mut Vec::new());
        recorder.record(&world, &inputs).unwrap();
    }
    (recorder.finish(world.hash()), world)
}

#[test]
fn a_replay_round_trips_and_plays_to_the_recorded_state() {
    let (replay, recorded) = record(600, 60);
    let bytes = replay.to_bytes();
    let read = Replay::from_bytes(&bytes).unwrap();
    assert_eq!(read, replay);
    assert_eq!(read.hashes.len(), 10);
    assert_eq!(read.header.config, [2]);

    let config = (2, None);
    let mut player = Player::<Walk>::new(&read, &config).unwrap();
    assert_eq!(player.play_to_end().unwrap(), 600);
    assert_eq!(player.world().x, recorded.x);
    assert_eq!(player.world().hash(), recorded.hash());
    assert!(!player.step().unwrap(), "no steps past the end");
}

#[test]
fn changed_seats_follow_exact_wire_bits_including_signed_zero() {
    #[derive(Clone, Copy, Default, PartialEq)]
    struct Axis(f32);
    impl Wire for Axis {
        const SCHEMA: u64 = 1;
        fn write(&self, w: &mut BitWriter<'_>, _: &WireCx) -> Result<(), Full> {
            w.write_bits(self.0.to_bits().into(), 32)
        }
        fn read(r: &mut BitReader<'_>, _: &WireCx) -> Result<Self, Bad> {
            Ok(Self(f32::from_bits(r.read_bits(32)? as u32)))
        }
    }

    let mut recorder = Recorder::new(Header::new(0, 0, 2, vec![]), 0);
    let script = [[-0., 0.], [0., 1.], [0., f32::NAN], [0., f32::NAN]];
    for pair in script {
        recorder.push(&pair.map(Axis), None).unwrap();
    }
    let replay = recorder.finish(0);
    // Three runs, each with one byte of run length, two flags and either
    // one or two 32-bit values. Equal NaN payloads extend the last run.
    assert_eq!(replay.input_bytes(), 6 + 10 + 6);
    let mut inputs = replay.inputs::<Axis>().unwrap();
    for pair in script {
        let read = inputs.next_step().unwrap().unwrap();
        for (actual, expected) in read.iter().zip(pair) {
            assert_eq!(actual.0.to_bits(), expected.to_bits());
        }
    }
}

#[test]
fn held_inputs_cost_nothing_per_tick() {
    // 30 alternating ticks and a change of seat 0 every 90 ticks are the only stored steps:
    // the same stretch at ten times the length stores the same number of changes.
    let (short, _) = record(900, 0);
    let mut long_recorder = Recorder::new(Header::new(5, 11, 2, vec![2]), 0);
    for tick in 0..9_000 {
        let mut inputs = script(tick.min(899));
        if tick >= 900 {
            inputs[1] = Move(0);
        }
        long_recorder.push(&inputs, None).unwrap();
    }
    let long = long_recorder.finish(0);
    // Each change costs a run-length byte or two and a 2-byte step.
    assert!(short.input_bytes() < 40 * 3 + 16, "{}", short.input_bytes());
    assert!(
        long.input_bytes() <= short.input_bytes() + 2,
        "{} vs {}",
        long.input_bytes(),
        short.input_bytes()
    );
}

#[test]
fn the_player_reports_the_first_divergent_hashed_tick() {
    let (replay, _) = record(600, 1);
    let config = (2, Some(250));
    let mut player = Player::<Walk>::new(&replay, &config).unwrap();
    match player.play_to_end() {
        Err(ReplayError::Diverged { tick, .. }) => assert_eq!(tick, 251),
        other => panic!("expected a divergence, got {other:?}"),
    }

    // With a hash every 100 ticks the first checked tick after the bug is reported.
    let (sparse, _) = record(600, 100);
    let mut player = Player::<Walk>::new(&sparse, &config).unwrap();
    assert!(matches!(
        player.play_to_end(),
        Err(ReplayError::Diverged { tick: 300, .. })
    ));

    // Only the final hash: the end is still checked.
    let (last, _) = record(600, 0);
    let mut player = Player::<Walk>::new(&last, &config).unwrap();
    assert!(matches!(
        player.play_to_end(),
        Err(ReplayError::Diverged { tick: 600, .. })
    ));

    // Negative control: the same replay plays clean without the bug.
    let clean = (2, None);
    assert_eq!(
        Player::<Walk>::new(&last, &clean)
            .unwrap()
            .play_to_end()
            .unwrap(),
        600
    );
}

#[test]
fn empty_recordings_verify_the_initial_world() {
    let (mut replay, world) = record(0, 1);
    let config = (2, None);
    let mut player = Player::<Walk>::new(&replay, &config).unwrap();
    assert_eq!(player.play_to_end(), Ok(0));
    assert_eq!(player.world().hash(), world.hash());

    replay.final_hash ^= 1;
    assert_eq!(
        Player::<Walk>::new(&replay, &config).err(),
        Some(ReplayError::Diverged {
            tick: 0,
            expected: replay.final_hash,
            actual: world.hash(),
        })
    );
}

#[test]
fn a_different_seed_diverges() {
    let (mut replay, _) = record(120, 30);
    replay.header.seed = 12;
    let config = (2, None);
    assert!(matches!(
        Player::<Walk>::new(&replay, &config).unwrap().play_to_end(),
        Err(ReplayError::Diverged { tick: 30, .. })
    ));
}

#[test]
fn seeking_backward_replays_from_tick_zero() {
    let (replay, _) = record(400, 50);
    let config = (2, None);
    let mut player = Player::<Walk>::new(&replay, &config).unwrap();
    player.seek(320).unwrap();
    let at_320 = player.world().hash();
    player.seek(100).unwrap();
    assert_eq!(player.tick(), 100);
    assert_eq!(player.inputs(), script(99));
    player.seek(320).unwrap();
    assert_eq!(player.world().hash(), at_320);
    // Events from the steps of a seek are dropped; single steps collect them.
    assert!(player.events().is_empty());
    player.seek(399).unwrap();
    player.step().unwrap();
    assert_eq!(player.events(), &mut vec![400]);
}

#[test]
fn declared_hash_counts_cannot_reserve_memory_before_records_arrive() {
    let (mut replay, _) = record(0, 0);
    replay.ticks = Tick::MAX;
    let mut bytes = replay.to_bytes();
    // The empty input section follows the hash count.
    bytes.truncate(bytes.len() - 8);
    bytes.extend_from_slice(&(MAX_SECTION + 1).to_le_bytes());
    assert_eq!(
        Replay::from_bytes(&bytes),
        Err(ReplayError::Format("hash section too large"))
    );

    bytes.truncate(bytes.len() - 4);
    bytes.extend_from_slice(&200_000_000u32.to_le_bytes());
    assert_eq!(
        Replay::from_bytes(&bytes),
        Err(ReplayError::Format(if cfg!(target_pointer_width = "32") {
            "hash section too large"
        } else {
            "truncated"
        }))
    );
}

#[test]
fn readers_reject_other_inputs_formats_and_truncation() {
    let (replay, _) = record(200, 50);
    let bytes = replay.to_bytes();
    for len in [0, 7, 20, bytes.len() - 1] {
        assert!(
            Replay::from_bytes(&bytes[..len]).is_err(),
            "{len} of {} bytes",
            bytes.len()
        );
    }
    let mut trailing = bytes.clone();
    trailing.push(0);
    assert_eq!(
        Replay::from_bytes(&trailing),
        Err(ReplayError::Format("trailing bytes"))
    );
    let mut version = bytes.clone();
    version[8] = 9;
    assert_eq!(
        Replay::from_bytes(&version),
        Err(ReplayError::Format("unsupported version"))
    );
    let mut other = replay.clone();
    other.input_schema ^= 1;
    assert!(matches!(
        Player::<Walk>::new(&other, &(2, None)),
        Err(ReplayError::InputSchema { .. })
    ));
}

#[test]
fn the_recorder_needs_one_input_per_seat() {
    let mut recorder = Recorder::<Move>::new(Header::new(0, 0, 3, Vec::new()), 0);
    assert_eq!(
        recorder.push(&[Move(1)], None),
        Err(ReplayError::Seats {
            expected: 3,
            found: 1
        })
    );
    assert_eq!(recorder.ticks(), 0);
}

#[test]
fn the_input_cursor_yields_every_recorded_step_without_a_world() {
    let (replay, _) = record(300, 0);
    let mut inputs = replay.inputs::<Move>().unwrap();
    let mut steps = 0;
    while let Some(step) = inputs.next_step().unwrap() {
        assert_eq!(step, script(steps));
        steps += 1;
    }
    assert_eq!((steps, inputs.tick()), (300, 300));
    assert!(matches!(
        replay.inputs::<u8>(),
        Err(ReplayError::InputSchema { .. })
    ));
}
