//! Deterministic crowd regression. Pass an output directory to save frame data.
use amper_nav::*;
fn main() {
    let output = std::env::args().nth(1);
    let mut agents: Vec<_> = (0..200)
        .map(|i| Agent {
            position: [-240 - i / 8 * 36 - (i % 2) * 18, (i % 8 * 2 - 7) * 11],
            velocity: [4, 0],
            preferred: [4, 0],
            speed: 5,
            radius: 6,
            layers: 1,
        })
        .collect();
    let walls = [-1, 1].map(|s| NavigationObstacle3D::Boundary {
        vertices: vec![[0, 29 * s], [0, 256 * s]],
        layers: 1,
    });
    let settings = vec![
        Avoidance {
            smoothing: 2,
            ..Default::default()
        };
        agents.len()
    ];
    let mut reversals = 0;
    let mut stops = 0;
    let mut last_lateral = [(0, 0); 200];
    let mut lateral_flips = 0;
    let mut corrections = 0;
    let mut min_sq = i32::MAX;
    for tick in 0..=320 {
        if tick % 40 == 0
            && let Some(dir) = &output
        {
            let positions: Vec<_> = agents.iter().map(|a| a.position).collect();
            std::fs::write(
                format!("{dir}/{tick:03}.json"),
                serde_json::to_vec(&positions).unwrap(),
            )
            .unwrap();
        }

        for (i, a) in agents.iter_mut().enumerate() {
            let [x, z] = a.position;
            let lane = (i as i32 % 8 / 2 * 2 - 3) * 8;
            // Interpolate each approach lane into a shared lane through the door.
            let approach = (i as i32 % 8 * 2 - 7) * 11;
            let target = lane + (approach - lane) * (x.abs() - 32).clamp(0, 192) / 192;
            a.preferred = [4, (target - z).clamp(-2, 2)];
        }
        avoid_with(&mut agents, &settings, &walls, 2);
        for (i, a) in agents.iter_mut().enumerate() {
            let [dx, dz] = a.velocity;
            corrections += usize::from(a.velocity != a.preferred);
            reversals += usize::from(dx < 0);
            stops += usize::from(dx == 0);
            if dz != 0 {
                let (last, sign) = last_lateral[i];
                lateral_flips += usize::from(tick - last <= 3 && sign * dz < 0);
                last_lateral[i] = (tick, dz);
            }
            a.position[0] += dx;
            a.position[1] += dz;
            let gap = (29 - a.position[1].abs()).max(0);
            assert!(a.position[0].pow(2) + gap * gap >= 36);
        }
        for (i, a) in agents.iter().enumerate() {
            for b in &agents[..i] {
                let d =
                    (a.position[0] - b.position[0]).pow(2) + (a.position[1] - b.position[1]).pow(2);
                min_sq = min_sq.min(d);
            }
        }
    }
    let crossed = agents.iter().filter(|a| a.position[0] > 6).count();
    println!(
        "crossed={crossed} reversals={reversals} stops={stops} lateral_flips={lateral_flips} min_sq={min_sq} corrections={corrections}"
    );
    assert_eq!((crossed, reversals, stops, lateral_flips), (200, 0, 0, 0));
    assert!(min_sq >= 144);
}
