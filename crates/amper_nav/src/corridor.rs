//! Rectangular polygon portals. Coordinates are in subcells so edge centres
//! and funnel corners survive without rounding into the adjacent wall.
use super::*;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
/// How [`NavigationRegion::query`] places waypoints between connected polygons.
pub enum Postprocess {
    /// Tighten a path through successive portals and keep corners where the path must turn.
    CorridorFunnel,
    /// Visit the midpoint of each crossed portal.
    EdgeCentered,
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
/// Traversal required between consecutive [`Route`] points.
pub enum Segment {
    /// Walk across an ordinary floor.
    Region(
        /// Authored owner ID, or zero for untagged ground.
        u64,
    ),
    /// Use a game-controlled traversal.
    Link(
        /// ID of the crossed link.
        u64,
    ),
}
#[derive(Clone, Debug, PartialEq, Eq)]
/// Postprocessed path with traversal metadata for each leg.
pub struct Route {
    /// XYZ waypoints in subcells, with [`UNITS`] per voxel.
    pub points: Vec<Point>,
    /// One entry per segment from `points[i]` to `points[i + 1]`.
    pub segments: Vec<Segment>,
    /// Search cost before portal processing, independent of waypoint count.
    pub cost: u64,
}
impl Route {
    fn append(&mut self, p: Point, s: Segment) {
        if self.points.last() != Some(&p) {
            self.points.push(p);
            self.segments.push(s);
        }
    }
}
type Portal = [Point; 2];
fn center([x, y, z]: Point) -> Point {
    [x * UNITS + UNITS / 2, y * UNITS, z * UNITS + UNITS / 2]
}
fn turn(a: Point, b: Point, c: Point) -> i64 {
    i64::from(b[0] - a[0]) * i64::from(c[2] - a[2])
        - i64::from(b[2] - a[2]) * i64::from(c[0] - a[0])
}
fn midpoint([a, b]: Portal) -> Point {
    std::array::from_fn(|i| a[i] + (b[i] - a[i]) / 2)
}
fn flush(
    route: &mut Route,
    portals: &mut Vec<Portal>,
    end: Point,
    region: Segment,
    mode: Postprocess,
) {
    if mode == Postprocess::EdgeCentered {
        for edge in portals.drain(..) {
            route.append(midpoint(edge), region);
        }
    } else {
        portals.push([end, end]);
        let mut apex = *route.points.last().unwrap();
        let (mut left, mut right) = (apex, apex);
        let (mut l, mut r) = (0, 0);
        let mut i = 0;
        // Narrow both rays until one crosses the other. Pivot on the
        // opposite endpoint and replay subsequent portals from that corner.
        while i < portals.len() {
            let [a, b] = portals[i];
            if turn(apex, right, b) >= 0 {
                if right == apex || turn(apex, left, b) < 0 {
                    right = b;
                    r = i;
                } else {
                    apex = left;
                    route.append(apex, region);
                    right = apex;
                    i = l + 1;
                    continue;
                }
            }
            if turn(apex, left, a) <= 0 {
                if left == apex || turn(apex, right, a) > 0 {
                    left = a;
                    l = i;
                } else {
                    apex = right;
                    route.append(apex, region);
                    left = apex;
                    i = r + 1;
                    continue;
                }
            }
            i += 1;
        }
        portals.clear();
    }
    route.append(end, region);
}

impl NavigationRegion {
    fn rectangle(&self, p: Point) -> [Point; 2] {
        if let Some(chunk) = self.tiles.get(&tile(p)) {
            for poly in &chunk.polys {
                let [a, _, b, _] = poly.contour;
                if p[1] == a[1] && (a[0]..b[0]).contains(&p[0]) && (a[2]..b[2]).contains(&p[2]) {
                    return [a, b];
                }
            }
        }
        [p, [p[0] + 1, p[1], p[2] + 1]]
    }
    fn portal(&self, p: Point, q: Point) -> Option<Portal> {
        let [a, b] = self.rectangle(p);
        let [c, d] = self.rectangle(q);
        if a == c && b == d {
            return None;
        }
        let mut lo = std::array::from_fn(|i| a[i].max(c[i]) * UNITS);
        let mut hi = std::array::from_fn(|i| b[i].min(d[i]) * UNITS);
        let axis = if p[0] == q[0] { 0 } else { 2 };
        lo[axis] += 1;
        hi[axis] -= 1;
        Some(if turn(center(p), center(q), lo) > 0 {
            [lo, hi]
        } else {
            [hi, lo]
        })
    }
    /// Searches between voxel cells on the selected layers and builds a subcell route. Yields `None` if either endpoint is unavailable or unreachable.
    pub fn query(&self, start: Point, end: Point, layers: u32, mode: Postprocess) -> Option<Route> {
        QUERY.with_borrow_mut(|pool| {
            let cost = self.search(start, end, layers, pool)?;
            let mut route = Route {
                points: vec![center(start)],
                segments: vec![],
                cost,
            };
            let mut portals = vec![];
            let mut p = start;
            let mut region = Segment::Region(self.owner(p)?);
            for &(q, link) in &pool.steps {
                let next = Segment::Region(self.owner(q)?);
                if link.is_some() || q[1] != p[1] {
                    flush(&mut route, &mut portals, center(p), region, mode);
                    route.append(center(q), link.map_or(next, Segment::Link));
                } else if let Some(edge) = self.portal(p, q) {
                    if next != region || self.area(p) != self.area(q) {
                        flush(&mut route, &mut portals, midpoint(edge), region, mode);
                    } else if mode == Postprocess::CorridorFunnel {
                        // Give the gate a one-subcell lip on each side. A
                        // taut segment along a polygon's exclusive upper edge
                        // would otherwise lie in the blocked neighbouring cell.
                        for side in [-1, 1] {
                            portals.push(
                                edge.map(|v| std::array::from_fn(|i| v[i] + side * (q[i] - p[i]))),
                            );
                        }
                    } else {
                        portals.push(edge);
                    }
                }
                region = next;
                p = q;
            }
            flush(&mut route, &mut portals, center(end), region, mode);
            Some(route)
        })
    }
}
