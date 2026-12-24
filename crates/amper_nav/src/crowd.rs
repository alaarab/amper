//! Sample reciprocal velocity obstacles on a fixed tick in the XZ plane.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
/// Circular body for planar avoidance. Use consistent distance units, in subcells for navigation followers.
pub struct Agent {
    /// XZ centre coordinates, each within ±1,000,000,000.
    pub position: [i32; 2],
    /// Current XZ displacement per tick, each component within ±100,000.
    pub velocity: [i32; 2],
    /// Desired XZ displacement per tick before avoidance, each component within ±100,000.
    pub preferred: [i32; 2],
    /// Collision radius in position units, from 0 to 100,000.
    pub radius: i32,
    /// Maximum distance per tick from 0 to 100,000, with zero for stationary bodies.
    pub speed: i32,
    /// Pathfinding mask, also used for avoidance membership and filtering by [`avoid`].
    pub layers: u32,
}
fn dot(a: [i64; 2], b: [i64; 2]) -> i64 {
    a[0] * b[0] + a[1] * b[1]
}
fn sub(a: [i32; 2], b: [i32; 2]) -> [i64; 2] {
    [
        i64::from(a[0]) - i64::from(b[0]),
        i64::from(a[1]) - i64::from(b[1]),
    ]
}
/// Separate from pathfinding layers. Higher priority agents have right of way.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Avoidance {
    /// Membership bits tested by other agents' avoidance masks.
    pub layers: u32,
    /// Layers of agents and obstacles this body considers when yielding.
    pub mask: u32,
    /// Right of way from 0 to 255. Equal-priority agents share correction when each sees the other
    /// and both have positive speed limits.
    pub priority: u8,
    /// Weight of previous velocity relative to preferred velocity (0 disables).
    pub smoothing: u8,
}
impl Default for Avoidance {
    fn default() -> Self {
        Self {
            layers: 1,
            mask: 1,
            priority: 0,
            smoothing: 0,
        }
    }
}
impl Avoidance {
    fn yields(self, other: Self) -> bool {
        self.mask & other.layers != 0 && self.priority <= other.priority
    }
}

/// A moving disc or a fixed, two-sided polygon boundary. Two vertices form a wall.
#[derive(Clone, Debug)]
pub enum NavigationObstacle3D {
    /// Moving circular obstacle with a prescribed velocity.
    Disc {
        /// XZ centre in agent units, each coordinate within ±1,000,000,000.
        position: [i32; 2],
        /// Collision radius in agent units from 0 to 100,000.
        radius: i32,
        /// XZ displacement per tick, each component within ±100,000.
        velocity: [i32; 2],
        /// Membership bits tested against agent avoidance masks.
        layers: u32,
    },
    /// Fixed two-sided wall or closed polygon outline.
    Boundary {
        /// Ordered XZ points within ±1,000,000,000 in agent units. Two points form one wall.
        vertices: Vec<[i32; 2]>,
        /// Membership bits tested against agent avoidance masks.
        layers: u32,
    },
}
use NavigationObstacle3D as Obstacle;
type Pair = [i32; 2];
/// Contacts this tick, overlap, predicted collisions and their urgency, then distance from the
/// wanted velocity and the passing side. Lower is better.
type Score = (i32, i128, i32, i64, i64, i64);
fn cross(a: [i64; 2], b: [i64; 2]) -> i128 {
    i128::from(a[0]) * i128::from(b[1]) - i128::from(a[1]) * i128::from(b[0])
}
fn near(p: Pair, a: Pair, b: Pair, r: i32) -> bool {
    let v = sub(b, a);
    let d = sub(p, a);
    let rr = i64::from(r).pow(2);
    if dot(v, d) <= 0 {
        return dot(d, d) < rr;
    }
    if dot(v, d) >= dot(v, v) {
        let d = sub(p, b);
        return dot(d, d) < rr;
    }
    cross(v, d).pow(2) < i128::from(rr) * i128::from(dot(v, v))
}
fn touches(p: Pair, q: Pair, a: Pair, b: Pair, r: i32) -> bool {
    let side = |x, y, z| cross(sub(y, x), sub(z, x)).signum();
    (side(p, q, a) * side(p, q, b) < 0 && side(a, b, p) * side(a, b, q) < 0)
        || near(p, a, b, r)
        || near(q, a, b, r)
        || near(a, p, q, r)
        || near(b, p, q, r)
}

/// Simultaneous velocity update. Call before integrating positions.
///
/// # Panics
/// Requires a horizon of 1–1,024 ticks and values within the bounds on [`Agent`].
pub fn avoid(agents: &mut [Agent], horizon: i32) {
    let profiles: Vec<_> = agents
        .iter()
        .map(|a| Avoidance {
            layers: a.layers,
            mask: a.layers,
            ..Default::default()
        })
        .collect();
    avoid_with(agents, &profiles, &[], horizon);
}
/// Updates velocities together over a lookahead in ticks, using one profile per agent and leaving positions unchanged.
///
/// # Panics
/// Requires matching profile and agent counts, 1–1,024 ticks and values within the bounds on [`Agent`] and [`NavigationObstacle3D`].
pub fn avoid_with(
    agents: &mut [Agent],
    profiles: &[Avoidance],
    obstacles: &[Obstacle],
    horizon: i32,
) {
    solve(
        agents,
        profiles,
        obstacles,
        horizon,
        |_, _| true,
        |_, _| true,
    );
}
pub(super) fn solve(
    agents: &mut [Agent],
    profiles: &[Avoidance],
    obstacles: &[Obstacle],
    horizon: i32,
    same_floor: impl Fn(usize, usize) -> bool,
    legal: impl Fn(usize, Pair) -> bool,
) {
    assert_eq!(profiles.len(), agents.len());
    assert!((1..=1024).contains(&horizon));
    assert!(agents.iter().all(|a| {
        (0..=100000).contains(&a.speed)
            && (0..=100000).contains(&a.radius)
            && a.position.iter().all(|v| v.unsigned_abs() <= 1000000000)
            && a.velocity
                .iter()
                .chain(&a.preferred)
                .all(|v| v.unsigned_abs() <= 100000)
    }));
    let n = agents.len();
    let mut snapshot = agents.to_vec();
    let mut walls = vec![];
    for obstacle in obstacles {
        match obstacle {
            &Obstacle::Disc {
                position,
                radius,
                velocity,
                layers,
            } => {
                assert!(
                    (0..=100000).contains(&radius)
                        && position.iter().all(|x| x.unsigned_abs() <= 1_000_000_000)
                        && velocity.iter().all(|x| x.unsigned_abs() <= 100000)
                );
                snapshot.push(Agent {
                    position,
                    radius,
                    velocity,
                    layers,
                    speed: 0,
                    preferred: [0; 2],
                });
            }
            Obstacle::Boundary { vertices, layers } => {
                assert!(
                    vertices
                        .iter()
                        .flatten()
                        .all(|x| x.unsigned_abs() <= 1_000_000_000)
                );
                for (&a, &b) in vertices.iter().zip(vertices.iter().cycle().skip(1)).take(
                    if vertices.len() == 2 {
                        1
                    } else {
                        vertices.len()
                    },
                ) {
                    walls.push((a, b, *layers));
                }
            }
        }
    }
    let range =
        |a: &Agent| a.radius + horizon * a.speed.max(a.velocity[0].abs() + a.velocity[1].abs());
    let max = snapshot.iter().map(range).max().unwrap_or(0);
    let width = (2 * max).max(1);
    let bucket = |a: &Agent| a.position.map(|x| x.div_euclid(width));
    // Stable insertion and fixed bucket traversal keep hash iteration out of replay.
    #[allow(clippy::disallowed_types, reason = "lookup only, never iterated")]
    let mut grid = std::collections::HashMap::<Pair, Vec<usize>>::new();
    for (j, b) in snapshot.iter().enumerate() {
        grid.entry(bucket(b)).or_default().push(j);
    }
    let mut neighbours = vec![];
    let mut pairs = vec![];
    let mut boundaries = vec![];
    let mut order: Vec<_> = (0..n).collect();
    order.sort_by_key(|&i| {
        (
            std::cmp::Reverse(profiles[i].priority),
            profiles[i].mask.count_ones(),
        )
    });
    let mut chosen = vec![None; n];
    for i in order {
        let a = &mut agents[i];
        neighbours.clear();
        boundaries.clear();
        let mut profile = profiles[i];
        // Quantized blends can round back to the same velocity forever.
        // Ensure a one-quantum correction beats standing still.
        let delta = (0..2)
            .map(|k| a.velocity[k].abs_diff(a.preferred[k]))
            .max()
            .unwrap();
        profile.smoothing = profile
            .smoothing
            .min((4 * delta).saturating_sub(1).min(255) as u8);
        let [x, z] = bucket(a);
        for u in x - 1..=x + 1 {
            for w in z - 1..=z + 1 {
                let Some(indices) = grid.get(&[u, w]) else {
                    continue;
                };
                for &j in indices {
                    if i == j || (j < n && !same_floor(i, j)) {
                        continue;
                    }
                    let b = &snapshot[j];
                    let delta = sub(b.position, a.position);
                    if dot(delta, delta) > i64::from(range(a) + range(b)).pow(2) {
                        continue;
                    }
                    let yields = if j < n {
                        profile.yields(profiles[j])
                    } else {
                        profile.mask & b.layers != 0
                    };
                    let other = j < n && profiles[j].yields(profile);
                    if j > i
                        && j < n
                        && (yields || other)
                        && dot(delta, delta)
                            <= i64::from(a.radius + b.radius + a.speed + b.speed).pow(2)
                    {
                        pairs.push((i, j, yields, other));
                    }
                    if yields {
                        neighbours.push((delta, b, j, other && b.speed > 0));
                    }
                }
            }
        }
        for &(p, q, layers) in &walls {
            if layers & profile.mask != 0
                && near(a.position, p, q, range(a).max(a.radius + 4 * a.speed) + 1)
            {
                boundaries.push((p, q));
            }
        }
        // The preferred velocity has the minimum possible score in free space.
        if boundaries.is_empty()
            && neighbours.is_empty()
            && (profile.smoothing == 0 || a.preferred == a.velocity)
            && dot(a.preferred.map(i64::from), a.preferred.map(i64::from))
                <= i64::from(a.speed).pow(2)
            && legal(i, a.preferred)
        {
            a.velocity = a.preferred;
            chosen[i] = Some(a.velocity);
            continue;
        }
        // Head-on queues can both score a stop above a sidestep forever.
        // Steer to the same local side until both queues have clearance.
        // Use intended headings so stopped pairs can restart together.
        let heading = a.preferred.map(i64::from);
        let forward = dot(heading, heading);
        let passing = neighbours.iter().any(|&(delta, b, _, reciprocal)| {
            if !reciprocal || dot(delta, heading) <= 0 {
                return false;
            }
            let other = b.preferred.map(i64::from);
            let closing = dot(heading, other);
            let lateral = cross(heading, delta);
            closing < 0
                && i128::from(closing).pow(2) * 2
                    > i128::from(forward) * i128::from(dot(other, other))
                && lateral.pow(2) < i128::from(forward) * i128::from(a.radius + b.radius).pow(2)
        });
        let desired = if passing {
            let [x, z] = a.preferred;
            if forward == 1 {
                [z, -x]
            } else {
                [(3 * x + 2 * z) / 4, (3 * z - 2 * x) / 4]
            }
        } else {
            a.preferred
        };
        // The nearest bodies decide most candidates. The sums below do not depend on this order.
        neighbours.sort_unstable_by_key(|&(delta, _, j, _)| (dot(delta, delta), j));
        // Every term adds to its sum, so a candidate is worse as soon as its sums so far are.
        let score = |v: [i32; 2], best: Option<&Score>| -> Option<Score> {
            let error = sub(v, desired);
            let mut collisions = 0;
            let mut penalty = 0;
            let mut penetration = 0i128;
            let end = |t| std::array::from_fn(|k| a.position[k] + v[k] * t);
            let mut imminent = 0;
            for &(p, q) in &boundaries {
                if touches(a.position, end(1), p, q, a.radius) {
                    imminent += 1;
                }
                if touches(a.position, end(horizon.max(4)), p, q, a.radius) {
                    collisions += 1;
                }
            }
            for &(delta, b, j, reciprocal) in &neighbours {
                if best.is_some_and(|b| {
                    (imminent, penetration, collisions, penalty) > (b.0, b.1, b.2, b.3)
                }) {
                    return None;
                }
                #[cfg(test)]
                tests::TERMS.set(tests::TERMS.get() + 1);
                let velocity = if j < n && !reciprocal {
                    chosen[j].unwrap_or(b.velocity)
                } else {
                    b.velocity
                };
                if !reciprocal {
                    let relative = std::array::from_fn(|k| a.position[k] + v[k] - velocity[k]);
                    if near(b.position, a.position, relative, a.radius + b.radius) {
                        imminent += 1;
                    }
                }
                let r = i64::from(a.radius + b.radius);
                if dot(delta, delta) < r * r {
                    // Coincident origins have no normal. Stable simulation slot breaks symmetry.
                    let normal = if delta == [0, 0] {
                        [if i < j { 1 } else { -1 }, 0]
                    } else {
                        delta
                    };
                    let away = -dot(normal, v.map(i64::from));
                    penetration += i128::from(i64::from(a.speed) * r - away);
                    continue;
                }
                // Relative velocity if the other agent takes half the correction.
                let rel = std::array::from_fn(|k| {
                    if !reciprocal {
                        i64::from(v[k] - velocity[k])
                    } else {
                        2 * i64::from(v[k]) - i64::from(a.velocity[k]) - i64::from(b.velocity[k])
                    }
                });
                let approach = dot(delta, rel);
                if approach <= 0 {
                    continue;
                }
                let vv = dot(rel, rel);
                let t = approach.min(vv * i64::from(horizon));
                let r = i64::from(a.radius + b.radius);
                if i128::from(dot(delta, delta) - r * r) * i128::from(vv)
                    < i128::from(t) * (2 * i128::from(approach) - i128::from(t))
                {
                    collisions += 1;
                    penalty += vv * 1024 / t;
                }
            }
            let change = sub(v, a.velocity);
            Some((
                imminent,
                penetration,
                collisions,
                penalty,
                dot(error, error) * 4 + dot(change, change) * i64::from(profile.smoothing),
                i64::from(a.preferred[0]) * error[1] - i64::from(a.preferred[1]) * error[0],
            ))
        };
        let s = a.speed;
        let weight = i32::from(profile.smoothing);
        let smooth =
            std::array::from_fn(|k| (4 * a.preferred[k] + weight * a.velocity[k]) / (4 + weight));
        let choices = (-4..=4).flat_map(|x| (-4..=4).map(move |z| [x * s / 4, z * s / 4]));
        let candidates = [smooth, a.preferred, a.velocity, desired]
            .into_iter()
            // The coarse speed grid can skip every small acceleration.
            // Always offer a one-unit change on either axis, even at high speed.
            .chain((0..2).map(|k| {
                let mut v = a.velocity;
                v[k] += (a.preferred[k] - v[k]).signum();
                v
            }))
            .chain((-2..=2).flat_map(|d| {
                [
                    [a.preferred[0] + d, a.preferred[1]],
                    [a.preferred[0], a.preferred[1] + d],
                ]
            }))
            .chain(choices)
            .filter(|&v| {
                if !legal(i, v) {
                    return false;
                }
                let v = v.map(i64::from);
                dot(v, v) <= i64::from(s).pow(2)
            });
        // The first of equal candidates wins.
        let mut best: Option<(Score, Pair)> = None;
        for v in candidates {
            if let Some(score) = score(v, best.as_ref().map(|b| &b.0))
                && best.as_ref().is_none_or(|b| score < b.0)
            {
                best = Some((score, v));
            }
        }
        a.velocity = best.map_or([0; 2], |b| b.1);
        chosen[i] = Some(a.velocity);
    }

    // Reciprocal predictions can disagree. Validate the joint sweep before
    // integration. A newly stopped agent can invalidate another trajectory,
    // so repeat until no velocity changes. Each pass stops at least one.
    // After the first pass only a pair with a newly stopped agent can give a new answer.
    let mut changed = vec![true; agents.len()];
    for _ in 0..agents.len() {
        let mut stop = vec![false; agents.len()];
        for &(i, j, first, second) in &pairs {
            if !changed[i] && !changed[j] {
                continue;
            }
            let (a, b) = (agents[i], agents[j]);
            let d = sub(b.position, a.position);
            let v = sub(a.velocity, b.velocity);
            let t = dot(d, v);
            let r = i64::from(a.radius + b.radius);
            if t <= 0 || dot(d, d) < r * r {
                continue;
            }
            let vv = dot(v, v);
            let hit = t.min(vv);
            if i128::from(dot(d, d) - r * r) * i128::from(vv)
                < i128::from(hit) * (2 * i128::from(t) - i128::from(hit))
            {
                stop[i] |= first && a.velocity != [0; 2];
                stop[j] |= second && b.velocity != [0; 2];
            }
        }
        if !stop.iter().any(|&s| s) {
            break;
        }
        for (a, &halt) in agents.iter_mut().zip(&stop) {
            if halt {
                a.velocity = [0, 0];
            }
        }
        changed = stop;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    std::thread_local! {
        /// Neighbours examined for a candidate velocity.
        pub static TERMS: std::cell::Cell<u64> = const { std::cell::Cell::new(0) };
    }

    /// 400 agents 12 units apart, all walking to the middle.
    #[test]
    fn a_packed_crowd_skips_lost_candidates_and_moves_as_before() {
        let mut agents: Vec<_> = (0..400)
            .map(|i| Agent {
                position: [i % 20 * 12, i / 20 * 12],
                preferred: [(10 - i % 20).signum() * 3, (10 - i / 20).signum() * 3],
                velocity: [0; 2],
                radius: 8,
                speed: 5,
                layers: 1,
            })
            .collect();
        let profiles = vec![Avoidance::default(); agents.len()];
        let mut hash = 0xcbf2_9ce4_8422_2325u64;
        TERMS.set(0);
        for _ in 0..60 {
            avoid_with(&mut agents, &profiles, &[], 30);
            for a in &mut agents {
                for k in 0..2 {
                    a.position[k] += a.velocity[k];
                    hash = (hash ^ u64::from(a.position[k] as u32)).wrapping_mul(0x100_0000_01b3);
                }
            }
        }
        // The solver that examined every neighbour ends at the same hash after 643,232,296 terms.
        assert_eq!((hash, TERMS.get()), (15120855125413105137, 79302300));
    }
}
