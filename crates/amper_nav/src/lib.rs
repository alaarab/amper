//! Y-up voxel navigation. Quantize world coordinates before synchronization.
//! X and Z identify columns, Y identifies the floor height in a column.
//!
//! Bake tiles with [`NavigationRegion::rebake`] or supply a flat [`NavigationRegion::set_mask`].
//! Use [`NavigationRegion::path`] for cell waypoints or [`NavigationRegion::query`] for a
//! [`Route`] in subcells. Each voxel spans [`UNITS`] subcells along each axis.
//!
//! Call [`navigate`] once per fixed tick to move a group of [`NavigationAgent`]s.
//! When [`Signal::LinkReached`] fires, play the traversal and call
//! [`NavigationAgent::complete_link_checked`] before resuming ordinary movement.
mod corridor;
pub use corridor::*;
mod crowd;
mod follower;
mod jobs;
pub use follower::*;
mod resource;
pub use crowd::*;
use std::{
    cmp::Reverse,
    collections::{BTreeMap, BTreeSet, BinaryHeap},
};
/// Integer XYZ coordinates in voxels unless an API specifies subcells.
pub type Point = [i32; 3];
/// Horizontal tile indices obtained by dividing X and Z by [`SIZE`] with floor rounding.
pub type Tile = [i32; 2];
/// Width and depth of one navigation tile in voxels.
pub const SIZE: i32 = 16;
#[derive(
    serde::Serialize, serde::Deserialize, Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord,
)]
/// Layer membership and search costs shared by a walkable surface.
pub struct Area {
    /// A query can use this floor when its mask shares at least one bit.
    pub layers: u32,
    /// Cost to step onto this surface, with a minimum effective cost of one.
    pub travel: u32,
    /// Extra cost on arrival from a different area value, including by link.
    pub enter: u32,
}
impl Default for Area {
    fn default() -> Self {
        Self {
            layers: 1,
            travel: 1,
            enter: 0,
        }
    }
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
/// Static solid or surface in voxel coordinates supplied to a tile bake.
pub enum Geometry {
    /// Half-open solid box. None for an obstacle without a traversable top.
    Collider {
        /// Inclusive lower corner of the solid.
        min: Point,
        /// Exclusive upper corner whose Y coordinate sets the floor height.
        max: Point,
        /// Walkable roof properties, or `None` to contribute only blocking volume.
        top: Option<Area>,
    },
    /// Static triangle. Counterclockwise from above is walkable.
    Triangle(
        /// Three vertices in winding order.
        [Point; 3],
        /// Floor properties used when winding and grade allow walking.
        Area,
    ),
}
#[derive(serde::Serialize, serde::Deserialize, Clone, Copy, Debug)]
/// Agent clearance and slope limits used to bake a [`NavigationRegion`].
pub struct Settings {
    /// Required vertical headroom in voxels, from 1 to 1,024.
    pub height: i32,
    /// Largest permitted step up or down in voxels, nonnegative and less than height.
    pub climb: i32,
    /// Boundary rings removed for clearance, from 0 to [`SIZE`] voxels.
    pub radius: i32,
    /// Maximum triangle rise as a percentage of horizontal run, from 0 to 10,000.
    pub grade_percent: u32,
}
impl Settings {
    fn valid(&self) -> bool {
        (1..=1024).contains(&self.height)
            && self.grade_percent <= 10000
            && self.climb >= 0
            && self.climb < self.height
            && (0..=SIZE).contains(&self.radius)
    }
}
impl Default for Settings {
    fn default() -> Self {
        Self {
            height: 2,
            climb: 1,
            radius: 0,
            grade_percent: 100,
        }
    }
}
#[derive(Clone, Debug, PartialEq, Eq)]
/// Rectangular patch of connected, level floor within one baked tile.
pub struct Polygon {
    /// Four voxel corners around the patch, with exclusive upper X and Z bounds.
    pub contour: [Point; 4],
    /// Layer and cost settings common to every covered cell.
    pub area: Area,
    /// Tile-local index shared by edge-connected cells at one height with identical area and owner.
    pub region: usize,
    /// Authored region ID, or zero for untagged geometry.
    pub owner: u64,
}
#[derive(serde::Serialize, serde::Deserialize, Clone, Copy, Debug, PartialEq, Eq)]
/// Explicit traversal between floor cells, such as a ladder or jump.
pub struct Link {
    /// Departure cell in voxel coordinates.
    pub from: Point,
    /// Landing cell in voxel coordinates.
    pub to: Point,
    /// Allow the same traversal in reverse.
    pub both: bool,
    /// Query mask must share a bit with this link and separately with each endpoint.
    pub layers: u32,
    /// Traversal cost replacing the ordinary step cost before any area entry charge.
    pub cost: u32,
    /// Game-defined ID reported at traversal so the game can play the appropriate motion.
    pub id: u64,
}
#[derive(Clone, Debug, PartialEq, Eq)]
/// Simplified cell path with explicit link departures and the original search cost.
pub struct Path {
    /// Waypoints in voxel coordinates including start and destination.
    pub points: Vec<Point>,
    /// (Index of departure waypoint, link id)
    pub links: Vec<(usize, u64)>,
    /// Total step, link and area entry costs before simplification.
    pub cost: u64,
}
#[derive(Default)]
struct Column {
    floors: BTreeMap<i32, Area>,
    solids: Vec<(i32, i32)>,
}
fn tile([x, _, z]: Point) -> Tile {
    [x.div_euclid(SIZE), z.div_euclid(SIZE)]
}
fn edges([x, y, z]: Point) -> [Point; 4] {
    [[x - 1, y, z], [x + 1, y, z], [x, y, z - 1], [x, y, z + 1]]
}
// Clip a triangle against the four sides of a column in fixed point.
// Seven vertices suffice for a triangle clipped against a rectangle.
fn span(tri: [Point; 3], x: i32, z: i32) -> Option<(i32, i32)> {
    const Q: i128 = 65536;
    let mut poly = [[0i128; 3]; 8];
    for (i, p) in tri.into_iter().enumerate() {
        poly[i] = p.map(|v| i128::from(v) * Q);
    }
    let mut n = 3;
    for (axis, bound, sign) in [(0, x, 1), (0, x + 1, -1), (2, z, 1), (2, z + 1, -1)] {
        let old = poly;
        let count = n;
        n = 0;
        let distance = |p: [i128; 3]| (p[axis] - i128::from(bound) * Q) * sign;
        for i in 0..count {
            let a = old[i];
            let b = old[(i + 1) % count];
            let da = distance(a);
            let db = distance(b);
            if da >= 0 {
                poly[n] = a;
                n += 1
            }
            if (da > 0 && db < 0) || (da < 0 && db > 0) {
                poly[n] = std::array::from_fn(|k| (b[k] * da - a[k] * db) / (da - db));
                n += 1;
            }
        }
        if n == 0 {
            return None;
        }
    }
    let ys = poly[..n].iter().map(|p| p[1]);
    Some((
        ys.clone().min()?.div_euclid(Q) as i32,
        (ys.max()? + Q - 1).div_euclid(Q) as i32,
    ))
}
type Floors = BTreeMap<Point, Area>;
type Ceilings = BTreeMap<Point, i32>;
type Owners = BTreeMap<Point, u64>;
type Spans = (Floors, Ceilings, Owners);
fn voxelize(key: Tile, cfg: Settings, geometry: &[Geometry]) -> Spans {
    raster(key, cfg, geometry.iter().map(|&g| (0, g)))
}
fn raster(key: Tile, cfg: Settings, geometry: impl Iterator<Item = (u64, Geometry)>) -> Spans {
    let mut owners = Owners::new();
    let mut cols = BTreeMap::<Tile, Column>::new();
    assert!(key.iter().all(|n| n.unsigned_abs() <= 1000000));
    let origin = key.map(|n| n * SIZE);
    for (owner, g) in geometry {
        let (lo, hi) = match g {
            Geometry::Collider { min, max, .. } => (min, max),
            Geometry::Triangle(t, _) => (
                std::array::from_fn(|i| t.iter().map(|p| p[i]).min().unwrap()),
                std::array::from_fn(|i| t.iter().map(|p| p[i]).max().unwrap()),
            ),
        };
        assert!(lo.iter().chain(&hi).all(|v| v.unsigned_abs() <= 16000000));
        if matches!(g, Geometry::Collider { .. }) && (0..3).any(|i| lo[i] >= hi[i]) {
            continue;
        }
        let range = |i: usize, j: usize| {
            lo[i].max(origin[j] - cfg.radius)
                ..hi[i].max(lo[i] + 1).min(origin[j] + SIZE + cfg.radius)
        };
        for x in range(0, 0) {
            for z in range(2, 1) {
                let col = cols.entry([x, z]).or_default();
                let (y, area) = match g {
                    Geometry::Collider { min, max, top } => {
                        col.solids.push((min[1], max[1]));
                        (max[1], top)
                    }
                    Geometry::Triangle([a, b, c], area) => {
                        let Some((bottom, top)) = span([a, b, c], x, z) else {
                            continue;
                        };
                        let normal = |i: usize, j: usize| {
                            (b[i] as i128 - a[i] as i128) * (c[j] as i128 - a[j] as i128)
                                - (b[j] as i128 - a[j] as i128) * (c[i] as i128 - a[i] as i128)
                        };
                        let up = normal(2, 0);
                        if up <= 0
                            || (normal(1, 2).pow(2) + normal(0, 1).pow(2)) * 10000
                                > (up * cfg.grade_percent as i128).pow(2)
                        {
                            col.solids.push((bottom, top.max(bottom + 1)));
                            continue;
                        }
                        col.solids.push((bottom.min(top - 1), top));
                        // Only place feet inside the projected face. A single
                        // corner touching a column cannot support an agent.
                        if [(a, b), (b, c), (c, a)].iter().any(|&(u, v)| {
                            i64::from(v[0] - u[0]) * i64::from(2 * (z - u[2]) + 1)
                                > i64::from(v[2] - u[2]) * i64::from(2 * (x - u[0]) + 1)
                        }) {
                            continue;
                        }
                        (top, Some(area))
                    }
                };
                if let Some(a) = area {
                    if owner != 0 {
                        owners
                            .entry([x, y, z])
                            .and_modify(|old| *old = (*old).min(owner))
                            .or_insert(owner);
                    }
                    col.floors
                        .entry(y)
                        .and_modify(|old| {
                            old.layers |= a.layers;
                            old.travel = old.travel.max(a.travel);
                            old.enter = old.enter.max(a.enter);
                        })
                        .or_insert(a);
                }
            }
        }
    }
    let mut cells = BTreeMap::new();
    let mut ceilings = Ceilings::new();
    for ([x, z], col) in cols {
        for (y, a) in col.floors {
            if !col
                .solids
                .iter()
                .any(|&(bottom, top)| bottom < y + cfg.height && top > y)
            {
                cells.insert([x, y, z], a);
                if let Some(roof) = col
                    .solids
                    .iter()
                    .filter(|&&(lo, _)| lo >= y)
                    .map(|s| s.0)
                    .min()
                {
                    ceilings.insert([x, y, z], roof);
                }
            }
        }
    }
    // Peel one boundary ring at a time. Compare adjacent steps so that
    // clearance follows a slope even when the radius exceeds climb.
    for _ in 0..cfg.radius {
        let r = 1;
        cells = cells
            .iter()
            .filter(|&(&p, _)| {
                (-r..=r).all(|dx| {
                    (-r..=r).all(|dz| {
                        let [x, y, z] = p;
                        (y - cfg.climb..=y + cfg.climb).any(|h| {
                            let q = [x + dx, h, z + dz];
                            let required = y.max(h) + cfg.height;
                            cells.contains_key(&q)
                                && [p, q]
                                    .iter()
                                    .all(|s| ceilings.get(s).is_none_or(|&roof| roof >= required))
                        })
                    })
                })
            })
            .map(|(&p, &a)| (p, a))
            .collect();
    }
    cells.retain(|&p, _| tile(p) == key);
    ceilings.retain(|p, _| cells.contains_key(p));
    owners.retain(|p, _| cells.contains_key(p));
    (cells, ceilings, owners)
}
#[derive(Default)]
struct Chunk {
    owners: Owners,
    input: Option<Vec<Geometry>>,
    flat: Option<i32>,
    ceilings: Ceilings,
    cells: BTreeMap<Point, Area>,
    polys: Vec<Polygon>,
}
impl Chunk {
    fn build((cells, ceilings, owners): Spans) -> Self {
        let mut remaining = cells.clone();
        let mut polys = Vec::new();
        let mut region = 0;
        while let Some((start, area)) = remaining.pop_first() {
            let owner = owners.get(&start);
            let mut pending = vec![start];
            let mut component = BTreeSet::new();
            while let Some(p) = pending.pop() {
                component.insert(p);
                for q in edges(p) {
                    if remaining.get(&q) == Some(&area) && owners.get(&q) == owner {
                        remaining.remove(&q);
                        pending.push(q)
                    }
                }
            }
            // Partition each horizontal region into convex rectangular contours.
            while let Some(&[x, y, z]) = component.first() {
                let mut end = x + 1;
                while component.contains(&[end, y, z]) {
                    end += 1
                }
                let mut row = z;
                while (x..end).all(|i| component.contains(&[i, y, row])) {
                    for i in x..end {
                        component.remove(&[i, y, row]);
                    }
                    row += 1;
                }
                polys.push(Polygon {
                    contour: [[x, y, z], [end, y, z], [end, y, row], [x, y, row]],
                    area,
                    region,
                    owner: owner.copied().unwrap_or(0),
                });
            }
            region += 1;
        }
        let flat = cells
            .keys()
            .next()
            .map(|p| p[1])
            .filter(|y| cells.keys().all(|p| p[1] == *y));
        Self {
            owners,
            flat,
            input: None,
            cells,
            polys,
            ceilings,
        }
    }
}
type Frontier = BinaryHeap<Reverse<(u64, Reverse<u64>, Point)>>;
#[derive(Default)]
struct Query {
    heap: Frontier,
    #[allow(
        clippy::disallowed_types,
        reason = "point lookups only, heap orders all traversal"
    )]
    best: std::collections::HashMap<Point, (u64, Point, Option<u64>)>,
    steps: Vec<(Point, Option<u64>)>,
}
thread_local! {static QUERY:std::cell::RefCell<Query>=Default::default();}

/// Tiled walkable floors, fallback cells and links used for path queries and agent steering.
pub struct NavigationRegion {
    generation: std::sync::Arc<()>,
    jobs: jobs::Jobs,
    cfg: Settings,
    tiles: BTreeMap<Tile, Chunk>,
    /// Traversals considered alongside ordinary steps when searching this map.
    pub links: Vec<Link>,
    fallback: BTreeMap<Point, Area>,
}
impl NavigationRegion {
    /// Creates an empty map with fixed bake settings.
    ///
    /// # Panics
    /// Panics if height, climb, radius or grade is outside the ranges in [`Settings`].
    pub fn new(cfg: Settings) -> Self {
        assert!(cfg.valid());
        Self {
            generation: Default::default(),
            jobs: Default::default(),
            cfg,
            tiles: BTreeMap::new(),
            links: vec![],
            fallback: BTreeMap::new(),
        }
    }
    /// Whether the XZ tile is loaded, even if the specific floor cell is blocked.
    pub fn baked(&self, point: Point) -> bool {
        self.tiles.contains_key(&tile(point))
    }
    /// Discards a tile and invalidates its pending bake, exposing any fallback cells there.
    pub fn unload(&mut self, key: Tile) {
        self.jobs.invalidate(key);
        std::sync::Arc::make_mut(&mut self.generation);
        self.tiles.remove(&key);
    }
    /// Include all geometry within the erosion radius of the tile border.
    ///
    /// # Panics
    /// Tile indices must be within ±1,000,000 and geometry coordinates within ±16,000,000.
    pub fn rebake(&mut self, key: Tile, geometry: &[Geometry]) {
        self.jobs.invalidate(key);
        if self.tiles.get(&key).and_then(|t| t.input.as_deref()) == Some(geometry) {
            return;
        }
        let mut chunk = Chunk::build(voxelize(key, self.cfg, geometry));
        chunk.input = Some(geometry.to_vec());
        std::sync::Arc::make_mut(&mut self.generation);
        self.tiles.insert(key, chunk);
    }
    /// Associate each piece of geometry with a stable author-supplied region ID.
    ///
    /// # Panics
    /// Tile indices must be within ±1,000,000 and geometry coordinates within ±16,000,000.
    pub fn rebake_regions(&mut self, key: Tile, geometry: &[(u64, Geometry)]) {
        self.jobs.invalidate(key);
        std::sync::Arc::make_mut(&mut self.generation);
        self.tiles.insert(
            key,
            Chunk::build(raster(key, self.cfg, geometry.iter().copied())),
        );
    }
    /// Finds the smallest nonzero owner at a walkable cell, zero if untagged, or `None` without a floor.
    pub fn owner(&self, p: Point) -> Option<u64> {
        self.area(p)?;
        Some(
            self.tiles
                .get(&tile(p))
                .and_then(|t| t.owners.get(&p))
                .copied()
                .unwrap_or(0),
        )
    }
    /// Iterates rectangular patches in loaded tiles, excluding fallback cells.
    pub fn polygons(&self) -> impl Iterator<Item = &Polygon> {
        self.tiles.values().flat_map(|c| &c.polys)
    }
    /// Writes fallback cells at the origin's Y in X-first rows advancing along Z.
    /// True opens a default floor and false removes it, with loaded tiles taking precedence.
    ///
    /// # Panics
    /// Width must be positive. Absolute origin coordinates, occupied row width and row count must each be at most 16,000,000.
    pub fn set_mask(&mut self, origin: Point, width: usize, mask: &[bool]) {
        std::sync::Arc::make_mut(&mut self.generation);
        assert!(width > 0 && origin.iter().all(|n| n.unsigned_abs() <= 16000000));
        assert!(mask.len().min(width) <= 16000000 && mask.len().div_ceil(width) <= 16000000);
        for (i, &open) in mask.iter().enumerate() {
            let p = [
                origin[0] + (i % width) as i32,
                origin[1],
                origin[2] + (i / width) as i32,
            ];
            if open {
                self.fallback.insert(p, Area::default());
            } else {
                self.fallback.remove(&p);
            }
        }
    }
    /// Looks up an exact floor cell, using fallback only in unloaded tiles and yielding `None` for blocked space.
    pub fn area(&self, p: Point) -> Option<Area> {
        self.tiles
            .get(&tile(p))
            .map_or(&self.fallback, |c| &c.cells)
            .get(&p)
            .copied()
    }
    /// Project a point to a cell within a bounded search radius. Ties use XYZ
    /// order, including across a tile boundary.
    pub fn nearest(&self, point: Point, radius: u32, layers: u32) -> Option<Point> {
        let distance = |p: Point| {
            p.into_iter()
                .zip(point)
                .map(|(a, b)| u128::from(a.abs_diff(b)).pow(2))
                .sum::<u128>()
        };
        self.cells()
            .chain(self.fallback.keys().copied().filter(|&p| !self.baked(p)))
            .filter(|&p| {
                distance(p) <= u128::from(radius).pow(2)
                    && self.area(p).is_some_and(|a| a.layers & layers != 0)
            })
            .min_by_key(|&p| (distance(p), p))
    }
    fn clear(&self, a: Point, b: Point) -> bool {
        let [mut x, y, mut z] = a;
        if y != b[1] {
            return false;
        }
        let area = self.area(a);
        let dx = x.abs_diff(b[0]) as i64;
        let dz = z.abs_diff(b[2]) as i64;
        let sx = (b[0] - x).signum();
        let sz = (b[2] - z).signum();
        let (mut i, mut j) = (0, 0);
        while i < dx || j < dz {
            let diff = (2 * i + 1) * dz - (2 * j + 1) * dx;
            if diff == 0 && (self.area([x + sx, y, z]) != area || self.area([x, y, z + sz]) != area)
            {
                return false;
            }
            if diff <= 0 {
                x += sx;
                i += 1
            }
            if diff >= 0 {
                z += sz;
                j += 1
            }
            if self.area([x, y, z]) != area {
                return false;
            }
        }
        true
    }
    /// Finds a least-cost path between exact cells on the allowed layers, or `None` if either endpoint is unavailable or unreachable.
    pub fn path(&self, start: Point, end: Point, layers: u32) -> Option<Path> {
        QUERY.with_borrow_mut(|pool| {
            let cost = self.search(start, end, layers, pool)?;
            self.simplify(start, cost, &pool.steps)
        })
    }
    fn search(&self, start: Point, end: Point, layers: u32, pool: &mut Query) -> Option<u64> {
        if self.area(start)?.layers & layers == 0 || self.area(end)?.layers & layers == 0 {
            return None;
        }
        let mut outgoing = BTreeMap::<Point, Vec<(u64, Point, u32)>>::new();
        for l in &self.links {
            if l.layers & layers == 0 {
                continue;
            }
            outgoing
                .entry(l.from)
                .or_default()
                .push((l.id, l.to, l.cost));
            if l.both {
                outgoing
                    .entry(l.to)
                    .or_default()
                    .push((l.id, l.from, l.cost));
            }
        }
        for links in outgoing.values_mut() {
            links.sort_unstable();
        }
        let Query { best, heap, steps } = pool;
        best.clear();
        heap.clear();
        steps.clear();
        best.insert(start, (0, start, None));
        // A cheap link can undercut Manhattan distance. Disable the heuristic
        // when links exist to preserve optimality.
        let estimate = |p: Point| {
            if self.links.is_empty() {
                u64::from(p[0].abs_diff(end[0])) + u64::from(p[2].abs_diff(end[2]))
            } else {
                0
            }
        };
        heap.push(Reverse((estimate(start), Reverse(0), start)));
        while let Some(Reverse((_, Reverse(cost), p))) = heap.pop() {
            if p == end {
                break;
            }
            if cost != best[&p].0 {
                continue;
            }
            let current = self.area(p)?;
            let mut visit = |q: Point, link: Option<(u64, u32)>| {
                let Some(area) = self.area(q).filter(|a| a.layers & layers != 0) else {
                    return;
                };
                let next = cost
                    + link.map_or(area.travel.max(1), |(_, c)| c) as u64
                    + if area != current {
                        area.enter as u64
                    } else {
                        0
                    };
                if best.get(&q).is_none_or(|&old| next < old.0) {
                    best.insert(q, (next, p, link.map(|(id, _)| id)));
                    heap.push(Reverse((next + estimate(q), Reverse(next), q)));
                }
            };
            for [x, y, z] in edges(p) {
                let climb = if self
                    .tiles
                    .get(&tile([x, y, z]))
                    .is_some_and(|c| c.flat == Some(y))
                {
                    0
                } else {
                    self.cfg.climb
                };
                for h in y - climb..=y + climb {
                    let q = [x, h, z];
                    if y == h
                        || [p, q].iter().all(|s| {
                            self.tiles
                                .get(&tile(*s))
                                .and_then(|t| t.ceilings.get(s))
                                .is_none_or(|&roof| roof >= y.max(h) + self.cfg.height)
                        })
                    {
                        visit(q, None)
                    }
                }
            }
            if let Some(links) = outgoing.get(&p) {
                for &(id, q, price) in links {
                    visit(q, Some((id, price)));
                }
            }
        }
        let cost = best.get(&end)?.0;
        let mut p = end;
        while p != start {
            let (_, q, id) = best[&p];
            steps.push((p, id));
            p = q
        }
        steps.reverse();
        Some(cost)
    }
    fn simplify(&self, start: Point, cost: u64, steps: &[(Point, Option<u64>)]) -> Option<Path> {
        let mut points = vec![start];
        let mut links = vec![];
        let mut i = 0;
        while i < steps.len() {
            let (q, id) = steps[i];
            if let Some(id) = id {
                links.push((points.len() - 1, id));
                points.push(q);
                i += 1;
                continue;
            }
            // Never smooth across a link, step or cost boundary. Probe the
            // end of each flat run first so long open corridors stay linear.
            let origin = *points.last()?;
            let mut end = i + 1;
            if q[1] == origin[1] && self.area(q) == self.area(origin) {
                while end < steps.len()
                    && steps[end].1.is_none()
                    && steps[end].0[1] == origin[1]
                    && self.area(steps[end].0) == self.area(origin)
                {
                    end += 1;
                }
                if !self.clear(origin, steps[end - 1].0) {
                    let mut hi = end;
                    end = i + 1;
                    while hi > end + 1 {
                        let mid = (end + hi) / 2;
                        if self.clear(origin, steps[mid - 1].0) {
                            end = mid
                        } else {
                            hi = mid
                        }
                    }
                }
            }
            points.push(steps[end - 1].0);
            i = end;
        }
        Some(Path {
            points,
            links,
            cost,
        })
    }
    /// Iterates walkable floor cells in baked tiles, excluding the fallback mask.
    pub fn cells(&self) -> impl Iterator<Item = Point> + '_ {
        self.tiles.values().flat_map(|t| t.cells.keys().copied())
    }
}
