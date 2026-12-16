//! Canvas-space navigation. Polygon vertices are integer pixel boundaries.
use crate::Vec2;
use amper_nav::{
    Area, Geometry, NavigationAgent, NavigationRegion, SIZE, Settings, UNITS, navigate,
};
use std::collections::BTreeMap;

/// Walkable pixels baked from polygon outlines for pathfinding and agent movement.
pub struct NavigationRegion2D(NavigationRegion);
/// A moving body that follows a route through a [`NavigationRegion2D`].
pub struct NavigationAgent2D(
    /// Underlying navigation state with canvas Y mapped to the ground plane’s Z axis.
    pub NavigationAgent,
);

fn point([x, y]: [i32; 2]) -> [i32; 3] {
    [x, 0, y]
}
impl NavigationAgent2D {
    /// Sets start and goal pixels and a layer mask. Radius and speed use 1/32 pixel and 1/32 pixel per step respectively.
    ///
    /// # Panics
    /// Panics for speeds outside 1..=16 or radii outside 0..=100000. With overflow checks, the starting pixel center must also fit in signed 32-bit subpixels.
    pub fn new(start: [i32; 2], goal: [i32; 2], radius: i32, speed: i32, layers: u32) -> Self {
        Self(NavigationAgent::new(
            point(start),
            point(goal),
            radius,
            speed,
            layers,
        ))
    }
    /// Current canvas position in pixels, including subpixel movement.
    pub fn position(&self) -> Vec2 {
        glam::IVec2::from(self.0.body.position).as_vec2() / UNITS as f32
    }
    /// Changes the destination pixel for subsequent navigation steps.
    pub fn set_target(&mut self, target: [i32; 2]) {
        self.0.goal = point(target);
    }
}
impl NavigationRegion2D {
    /// Fill pixel centers by even-odd parity across outlines, including holes.
    pub fn bake(
        outlines: &[Vec<[i32; 2]>],
        radius: i32,
        layers: u32,
    ) -> Result<Self, &'static str> {
        if outlines.is_empty()
            || outlines.iter().any(|o| o.len() < 3)
            || !(0..=SIZE).contains(&radius)
            || outlines
                .iter()
                .flatten()
                .flatten()
                .any(|n| n.unsigned_abs() > 16_000_000)
        {
            return Err("Invalid navigation polygon or radius");
        }
        let mut map = NavigationRegion::new(Settings {
            radius,
            climb: 0,
            ..Default::default()
        });
        let ys = outlines.iter().flatten().map(|p| p[1]);
        let mut bins = BTreeMap::<_, Vec<_>>::new();
        let mut crossings = Vec::new();
        for y in ys.clone().min().unwrap()..ys.max().unwrap() {
            crossings.clear();
            for ring in outlines {
                for (&a, &b) in ring.iter().zip(ring.iter().cycle().skip(1)) {
                    let ([x0, y0], [x1, y1]) = if a[1] < b[1] { (a, b) } else { (b, a) };
                    if y0 <= y && y < y1 {
                        // First center at or to the right of this crossing.
                        let den = i64::from(y1 - y0) * 2;
                        let num = i64::from(2 * (y - y0) + 1) * i64::from(x1 - x0) - den / 2;
                        crossings.push(x0 - (-num).div_euclid(den) as i32);
                    }
                }
            }
            crossings.sort_unstable();
            for pair in crossings.as_chunks::<2>().0 {
                let (left, right) = (pair[0], pair[1]);
                if left == right {
                    continue;
                }
                let row = Geometry::Collider {
                    min: [left, -1, y],
                    max: [right, 0, y + 1],
                    top: Some(Area {
                        layers,
                        ..Default::default()
                    }),
                };
                for x in (left - radius).div_euclid(SIZE)..=(right - 1 + radius).div_euclid(SIZE) {
                    for z in (y - radius).div_euclid(SIZE)..=(y + radius).div_euclid(SIZE) {
                        bins.entry([x, z]).or_default().push(row);
                    }
                }
            }
        }
        for (key, rows) in bins {
            map.rebake(key, &rows);
        }
        if map.cells().next().is_none() {
            return Err("No walkable pixels");
        }
        Ok(Self(map))
    }
    /// Finds waypoints in pixel coordinates on the allowed layers, or `None` if no route exists.
    pub fn path(&self, start: [i32; 2], end: [i32; 2], layers: u32) -> Option<Vec<[i32; 2]>> {
        Some(
            self.0
                .path(point(start), point(end), layers)?
                .points
                .into_iter()
                .map(|[x, _, y]| [x, y])
                .collect(),
        )
    }
    /// Moves the agents together by one step using an avoidance horizon in steps.
    ///
    /// # Panics
    /// Panics if the horizon is outside 1..=1024 or an agent exceeds the avoidance solver’s limits.
    /// Position components must stay within ±1,000,000,000 subpixels, speed and radius within
    /// 0..=100000, and current and preferred velocity components within ±100000.
    pub fn advance(&self, agents: &mut [NavigationAgent2D], horizon: i32) {
        let mut bodies: Vec<_> = agents.iter().map(|a| a.0.clone()).collect();
        navigate(&self.0, &mut bodies, horizon);
        for (agent, body) in agents.iter_mut().zip(bodies) {
            agent.0 = body;
        }
    }
}

#[test]
fn agent_walks_around_polygon_hole() {
    let region = NavigationRegion2D::bake(
        &[
            vec![[-4, 0], [22, 0], [22, 12], [-4, 12]],
            vec![[2, 2], [2, 9], [8, 9], [8, 2]],
        ],
        0,
        2,
    )
    .unwrap();
    assert!(region.path([0, 5], [4, 4], 2).is_none());
    assert!(region.path([0, 5], [18, 5], 1).is_none());
    assert!(region.path([0, 5], [18, 5], 2).unwrap().len() > 2);
    let mut agents = [NavigationAgent2D::new([0, 5], [18, 5], 1, 8, 2)];
    for _ in 0..180 {
        region.advance(&mut agents, 4);
    }
    assert_eq!(agents[0].position(), Vec2::new(18.5, 5.5));
}
