//! Fixed-tick navigation agent. Coordinates use 32 subcells per voxel.
use super::{
    Agent, Avoidance, Link, NavigationObstacle3D, NavigationRegion, Point, Postprocess, Route,
    Segment, crowd,
};
use std::sync::Arc;
/// Number of integer subcells per voxel for routes and agent motion.
pub const UNITS: i32 = 32;
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
/// Current progress of a [`NavigationAgent`] toward its goal.
pub enum Motion {
    /// Ready to plan or following a route between waypoints.
    Moving,
    /// The agent reached the goal cell's centre.
    Arrived,
    /// The agent cannot advance, for example after 120 ticks without sufficient progress.
    Blocked,
    /// The game plays this traversal and calls complete_link when finished.
    Traverse {
        /// Link ID used to select the traversal animation.
        id: u64,
        /// Landing cell in voxel coordinates.
        to: Point,
    },
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
/// Notification recorded in [`NavigationAgent::signals`] during a fixed tick.
pub enum Signal {
    /// The agent entered the arrived state at its goal.
    TargetReached(
        /// Reached goal cell in voxel coordinates.
        Point,
    ),
    /// The game should take over movement for a link.
    LinkReached {
        /// Traversal ID supplied by the map.
        id: u64,
        /// Destination cell in voxels.
        to: Point,
    },
    /// Velocity chosen this tick, including zero while stopped.
    VelocityComputed(
        /// XZ displacement in subcells per tick.
        [i32; 2],
    ),
}
#[derive(Clone, Debug)]
struct Plan {
    generation: Arc<()>,
    links: Vec<Link>,
    goal: Point,
    layers: u32,
    mode: Postprocess,
    // None caches an unreachable destination for this exact query.
    path: Option<Route>,
    next: usize,
    expected: Point,
}
#[derive(Clone, Debug)]
/// Fixed-tick follower with a cached route and a planar avoidance body.
pub struct NavigationAgent {
    progress: Option<Progress>,
    /// Waypoint policy for the next route query. Changing it invalidates the cached plan on steering.
    pub postprocess: Postprocess,
    plan: Option<Plan>,
    /// Avoidance masks and priorities independent of pathfinding layers.
    pub avoidance: Avoidance,
    /// Signals for the most recent tick.
    pub signals: Vec<Signal>,
    /// Horizontal position and radius in subcells, with velocities in subcells per tick.
    pub body: Agent,
    /// Current floor Y in whole voxels.
    pub floor: i32,
    /// Target cell in voxels, approached at its centre.
    pub goal: Point,
    /// Progress state indicating when the game must handle link traversal.
    pub motion: Motion,
}
fn center([x, _, z]: Point) -> [i32; 2] {
    [x, z].map(|n| n * UNITS + UNITS / 2)
}
#[derive(Clone, Debug)]
struct Progress {
    goal: Point,
    layers: u32,
    waypoint: Point,
    best: i64,
    stalled: u8,
}
impl NavigationAgent {
    /// Retry after a persistent obstruction clears.
    pub fn replan(&mut self) {
        self.plan = None;
        self.progress = None;
        self.motion = Motion::Moving;
    }
    /// Places a stationary body at the starting cell centre with the supplied goal cell and initial layer masks.
    ///
    /// # Panics
    /// Speed must be 1–16 subcells per tick and radius 0–100,000 subcells. The starting centre must fit in signed 32-bit coordinates.
    pub fn new(start: Point, goal: Point, radius: i32, speed: i32, layers: u32) -> Self {
        assert!((1..=UNITS / 2).contains(&speed) && (0..=100000).contains(&radius));
        Self {
            postprocess: Postprocess::CorridorFunnel,
            plan: None,
            progress: None,
            avoidance: Avoidance {
                layers,
                mask: layers,
                ..Default::default()
            },
            signals: Vec::new(),
            body: Agent {
                position: center(start),
                velocity: [0; 2],
                preferred: [0; 2],
                speed,
                radius,
                layers,
            },
            floor: start[1],
            goal,
            motion: Motion::Moving,
        }
    }
    /// Voxel cell containing the body at its current floor, rounding negative coordinates down.
    pub fn cell(&self) -> Point {
        let [x, z] = self.body.position.map(|n| n.div_euclid(UNITS));
        [x, self.floor, z]
    }
    fn position(&self) -> Point {
        [
            self.body.position[0],
            self.floor * UNITS,
            self.body.position[1],
        ]
    }
    /// Cached subcell route, or `None` before planning or after an unsuccessful search.
    pub fn route(&self) -> Option<&Route> {
        self.plan.as_ref()?.path.as_ref()
    }
    /// Region or link for the current route leg, or `None` when no segment is available.
    pub fn current_segment(&self) -> Option<Segment> {
        let plan = self.plan.as_ref()?;
        plan.path
            .as_ref()?
            .segments
            .get(plan.next.saturating_sub(1))
            .copied()
    }
    fn steer(&mut self, map: &NavigationRegion) -> Option<Point> {
        let position = self.position();
        if !self.plan.as_ref().is_some_and(|p| {
            Arc::ptr_eq(&p.generation, &map.generation)
                && p.goal == self.goal
                && p.mode == self.postprocess
                && p.layers == self.body.layers
                && p.links == map.links
                && p.expected == position
        }) {
            self.plan = None;
            let path = map.query(self.cell(), self.goal, self.body.layers, self.postprocess);
            // Approach a link's exact departure point even when starting off-centre.
            let next = usize::from(path.as_ref().is_some_and(|path| {
                !matches!(path.segments.first(), Some(Segment::Link(_))) && path.points.len() > 1
            }));
            self.plan = Some(Plan {
                generation: map.generation.clone(),
                links: map.links.clone(),
                goal: self.goal,
                layers: self.body.layers,
                mode: self.postprocess,
                path,
                next,
                expected: position,
            });
        }
        let plan = self.plan.as_mut()?;
        let path = plan.path.as_ref()?;
        self.motion = Motion::Moving;
        if path.points[plan.next] == position {
            if let Some(segment) = path.segments.get(plan.next) {
                plan.next += 1;
                if let Segment::Link(id) = segment {
                    self.motion = Motion::Traverse {
                        id: *id,
                        to: path.points[plan.next].map(|v| v.div_euclid(UNITS)),
                    };
                }
            } else {
                self.motion = Motion::Arrived;
            }
        }
        Some(path.points[plan.next])
    }
    /// Cancel a pending traversal if its landing or link was removed during playback.
    pub fn complete_link_checked(&mut self, map: &NavigationRegion) -> bool {
        let Motion::Traverse { id, to } = self.motion else {
            return false;
        };
        let from = self.cell();
        if !map
            .area(to)
            .is_some_and(|a| a.layers & self.body.layers != 0)
            || !map.links.iter().any(|l| {
                l.id == id
                    && l.layers & self.body.layers != 0
                    && ((l.from == from && l.to == to) || (l.both && l.to == from && l.from == to))
            })
        {
            self.replan();
            self.motion = Motion::Blocked;
            return false;
        }
        self.complete_link();
        true
    }
    /// Moves a traversing agent to the landing cell centre and resets planning without checking the map. Other states are unchanged.
    pub fn complete_link(&mut self) {
        if let Motion::Traverse { to, .. } = self.motion {
            self.body.position = center(to);
            self.floor = to[1];
            self.replan();
        }
    }
}
/// Reuse the route until the map, target or query changes, steer simultaneously and integrate one fixed tick.
/// Games own special traversal animations and can override positions after physics.
///
/// # Panics
/// Requires the same horizon and body bounds as [`navigate_with`].
pub fn navigate(map: &NavigationRegion, agents: &mut [NavigationAgent], horizon: i32) {
    navigate_with(map, agents, &[], horizon);
}
/// Advances all followers one fixed tick with additional obstacles in subcells, replacing each agent's signals.
///
/// # Panics
/// Requires 1–1,024 ticks of lookahead, representable subcell coordinates and valid [`Agent`] and [`NavigationObstacle3D`] values.
pub fn navigate_with(
    map: &NavigationRegion,
    agents: &mut [NavigationAgent],
    obstacles: &[NavigationObstacle3D],
    horizon: i32,
) {
    let mut profiles = Vec::with_capacity(agents.len());
    let mut previous = Vec::with_capacity(agents.len());
    let mut bodies = Vec::with_capacity(agents.len());
    let mut targets = Vec::with_capacity(agents.len());
    for agent in agents.iter_mut() {
        profiles.push(agent.avoidance);
        previous.push(agent.motion);
        agent.signals.clear();
        let start = agent.cell();
        let mut body = agent.body;
        let mut target = start;
        body.preferred = [0; 2];
        if body.speed == 0 && !matches!(agent.motion, Motion::Traverse { .. }) {
            agent.motion = if agent.position()
                == [
                    center(agent.goal)[0],
                    agent.goal[1] * UNITS,
                    center(agent.goal)[1],
                ] {
                Motion::Arrived
            } else {
                Motion::Blocked
            };
        } else if !matches!(agent.motion, Motion::Traverse { .. }) {
            if let Some(waypoint) = agent.steer(map) {
                target = waypoint.map(|v| v.div_euclid(UNITS));
                let delta = [
                    i64::from(waypoint[0] - body.position[0]),
                    i64::from(waypoint[2] - body.position[1]),
                ];
                let squared = delta[0] * delta[0] + delta[1] * delta[1];
                // Keep the deadline across map revisions and automatic retries.
                if agent
                    .progress
                    .as_ref()
                    .is_none_or(|p| p.goal != agent.goal || p.layers != body.layers)
                {
                    agent.progress = Some(Progress {
                        goal: agent.goal,
                        layers: body.layers,
                        waypoint,
                        best: squared,
                        stalled: 0,
                    });
                } else if let Some(p) = &mut agent.progress {
                    if p.waypoint != waypoint {
                        p.waypoint = waypoint;
                        p.best = squared;
                        p.stalled = p.stalled.saturating_add(1);
                    } else if squared.isqrt() + i64::from(body.speed) <= p.best.isqrt() {
                        // Require one full tick of accumulated forward progress.
                        // Lateral shuffling against a blocker must not extend the deadline.
                        p.best = squared;
                        p.stalled = 0;
                    } else {
                        p.stalled = p.stalled.saturating_add(1);
                    }
                    if p.stalled >= 120 && agent.motion == Motion::Moving {
                        agent.motion = Motion::Blocked;
                    }
                }
                let root = squared.isqrt();
                let distance = root + i64::from(root * root < squared);
                if distance <= i64::from(body.speed) {
                    profiles.last_mut().unwrap().smoothing = 0;
                }
                body.preferred = delta.map(|d| {
                    (d * i64::from(body.speed) / distance.max(i64::from(body.speed))) as i32
                });
                // A funnel corner may lie on a cell edge. Cross the open
                // axis first if rounding would cut through the adjacent wall.
                if target[1] == start[1] {
                    for k in 0..2 {
                        let mut q = start;
                        q[2 * k] = (body.position[k] + body.preferred[k]).div_euclid(UNITS);
                        if q != start && !map.area(q).is_some_and(|a| a.layers & body.layers != 0) {
                            body.preferred[k] = 0;
                            if body.preferred[1 - k] == 0 {
                                body.preferred[1 - k] = delta[1 - k].signum() as i32;
                            }
                        }
                    }
                }
                if body.preferred == [0; 2] && distance > 0 {
                    let axis = usize::from(delta[0].abs() < delta[1].abs());
                    body.preferred[axis] = delta[axis].signum() as i32;
                }
            } else {
                agent.motion = Motion::Blocked;
            }
        }
        if agent.motion != Motion::Moving {
            body.speed = 0;
            body.velocity = [0; 2];
        }
        bodies.push(body);
        targets.push(target);
    }
    crowd::solve(
        &mut bodies,
        &profiles,
        obstacles,
        horizon,
        |a, b| agents[a].floor.abs_diff(agents[b].floor) < map.cfg.height as u32,
        |i, v| {
            if v == [0, 0] {
                return true;
            }
            let a = &agents[i];
            let old = a.cell();
            let [x, z] = std::array::from_fn(|k| (a.body.position[k] + v[k]).div_euclid(UNITS));
            let legal = |q| map.area(q).is_some_and(|b| b.layers & a.body.layers != 0);
            let target = targets[i];
            let step = x == target[0] && z == target[2] && old[1] != target[1];
            step || (legal([x, old[1], z])
                && legal([old[0], old[1], z])
                && legal([x, old[1], old[2]]))
        },
    );
    for (((agent, body), target), old) in agents.iter_mut().zip(bodies).zip(targets).zip(previous) {
        agent.body.preferred = body.preferred;
        agent.body.velocity = body.velocity;
        if agent.motion == Motion::Moving {
            agent.body.position = std::array::from_fn(|i| body.position[i] + body.velocity[i]);
            let [x, _, z] = agent.cell();
            if x == target[0] && z == target[2] {
                agent.floor = target[1];
            }
            let position = agent.position();
            if let Some(plan) = &mut agent.plan
                && let Some(path) = &plan.path
            {
                plan.expected = position;
                if path.points[plan.next] == position {
                    agent.progress = None;
                    agent.steer(map);
                } else if body.velocity == [0; 2] && body.preferred != [0; 2] {
                    agent.plan = None;
                }
            }
        }
        agent.signals.push(Signal::VelocityComputed(body.velocity));
        if old != agent.motion {
            match agent.motion {
                Motion::Traverse { id, to } => agent.signals.push(Signal::LinkReached { id, to }),
                Motion::Arrived if agent.cell() == agent.goal => {
                    agent.signals.push(Signal::TargetReached(agent.goal))
                }
                _ => {}
            }
        }
    }
}

#[test]
fn unreachable_query_is_cached_until_route_inputs_change() {
    let mut map = NavigationRegion::new(Default::default());
    map.set_mask([0; 3], 3, &[true, false, true]);
    let mut a = NavigationAgent::new([0; 3], [2, 0, 0], 2, 8, 1);
    assert_eq!(a.steer(&map), None);
    assert!(a.plan.as_ref().unwrap().path.is_none());
    a.replan();
    assert!(a.plan.is_none());
    assert_eq!(a.steer(&map), None);
    map.set_mask([0; 3], 3, &[true; 3]);
    assert!(a.steer(&map).is_some());
    a.body.speed = 0;
    navigate(&map, std::slice::from_mut(&mut a), 2);
    assert_eq!(a.motion, Motion::Blocked);
}
