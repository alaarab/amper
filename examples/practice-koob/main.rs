//! Amper's practice game with the movement rules in Koob. The rest of it, the network, the
//! prediction and the drawing, is the same source as amper_client's example.
//!
//! `--check` compares these rules with the ones in Rust.
#![allow(clippy::disallowed_methods, reason = "an example that reads its rules")]
#[allow(dead_code, reason = "its own `main` runs the rules in Rust")]
#[path = "../../crates/amper_client/examples/practice/main.rs"]
mod practice;

use amper_koob::{Engine, Quick, Script};
use practice::rules::{Checkpoint, Command, Moves};
use std::sync::{LazyLock, Mutex};

/// The fields of a `Checkpoint` and a `Command`, in the order that the rules have.
type Actor = [i64; 7];
type Order = [i64; 5];
type Step = Quick<(Actor, Order), Actor>;

/// The code, and its `step`. The predicting client and the authority share them.
static RULES: LazyLock<Mutex<(Script, Step)>> = LazyLock::new(|| {
    let load = || {
        let script = amper_koob::code!("rules").script(Engine::default())?;
        let step = script.quick("step")?;
        Ok::<_, amper_koob::Error>((script, step))
    };
    Mutex::new(load().unwrap_or_else(|e| panic!("{e}")))
});

fn step(actor: Checkpoint, command: Command) -> Checkpoint {
    let held = command.held;
    let from = [
        actor.x.into(),
        actor.z.into(),
        actor.aim_x.into(),
        actor.aim_z.into(),
        actor.dash.into(),
        actor.dash_x.into(),
        actor.dash_z.into(),
    ];
    let order = [
        held.move_x.into(),
        held.move_z.into(),
        held.aim_x.into(),
        held.aim_z.into(),
        command.press.into(),
    ];
    let result = RULES.lock().unwrap().1.call((from, order));
    match result {
        Ok([x, z, aim_x, aim_z, dash, dash_x, dash_z]) => Checkpoint {
            x: x as i16,
            z: z as i16,
            aim_x: aim_x as i16,
            aim_z: aim_z as i16,
            dash: dash as u8,
            dash_x: dash_x as i8,
            dash_z: dash_z as i8,
        },
        Err(e) => {
            // The actor waits where it is until the rules are right again.
            log::error!("{e}");
            actor
        }
    }
}

#[cfg(all(feature = "agent", debug_assertions))]
fn reload() -> Result<String, String> {
    let start = std::time::Instant::now();
    let mut rules = RULES.lock().unwrap();
    let (script, step) = &mut *rules;
    let Some(new) = script.reload_with(|script| script.quick("step"))? else {
        return Ok("Nothing has changed.".into());
    };
    *step = new;
    Ok(format!("New rules after {:.1?}.", start.elapsed()))
}

/// Plays both rules side by side with random commands, and times them.
#[cfg(not(target_arch = "wasm32"))]
fn check(ticks: usize) {
    use practice::rules::{BUILT_IN, Held};
    let mut random = 1u64;
    let mut next = |n: u64| {
        random = random
            .wrapping_mul(6_364_136_223_846_793_005)
            .wrapping_add(1);
        ((random >> 33) % n) as i64
    };
    let commands: Vec<Command> = (0..ticks)
        .map(|_| Command {
            held: Held {
                move_x: (next(255) - 127) as i8,
                move_z: (next(255) - 127) as i8,
                aim_x: (next(4000) - 2000) as i16,
                aim_z: (next(4000) - 2000) as i16,
            },
            press: if next(20) == 0 { next(4) as u8 } else { 0 },
        })
        .collect();
    let whole = |c: Checkpoint| (c.x, c.z, c.aim_x, c.aim_z, c.dash, c.dash_x, c.dash_z);
    let (mut a, mut b) = (Checkpoint::default(), Checkpoint::default());
    for (tick, &command) in commands.iter().enumerate() {
        (a, b) = ((BUILT_IN.step)(a, command), step(b, command));
        assert_eq!(whole(a), whole(b), "tick {tick}");
    }
    println!(
        "{} ticks of random commands: the same in Rust and in Koob",
        commands.len()
    );
    for (name, run) in [("Rust", BUILT_IN.step), ("Koob", step as fn(_, _) -> _)] {
        let start = std::time::Instant::now();
        let end = commands.iter().fold(Checkpoint::default(), |a, &c| {
            std::hint::black_box(run)(a, c)
        });
        std::hint::black_box(whole(end));
        println!(
            "{name}: {:.1} ns a step",
            start.elapsed().as_nanos() as f64 / commands.len() as f64
        );
    }
}

pub fn main() {
    #[cfg(not(target_arch = "wasm32"))]
    if std::env::args().nth(1).as_deref() == Some("--check") {
        return check(1_000_000);
    }
    practice::run(Moves {
        step,
        #[cfg(all(feature = "agent", debug_assertions))]
        reload,
    });
}

#[test]
fn the_rules_do_the_same_as_the_ones_in_rust() {
    check(100_000);
}
