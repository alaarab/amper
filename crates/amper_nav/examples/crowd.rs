//! Time avoidance in a packed crowd. Run with cargo run -p amper_nav --release --example crowd.
#![allow(clippy::disallowed_methods, reason = "benchmark clock")]
use amper_nav::{Agent, Avoidance, avoid_with};
use std::time::Instant;

fn main() {
    for (side, gap) in [(10, 20), (20, 20), (32, 20), (20, 12), (32, 12)] {
        let n = side * side;
        let mut agents: Vec<_> = (0..n)
            .map(|i| Agent {
                position: [i % side * gap, i / side * gap],
                // Everyone walks to the middle, so the crowd stays packed.
                preferred: [
                    (side / 2 - i % side).signum() * 3,
                    (side / 2 - i / side).signum() * 3,
                ],
                velocity: [0; 2],
                radius: 8,
                speed: 5,
                layers: 1,
            })
            .collect();
        let profiles = vec![Avoidance::default(); agents.len()];
        let mut times = vec![];
        let mut hash = 0xcbf2_9ce4_8422_2325u64;
        for _ in 0..60 {
            let start = Instant::now();
            avoid_with(&mut agents, &profiles, &[], 30);
            times.push(start.elapsed());
            for a in &mut agents {
                for k in 0..2 {
                    a.position[k] += a.velocity[k];
                    hash = (hash ^ a.position[k] as u32 as u64).wrapping_mul(0x100_0000_01b3);
                }
            }
        }
        times.sort();
        println!(
            "{n} agents, {gap} apart: p50 {:?} p99 {:?}, positions {hash:016x}",
            times[30], times[59]
        );
    }
}
