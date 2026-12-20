//! Record ten minutes of a two-seat game, store it, and play it back unpaced.
//! Run with `cargo run --release -p amper_core --example replay`.

use amper_core::{
    Hasher64, Rng, Rules, Tick, Vec2,
    replay::{Header, Player, Recorder, Replay, ReplayError},
    wire::{Bad, BitReader, BitWriter, Full, Wire, WireCx},
};
use std::time::Instant;

/// A seat's stick direction, one of nine.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
struct Stick(u8);

impl Wire for Stick {
    const SCHEMA: u64 = 0x5374_6963_6b01;
    fn write(&self, w: &mut BitWriter<'_>, _: &WireCx) -> Result<(), Full> {
        w.write_bits(self.0.into(), 4)
    }
    fn read(r: &mut BitReader<'_>, _: &WireCx) -> Result<Self, Bad> {
        Ok(Self(r.read_bits(4)? as u8))
    }
}

/// Two runners pick up points that respawn where the seed says.
struct Chase {
    tick: Tick,
    runners: [Vec2; 2],
    points: [u32; 2],
    target: Vec2,
    spawn: Rng,
}

impl Rules for Chase {
    type Config = f32;
    type Input = Stick;
    type Event = usize;

    fn new(&arena: &f32, seed: u64) -> Self {
        let mut spawn = Rng::new(seed, 1);
        let target = Vec2::new(spawn.next_f32() * arena, spawn.next_f32() * arena);
        Self {
            tick: 0,
            runners: [Vec2::ZERO, Vec2::new(arena, arena)],
            points: [0; 2],
            target,
            spawn,
        }
    }

    fn step(&mut self, inputs: &[Stick], events: &mut Vec<usize>) {
        for (seat, (runner, stick)) in self.runners.iter_mut().zip(inputs).enumerate() {
            let x = f32::from(stick.0 % 3) - 1.0;
            let y = f32::from(stick.0 / 3) - 1.0;
            *runner = *runner + Vec2::new(x, y) * 0.1;
            if (*runner - self.target).length_sq() < 0.25 {
                self.points[seat] += 1;
                events.push(seat);
                self.target = Vec2::new(self.spawn.next_f32() * 20.0, self.spawn.next_f32() * 20.0);
            }
        }
        self.tick += 1;
    }

    fn tick(&self) -> Tick {
        self.tick
    }

    fn hash(&self) -> u64 {
        let mut h = Hasher64::new();
        h.u64(u64::from(self.tick));
        for runner in self.runners {
            h.f32(runner.x).f32(runner.y);
        }
        h.u64(u64::from(self.points[0]))
            .u64(u64::from(self.points[1]));
        h.finish()
    }
}

/// Steers toward the target, changing direction a few times a second.
fn steer(world: &Chase, seat: usize) -> Stick {
    let to = world.target - world.runners[seat];
    let axis = |v: f32| {
        if v > 0.3 {
            2
        } else if v < -0.3 {
            0
        } else {
            1
        }
    };
    Stick(axis(to.x) + 3 * axis(to.y))
}

#[allow(clippy::disallowed_methods)] // Timing belongs to this example, outside the rules.
fn main() -> Result<(), ReplayError> {
    let arena = 20.0_f32;
    let seed = 7;
    let header = Header::new(1, seed, 2, arena.to_le_bytes().to_vec());
    let mut recorder = Recorder::new(header, 60);
    let mut world = Chase::new(&arena, seed);
    let mut events = Vec::new();
    for _ in 0..10 * 60 * 60 {
        let inputs = [steer(&world, 0), steer(&world, 1)];
        world.step(&inputs, &mut events);
        recorder.record(&world, &inputs)?;
    }
    let bytes = recorder.finish(world.hash()).to_bytes();
    println!(
        "recorded {} ticks, {} events: {} bytes, score {:?}",
        world.tick,
        events.len(),
        bytes.len(),
        world.points
    );

    let replay = Replay::from_bytes(&bytes)?;
    let arena = f32::from_le_bytes(replay.header.config[..4].try_into().expect("arena"));
    let started = Instant::now();
    let mut player = Player::<Chase>::new(&replay, &arena)?;
    let ticks = player.play_to_end()?;
    let wall = started.elapsed().as_secs_f64();
    println!(
        "played {ticks} ticks ({:.0} s of game time) in {:.1} ms, every hash matched, score {:?}",
        f64::from(ticks) / 60.0,
        wall * 1000.0,
        player.world().points
    );

    // The same inputs from another seed: the first checked hash already differs.
    let mut other = replay.clone();
    other.header.seed += 1;
    match Player::<Chase>::new(&other, &arena)?.play_to_end() {
        Err(error) => println!("with seed {}: {error}", other.header.seed),
        Ok(_) => println!("with seed {}: no divergence", other.header.seed),
    }
    Ok(())
}
