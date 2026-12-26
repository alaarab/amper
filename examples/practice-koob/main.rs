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

pub mod movement {
    include!(concat!(env!("OUT_DIR"), "/rules.network.rs"));
}
use movement::{Actor, Command as Order};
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
    let result = RULES.lock().unwrap().1.call((actor.into(), command.into()));
    match result.and_then(Checkpoint::try_from) {
        Ok(next) => next,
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

#[cfg(not(target_arch = "wasm32"))]
#[test]
fn reordered_fields_cannot_replace_working_movement() {
    if !Script::LIVE {
        return;
    }
    let folder = tempfile::tempdir().unwrap();
    let path = folder.path().join("moves.koob");
    let source = include_str!("rules/moves.koob");
    std::fs::write(&path, source).unwrap();
    let mut script = Script::load(folder.path()).unwrap();
    let _: Step = script.quick("step").unwrap();
    for bad in [
        source.replace("moveX: int, moveZ: int", "moveZ: int, moveX: int"),
        source.replace("x: int, z: int", "z: int, x: int"),
    ] {
        std::fs::write(&path, bad).unwrap();
        let result: Result<Option<Step>, _> = script.reload_with(|s| s.quick("step"));
        assert!(result.is_err());
        let _: Step = script.quick("step").unwrap();
    }
}

#[test]
fn only_the_dodge_bit_starts_a_dash() {
    for press in u8::MIN..=u8::MAX {
        let command = Command {
            press,
            ..Command::default()
        };
        let expected = (practice::rules::BUILT_IN.step)(Checkpoint::default(), command);
        let actual = step(Checkpoint::default(), command);
        assert_eq!(
            (
                actual.x,
                actual.z,
                actual.dash,
                actual.dash_x,
                actual.dash_z
            ),
            (
                expected.x,
                expected.z,
                expected.dash,
                expected.dash_x,
                expected.dash_z
            ),
            "press {press}"
        );
    }
}

#[test]
fn movement_rejects_an_out_of_range_checkpoint() {
    let actor = Actor {
        x: i64::from(i16::MAX) + 1,
        ..Actor::default()
    };
    assert!(Checkpoint::try_from(actor).is_err());
    let actor = Actor {
        dash: -1,
        ..Actor::default()
    };
    assert!(Checkpoint::try_from(actor).is_err());
}

#[test]
fn movement_preserves_the_wire_bytes() {
    use amper_core::wire::{BitWriter, Delta, Wire, WireCx};
    use practice::rules::Held;

    let command = Command {
        held: Held {
            move_x: -127,
            move_z: 26,
            aim_x: i16::MIN,
            aim_z: i16::MAX,
        },
        press: 2,
    };
    let command = Command::try_from(Order::from(command)).unwrap();
    let mut actor = Checkpoint {
        x: 901,
        z: -256,
        ..Checkpoint::default()
    };
    let mut buffer = [0; 512];
    let mut writer = BitWriter::new(&mut buffer);
    let cx = WireCx::default();
    command
        .held
        .write_change(&Held::default(), &mut writer, &cx)
        .unwrap();
    command.press.write(&mut writer, &cx).unwrap();
    for _ in 0..3 {
        let next = step(actor, command);
        next.write(&mut writer, &cx).unwrap();
        next.write_change(&actor, &mut writer, &cx).unwrap();
        actor = next;
    }
    amper_core::wire::check_golden(
        &writer,
        465,
        &[
            31, 168, 1, 0, 248, 255, 39, 32, 172, 217, 30, 0, 128, 255, 127, 6, 129, 26, 255, 178,
            146, 0, 0, 252, 255, 51, 8, 212, 208, 202, 220, 14, 0, 192, 255, 191, 130, 64, 141, 73,
            89, 73, 20, 200, 95, 38, 7, 0, 224, 255, 31, 65, 160, 198, 164, 172, 36, 8, 0,
        ],
    );
}
