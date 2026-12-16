//! Run with cargo run -p amper_nav --release --example world on Linux.
#![allow(clippy::disallowed_methods, reason = "benchmark clock")]
use amper_nav::*;
use std::{collections::BTreeSet, time::Instant};
fn main() {
    let mut seed = 196u64;
    let mut draw = |n| {
        seed = seed.wrapping_mul(6364136223846793005).wrapping_add(1);
        ((seed >> 32) as i32).rem_euclid(n)
    };
    let mut sites = BTreeSet::new();
    while sites.len() < 5000 {
        sites.insert([draw(248) * 4 + 2, draw(248) * 4 + 2]);
    }
    let mut obstacles = vec![];
    let mut map = NavigationRegion::new(Settings::default());
    let begin = Instant::now();
    let mut bins = vec![
        vec![
            Geometry::Triangle([[0, 0, 0], [0, 0, 1000], [1000, 0, 0]], Area::default()),
            Geometry::Triangle(
                [[1000, 0, 1000], [1000, 0, 0], [0, 0, 1000]],
                Area::default()
            ),
        ];
        63 * 63
    ];
    for [x, z] in sites {
        bins[(x / 16 * 63 + z / 16) as usize].push(Geometry::Collider {
            min: [x, 0, z],
            max: [x + 2, 3, z + 2],
            top: None,
        });
        obstacles.push(NavigationObstacle3D::Disc {
            position: [x + 1, z + 1].map(|k| k * UNITS),
            radius: 32,
            velocity: [0; 2],
            layers: 1,
        });
    }
    let bake = |m: &mut NavigationRegion| {
        for (i, g) in bins.iter().enumerate() {
            m.rebake([i as i32 / 63, i as i32 % 63], g);
        }
    };
    bake(&mut map);
    println!("cold {:?}", begin.elapsed());
    assert_eq!(map.cells().count(), 980000);
    let now = Instant::now();
    bake(&mut map);
    println!("repeat {:?}", now.elapsed());
    let mut point = || loop {
        let p = [draw(1000), 0, draw(1000)];
        if map.area(p).is_some() {
            break p;
        }
    };
    let mut times = vec![];
    let mut distance = 0;
    for _ in 0..256 {
        let (a, b) = (point(), point());
        let start = Instant::now();
        let path = map.query(a, b, 1, Postprocess::CorridorFunnel).unwrap();
        times.push(start.elapsed());
        distance += path.cost;
    }
    times.sort();
    println!(
        "paths p50 {:?} p99 {:?} mean cost {}",
        times[127],
        times[253],
        distance / 256
    );
    let mut agents: Vec<_> = (0..1000)
        .map(|i| {
            let [x, _, z] = point();
            Agent {
                position: [x * 32 + 16, z * 32 + 16],
                preferred: [if i % 2 == 0 { 4 } else { -4 }, 0],
                speed: 4,
                radius: 10,
                velocity: [0; 2],
                layers: 1,
            }
        })
        .collect();
    let profiles = vec![Avoidance::default(); agents.len()];
    times.clear();
    for _ in 0..100 {
        let start = Instant::now();
        avoid_with(&mut agents, &profiles, &obstacles, 30);
        times.push(start.elapsed());
        for a in &mut agents {
            a.position = std::array::from_fn(|k| a.position[k] + a.velocity[k]);
        }
    }
    times.sort();
    println!("avoid p50 {:?} p99 {:?}", times[49], times[98]);
    for line in std::fs::read_to_string("/proc/self/status")
        .unwrap()
        .lines()
        .filter(|s| s.starts_with("VmHWM") || s.starts_with("VmRSS"))
    {
        println!("{line}");
    }
}
