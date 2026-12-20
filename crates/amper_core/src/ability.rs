//! Closed ground-plane shapes. Tangency counts, including the inside of a ring.
//! Use finite coordinates and nonnegative radii, with inner <= outer.
//! Integer inputs use one common scale (for example centimetres). Coordinates
//! and offsets are i32 pairs. Radii are u32. Coordinates widen to i128 before subtraction.
use crate::{Tick, Vec2};
use core::ops::{Add, Mul, Sub};

/// Closed area of effect on the ground plane, with positions and radii in a common unit.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Footprint<P = Vec2, S = f32> {
    /// Filled circle including its circumference.
    Disc {
        /// Ground point from which distance is measured.
        center: P,
        /// Nonnegative distance to the outer edge.
        radius: S,
    },
    /// Band between two concentric circles, including both boundaries.
    Ring {
        /// Shared origin of the inner and outer circles.
        center: P,
        /// Nonnegative radius of the excluded interior.
        inner: S,
        /// Maximum included distance from the center, at least the inner radius.
        outer: S,
    },
    /// Counterclockwise sector between equal-length, nonzero offsets.
    /// Opposite arms give a semicircle. Use Disc for a full turn.
    Cone {
        /// Sector apex and origin of both offsets.
        center: P,
        /// Offset from the apex to the start of the arc. Its magnitude sets the sector radius.
        start: P,
        /// Equal-length offset ending the counterclockwise sweep.
        end: P,
    },
    /// Segment with round caps, including a disc for a stationary line.
    Line {
        /// Center of the starting cap and origin for query ordering.
        from: P,
        /// Center of the ending cap.
        to: P,
        /// Nonnegative half-width and cap radius.
        radius: S,
    },
    /// Perpendicular half-axis vectors from the centre to adjacent sides.
    Box {
        /// Intersection of the two half-axes.
        center: P,
        /// Offset from the center to the midpoint of the front side.
        forward: P,
        /// Offset to the midpoint of the right side, perpendicular to the forward offset.
        right: P,
    },
}

/// Integer area with signed coordinate pairs and unsigned radii in the same fixed unit.
pub type IntFootprint = Footprint<[i32; 2], u32>;
/// A circular candidate for footprint queries and swept hits.
#[derive(Clone, Copy, Debug)]
pub struct Target<P = Vec2, S = f32> {
    /// Caller-assigned identifier used to break equal-distance or equal-time ties.
    pub id: u64,
    /// Ground position of the candidate disc.
    pub center: P,
    /// Nonnegative extent in the same units as the querying shape.
    pub radius: S,
}
/// Circular target in the same integer units as [`IntFootprint`].
pub type IntTarget = Target<[i32; 2], u32>;

trait Wide:
    Copy + PartialOrd + Default + Add<Output = Self> + Sub<Output = Self> + Mul<Output = Self>
{
    fn square_le_product(x: Self, a: Self, b: Self) -> bool;
}
impl Wide for f64 {
    fn square_le_product(x: Self, a: Self, b: Self) -> bool {
        x * x <= a * b
    }
}
impl Wide for i128 {
    fn square_le_product(x: Self, a: Self, b: Self) -> bool {
        // Squaring a cross product can exceed 128 bits. Compare high
        // and low halves of each unsigned product in that case.
        fn product(a: u128, b: u128) -> (u128, u128) {
            if let Some(low) = a.checked_mul(b) {
                return (0, low);
            }
            let mask = u128::from(u64::MAX);
            let (ah, al) = (a >> 64, a & mask);
            let (bh, bl) = (b >> 64, b & mask);
            // Geometry operands are below 2^68, so the middle sum fits.
            let middle = ah * bl + al * bh + ((al * bl) >> 64);
            (
                ah * bh + (middle >> 64),
                (middle << 64) | ((al * bl) & mask),
            )
        }
        product(x.unsigned_abs(), x.unsigned_abs()) <= product(a as u128, b as u128)
    }
}
#[derive(Clone, Copy)]
struct V<T>(T, T);
impl<T: Wide> V<T> {
    fn sub(self, b: Self) -> Self {
        Self(self.0 - b.0, self.1 - b.1)
    }
    fn add(self, b: Self) -> Self {
        Self(self.0 + b.0, self.1 + b.1)
    }
    fn dot(self, b: Self) -> T {
        self.0 * b.0 + self.1 * b.1
    }
    fn cross(self, b: Self) -> T {
        self.0 * b.1 - self.1 * b.0
    }
    fn sq(self) -> T {
        self.dot(self)
    }
    // Compare squared distances without dividing or rounding a projection.
    fn near(self, a: Self, b: Self, r: T) -> bool {
        let d = b.sub(a);
        let p = self.sub(a);
        let t = p.dot(d);
        if t <= T::default() {
            p.sq() <= r * r
        } else if t >= d.sq() {
            self.sub(b).sq() <= r * r
        } else {
            let h = p.cross(d);
            T::square_le_product(h, r * r, d.sq())
        }
    }
}

impl<P: Copy, S: Copy> Footprint<P, S> {
    fn origin(self) -> P {
        match self {
            Self::Line { from, .. } => from,
            Self::Disc { center, .. }
            | Self::Ring { center, .. }
            | Self::Cone { center, .. }
            | Self::Box { center, .. } => center,
        }
    }
    fn overlaps<T: Wide>(self, point: P, r: T, v: impl Fn(P) -> V<T>, s: impl Fn(S) -> T) -> bool {
        let z = T::default();
        let p = v(point).sub(v(self.origin()));
        let within = |radius: T| p.sq() <= (radius + r) * (radius + r);
        match self {
            Self::Disc { radius, .. } => within(s(radius)),
            Self::Ring { inner, outer, .. } => {
                within(s(outer)) && (r >= s(inner) || p.sq() >= (s(inner) - r) * (s(inner) - r))
            }
            Self::Line { from, to, radius } => p.near(V(z, z), v(to).sub(v(from)), s(radius) + r),
            Self::Cone { start, end, .. } => {
                let (a, b) = (v(start), v(end));
                let left = a.cross(p) >= z;
                let right = p.cross(b) >= z;
                let between = if a.cross(b) == z && a.dot(b) > z {
                    false
                } else if a.cross(b) < z {
                    left || right
                } else {
                    left && right
                };
                // (|p| - |a|) <= r. Square only after checking the sign.
                let excess = p.sq() - a.sq() - r * r;
                let twice = a.sq() + a.sq();
                let radial = excess <= z || T::square_le_product(excess, twice + twice, r * r);
                (between && radial) || p.near(V(z, z), a, r) || p.near(V(z, z), b, r)
            }
            Self::Box { forward, right, .. } => {
                let (a, b) = (v(forward), v(right));
                if a.sq() == z || b.sq() == z {
                    let axis = a.add(b);
                    return p.near(V(z, z).sub(axis), axis, r);
                }
                // Fold into the nearest quadrant and check the two adjacent edges.
                let face = |u: V<T>| if p.dot(u) < z { V(z, z).sub(u) } else { u };
                let (a, b) = (face(a), face(b));
                (p.dot(a) <= a.sq() && p.dot(b) <= b.sq())
                    || p.near(a.sub(b), a.add(b), r)
                    || p.near(b.sub(a), a.add(b), r)
            }
        }
    }
}

fn float(p: Vec2) -> V<f64> {
    V(p.x.into(), p.y.into())
}
fn integer([x, y]: [i32; 2]) -> V<i128> {
    V(x.into(), y.into())
}

macro_rules! queries {
    ($p:ty,$s:ty,$v:ident,$wide:ty) => {
        impl Footprint<$p, $s> {
            /// Tests a point against the filled area, including its boundaries.
            pub fn contains(self, point: $p) -> bool {
                self.overlaps_disc(point, 0 as $s)
            }
            /// Tests whether a disc with nonnegative radius touches or intersects the area.
            pub fn overlaps_disc(self, center: $p, radius: $s) -> bool {
                self.overlaps(center, <$wide>::from(radius), $v, <$wide>::from)
            }
            /// Up to limit overlapping ids, nearest centre first (from the
            /// line start for capsules), then lowest id. Storage is O(limit).
            pub fn query(self, targets: &[Target<$p, $s>], limit: usize) -> Vec<u64> {
                let mut out = Vec::new();
                self.query_into(targets, limit, &mut out);
                out
            }

            /// Clear and refill `out` in query order. Capacity for
            /// `limit.min(targets.len())` ids suffices to avoid allocation.
            pub fn query_into(&self, targets: &[Target<$p, $s>], limit: usize, out: &mut Vec<u64>) {
                out.clear();
                if limit == 0 {
                    return;
                }
                let origin = $v(self.origin());
                let key = |t: &Target<$p, $s>| ($v(t.center).sub(origin).sq(), t.id);
                // Keep indices until selection finishes so we can compare
                // distances without allocating a second buffer.
                for (index, t) in targets.iter().enumerate() {
                    if self.overlaps_disc(t.center, t.radius) {
                        let candidate = key(t);
                        let i =
                            out.partition_point(|&index| key(&targets[index as usize]) < candidate);
                        if i < limit {
                            if out.len() == limit {
                                out.pop();
                            }
                            out.insert(i, index as u64);
                        }
                    }
                }
                for index in out {
                    *index = targets[*index as usize].id;
                }
            }
        }
    };
}
queries!(Vec2, f32, float, f64);
queries!([i32; 2], u32, integer, i128);

/// Earliest contact in `[0,1]`, including initial overlap and the final tick.
pub fn sweep_disc(from: Vec2, to: Vec2, r: f32, target: Target) -> Option<f32> {
    let p = float(target.center).sub(float(from));
    let d = float(to).sub(float(from));
    let radius = f64::from(r) + f64::from(target.radius);
    let c = p.sq() - radius * radius;
    if c <= 0. {
        return Some(0.);
    }
    if !p.near(V(0., 0.), d, radius) {
        return None;
    }
    let h = d.cross(p);
    let disc = radius * radius * d.sq() - h * h;
    Some((c / (p.dot(d) + disc.max(0.).sqrt())) as f32)
}

/// Integer hit fractions are rounded up in units of 2^-24.
pub const FRACTION_ONE: u32 = 1 << 24;
/// Finds first contact along the segment, rounded up in units of 1/[`FRACTION_ONE`]. Initial overlap gives zero and a miss gives `None`.
pub fn sweep_disc_int(from: [i32; 2], to: [i32; 2], r: u32, target: IntTarget) -> Option<u32> {
    let p = integer(target.center).sub(integer(from));
    let d = integer(to).sub(integer(from));
    let radius = i128::from(r) + i128::from(target.radius);
    if p.sq() <= radius * radius {
        return Some(0);
    }
    if !p.near(V(0, 0), d, radius) {
        return None;
    }
    // Search for the first grid step at or past entry. Once past the
    // closest approach, contact is certain even if it fell between steps.
    // Scaling coordinates before squaring keeps the sum below 2^115.
    let scale = i128::from(FRACTION_ONE);
    let radius_sq = (radius * scale).pow(2);
    let closest = p.dot(d) * scale;
    let (mut lo, mut hi) = (0, FRACTION_ONE);
    while lo < hi {
        let mid = (lo + hi) / 2;
        let t = i128::from(mid);
        let delta = V(p.0 * scale - d.0 * t, p.1 * scale - d.1 * t);
        if t * d.sq() >= closest || delta.sq() <= radius_sq {
            hi = mid;
        } else {
            lo = mid + 1;
        }
    }
    Some(lo)
}

/// Earliest (fraction, id), resolving simultaneous contacts by caller id.
pub fn first_hit(from: Vec2, to: Vec2, r: f32, targets: &[Target]) -> Option<(f32, u64)> {
    targets
        .iter()
        .filter_map(|&t| Some((sweep_disc(from, to, r, t)?, t.id)))
        .min_by(|a, b| a.0.total_cmp(&b.0).then(a.1.cmp(&b.1)))
}
/// Selects the smallest (rounded fraction, ID) from [`sweep_disc_int`], or `None` when all targets miss.
pub fn first_hit_int(
    from: [i32; 2],
    to: [i32; 2],
    r: u32,
    targets: &[IntTarget],
) -> Option<(u32, u64)> {
    targets
        .iter()
        .filter_map(|&t| Some((sweep_disc_int(from, to, r, t)?, t.id)))
        .min()
}

/// Nonwrapping tick interval during which an ability recharges.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Cooldown {
    /// Tick at which recharge began.
    pub start: Tick,
    /// First tick at which the ability is available again.
    pub ready: Tick,
}
/// Presentation values sampled by [`Cooldown::view`] for a single tick.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct CooldownView {
    /// Elapsed fraction from zero to one, reaching one only when ready.
    pub fill: f32,
    /// Remaining time rounded up to whole seconds.
    pub seconds: u32,
    /// Whether the sampled tick has reached the recharge deadline.
    pub ready: bool,
}
/// Availability of an ability with multiple uses.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Charges {
    /// Number of uses available immediately.
    pub current: u32,
    /// Capacity when fully replenished.
    pub max: u32,
    /// Tick of the next replenishment, or `None` when none is scheduled.
    pub next_ready: Option<Tick>,
}
impl Cooldown {
    /// Elapsed fraction for non-wrapping ticks. Only reaches one at ready.
    /// A zero tick rate is invalid.
    pub fn view(self, now_tick: Tick, hz: u32) -> CooldownView {
        assert!(hz > 0);
        let remaining = self.ready.saturating_sub(now_tick);
        let fill = if remaining == 0 {
            1.
        } else if now_tick <= self.start {
            0.
        } else {
            crate::det::min(
                (now_tick - self.start) as f32 / (self.ready - self.start) as f32,
                1f32.next_down(),
            )
        };
        CooldownView {
            fill,
            seconds: remaining.div_ceil(hz),
            ready: remaining == 0,
        }
    }
}

/// A press remembered for a few ticks so that one made just before an action
/// is ready fires on the first ready tick instead of being lost. Keep it in
/// the rules state (and the predicted checkpoint) and call
/// [`PressBuffer::fire`] once per tick.
///
/// ```
/// use amper_core::ability::PressBuffer;
/// let mut buffer = PressBuffer::default();
/// buffer.press(10);
/// assert!(!buffer.fire(10, false, 6)); // not ready yet: remembered
/// assert!(buffer.fire(13, true, 6)); // fires on the first ready tick
/// assert!(!buffer.fire(14, true, 6)); // once
/// ```
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub struct PressBuffer {
    pressed: Option<Tick>,
}

impl PressBuffer {
    /// Remembers a press on `tick`, replacing an earlier one.
    pub fn press(&mut self, tick: Tick) {
        self.pressed = Some(tick);
    }

    /// The tick of the remembered press.
    pub fn pressed(self) -> Option<Tick> {
        self.pressed
    }

    /// Forgets the remembered press, for example when the action is cancelled.
    pub fn clear(&mut self) {
        self.pressed = None;
    }

    /// Whether the remembered press fires on `tick`: the action is `ready`
    /// and the press is at most `window` ticks old. A fired press is
    /// forgotten, and so is one older than `window`.
    pub fn fire(&mut self, tick: Tick, ready: bool, window: Tick) -> bool {
        let Some(pressed) = self.pressed else {
            return false;
        };
        if tick.saturating_sub(pressed) > window {
            self.pressed = None;
            return false;
        }
        if ready {
            self.pressed = None;
        }
        ready
    }
}

/// One presence bit, then the press tick in 32 bits.
impl crate::wire::Wire for PressBuffer {
    const SCHEMA: u64 = crate::wire::schema_fold(&[0x5052_4553_5342_5546, 1]);

    fn write(
        &self,
        w: &mut crate::wire::BitWriter<'_>,
        _: &crate::wire::WireCx,
    ) -> Result<(), crate::wire::Full> {
        w.write_bool(self.pressed.is_some())?;
        if let Some(tick) = self.pressed {
            w.write_bits(u64::from(tick), 32)?;
        }
        Ok(())
    }

    fn read(
        r: &mut crate::wire::BitReader<'_>,
        _: &crate::wire::WireCx,
    ) -> Result<Self, crate::wire::Bad> {
        let pressed = if r.read_bool()? {
            Some(r.read_bits(32)? as Tick)
        } else {
            None
        };
        Ok(Self { pressed })
    }
}

/// A changed buffer is coded whole, as [`Wire`](crate::wire::Wire).
impl crate::wire::Delta for PressBuffer {
    const SCHEMA: u64 = crate::wire::schema_fold(&[0x5052_4553_5342_5546, 2]);

    fn same(&self, base: &Self) -> bool {
        self == base
    }

    fn write_change(
        &self,
        _: &Self,
        w: &mut crate::wire::BitWriter<'_>,
        cx: &crate::wire::WireCx,
    ) -> Result<(), crate::wire::Full> {
        crate::wire::Wire::write(self, w, cx)
    }

    fn read_change(
        _: &Self,
        r: &mut crate::wire::BitReader<'_>,
        cx: &crate::wire::WireCx,
    ) -> Result<Self, crate::wire::Bad> {
        crate::wire::Wire::read(r, cx)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn press_buffer_fires_once_on_the_first_ready_tick_within_its_window() {
        let mut buffer = PressBuffer::default();
        assert!(!buffer.fire(5, true, 6), "nothing pressed");
        buffer.press(10);
        assert!(!buffer.fire(10, false, 6));
        assert!(!buffer.fire(16, false, 6));
        assert!(buffer.fire(16, true, 6), "six ticks old still fires");
        assert_eq!(buffer.pressed(), None);

        buffer.press(20);
        assert!(!buffer.fire(27, true, 6), "seven ticks old expired");
        assert!(!buffer.fire(27, true, 6));

        buffer.press(30);
        buffer.press(32);
        assert!(!buffer.fire(37, false, 6));
        assert!(
            buffer.fire(38, true, 6),
            "the later press restarts the window"
        );
        buffer.press(40);
        buffer.clear();
        assert!(!buffer.fire(40, true, 6));
    }

    #[test]
    fn press_buffer_round_trips_on_the_wire() {
        use crate::wire::{BitReader, BitWriter, Delta, Wire, WireCx};
        let cx = WireCx::default();
        for buffer in [
            PressBuffer::default(),
            PressBuffer {
                pressed: Some(u32::MAX),
            },
        ] {
            let mut bytes = [0; 9];
            let mut w = BitWriter::new(&mut bytes);
            buffer.write(&mut w, &cx).unwrap();
            buffer
                .write_change(&PressBuffer::default(), &mut w, &cx)
                .unwrap();
            let mut r = BitReader::new(&bytes);
            assert_eq!(PressBuffer::read(&mut r, &cx).unwrap(), buffer);
            assert_eq!(
                PressBuffer::read_change(&PressBuffer::default(), &mut r, &cx).unwrap(),
                buffer
            );
        }
    }
    use Footprint::*;
    const O: Vec2 = Vec2::ZERO;
    fn v([x, y]: [i32; 2]) -> Vec2 {
        Vec2::new(x as f32, y as f32)
    }
    #[test]
    fn closed_edges_and_grid_agree() {
        let pairs: [(IntFootprint, Footprint, [i32; 2], [i32; 2]); 6] = [
            (
                Disc {
                    center: [0, 0],
                    radius: 5,
                },
                Disc {
                    center: O,
                    radius: 5.,
                },
                [3, 4],
                [3, 5],
            ),
            (
                Ring {
                    center: [0, 0],
                    inner: 3,
                    outer: 5,
                },
                Ring {
                    center: O,
                    inner: 3.,
                    outer: 5.,
                },
                [3, 0],
                [2, 0],
            ),
            (
                Cone {
                    center: [0, 0],
                    start: [5, 0],
                    end: [0, 5],
                },
                Cone {
                    center: O,
                    start: v([5, 0]),
                    end: v([0, 5]),
                },
                [3, 4],
                [3, -1],
            ),
            (
                Cone {
                    center: [0, 0],
                    start: [0, 5],
                    end: [5, 0],
                },
                Cone {
                    center: O,
                    start: v([0, 5]),
                    end: v([5, 0]),
                },
                [0, 5],
                [1, 1],
            ),
            (
                Line {
                    from: [0, 0],
                    to: [3, 4],
                    radius: 2,
                },
                Line {
                    from: O,
                    to: v([3, 4]),
                    radius: 2.,
                },
                [3, 6],
                [4, 6],
            ),
            (
                Box {
                    center: [0, 0],
                    forward: [2, 2],
                    right: [1, -1],
                },
                Box {
                    center: O,
                    forward: v([2, 2]),
                    right: v([1, -1]),
                },
                [3, 1],
                [4, 1],
            ),
        ];
        for (i, f, edge, out) in pairs {
            assert!(i.contains(edge) && f.contains(v(edge)));
            assert!(!i.contains(out) && !f.contains(v(out)));
            for x in -8..=8 {
                for y in -8..=8 {
                    for r in 0..=3 {
                        assert_eq!(
                            i.overlaps_disc([x, y], r),
                            f.overlaps_disc(v([x, y]), r as f32)
                        );
                    }
                }
            }
        }
    }
    #[test]
    fn hole_tangency_and_corners() {
        let ring = IntFootprint::Ring {
            center: [0, 0],
            inner: 4,
            outer: 6,
        };
        assert!(ring.overlaps_disc([1, 0], 3) && ring.overlaps_disc([7, 0], 1));
        assert!(!ring.overlaps_disc([0, 0], 3));
        let b = IntFootprint::Box {
            center: [0, 0],
            forward: [0, 2],
            right: [1, 0],
        };
        assert!(!b.overlaps_disc([2, 3], 1));
        assert!(b.overlaps_disc([4, 6], 5));
        let cone = IntFootprint::Cone {
            center: [0, 0],
            start: [5, 0],
            end: [0, 5],
        };
        assert!(cone.overlaps_disc([4, -2], 2));
        assert!(!cone.overlaps_disc([6, -2], 2));
    }
    #[test]
    fn bounds_ties_and_sweeps() {
        let ts = [(8, [6, 0]), (7, [4, 2]), (1, [4, -2]), (5, [9, 5])];
        let it = ts.map(|(id, center)| IntTarget {
            id,
            center,
            radius: 1,
        });
        let ft = ts.map(|(id, c)| Target {
            id,
            center: v(c),
            radius: 1.,
        });
        assert_eq!(first_hit(O, v([8, 0]), 1., &ft), Some((0.5, 1)));
        assert_eq!(
            first_hit_int([0, 0], [8, 0], 1, &it),
            Some((FRACTION_ONE / 2, 1))
        );
        let f = Footprint::Disc {
            center: O,
            radius: 5.,
        };
        assert_eq!(f.query(&ft, 2), [1, 7]);
        assert!(f.query(&ft, 0).is_empty());
        assert_eq!(
            IntFootprint::Disc {
                center: [0, 0],
                radius: 5
            }
            .query(&it, 4),
            [1, 7, 8]
        );
        assert_eq!(sweep_disc(O, O, 1., ft[0]), None);
        assert_eq!(sweep_disc(O, O, 5., ft[0]), Some(0.));
        assert_eq!(sweep_disc(O, v([4, 0]), 1., ft[0]), Some(1.));
        for x in -12..=12 {
            for y in -12..=12 {
                let a = sweep_disc(O, v([x, y]), 1., ft[0]);
                let b = sweep_disc_int([0, 0], [x, y], 1, it[0]);
                assert_eq!(a.is_some(), b.is_some());
                if let Some(t) = a {
                    assert!((t - b.unwrap() as f32 / FRACTION_ONE as f32).abs() <= 1e-7);
                }
            }
        }
    }
    #[test]
    fn warmed_query_reuses_storage() {
        let disc = IntFootprint::Disc {
            center: [0, 0],
            radius: u32::MAX,
        };
        let targets = [9, 7, 8, 1, 4].map(|id| IntTarget {
            id,
            center: [1 << 30, 0],
            radius: 0,
        });
        let mut out = Vec::with_capacity(3);
        disc.query_into(&targets, 3, &mut out);
        let storage = (out.as_ptr(), out.capacity());
        for limit in [0, 1, 3, 2, 3] {
            disc.query_into(&targets, limit, &mut out);
            assert_eq!(out, [1, 4, 7][..limit]);
            assert_eq!((out.as_ptr(), out.capacity()), storage);
        }
    }

    #[test]
    fn collapsed_shapes_are_closed_segments() {
        let o = [0, 0];
        let a = [2, 2];
        let b = IntFootprint::Box {
            center: o,
            forward: a,
            right: o,
        };
        assert!(b.contains([-2, -2]));
        assert!(!b.contains([1, -1]));
        assert!(b.overlaps_disc([0, 1], 1));
        let ray = IntFootprint::Cone {
            center: o,
            start: a,
            end: a,
        };
        assert!(!ray.contains([-1, -1]));
        assert!(ray.contains([1, 1]));
        let point = IntFootprint::Box {
            center: o,
            forward: o,
            right: o,
        };
        assert!(!point.contains(a));
        assert!(point.contains(o));
    }
    #[test]
    fn extreme_integer_segment() {
        let t = IntTarget {
            id: 1,
            center: [i32::MAX; 2],
            radius: 0,
        };
        assert_eq!(
            sweep_disc_int([i32::MIN; 2], t.center, 0, t),
            Some(FRACTION_ONE)
        );
    }
    #[test]
    fn large_coordinates_and_substep_contact() {
        let n = 1 << 30;
        let from = [-n, 0];
        let to = [n, 0];
        let target = IntTarget {
            id: 7,
            center: [n, 0],
            radius: n as u32,
        };
        assert_eq!(
            first_hit_int(from, to, 0, &[target]),
            Some((FRACTION_ONE / 2, 7))
        );
        let tangent = IntTarget {
            center: [1, n],
            ..target
        };
        assert_eq!(
            sweep_disc_int(from, to, 0, tangent),
            Some(FRACTION_ONE / 2 + 1)
        );
        let line = IntFootprint::Line {
            from,
            to,
            radius: n as u32,
        };
        assert!(line.contains([0, -n]));
        assert!(!line.contains([0, -n - 1]));
    }

    #[test]
    fn products_beyond_i128() {
        let from = [i32::MIN; 2];
        let to = [i32::MAX; 2];
        let corner = [i32::MIN, i32::MAX];
        let line = IntFootprint::Line {
            from,
            to,
            radius: 0,
        };
        assert!(!line.overlaps_disc(corner, 3_037_000_499));
        assert!(line.overlaps_disc(corner, 3_037_000_500));
        let cone = IntFootprint::Cone {
            center: from,
            start: [i32::MAX, 0],
            end: [0, i32::MAX],
        };
        assert!(!cone.overlaps_disc(to, 1));
        assert!(cone.overlaps_disc(to, u32::MAX));
    }

    #[test]
    fn ready_on_tick() {
        let c = Cooldown {
            start: 10,
            ready: 71,
        };
        assert_eq!(c.view(9, 60).fill, 0.);
        assert_eq!(c.view(10, 60).seconds, 2);
        assert_eq!(c.view(11, 60).seconds, 1);
        assert_eq!(
            c.view(71, 60),
            CooldownView {
                fill: 1.,
                seconds: 0,
                ready: true
            }
        );
        assert!(
            Cooldown {
                start: 0,
                ready: u32::MAX
            }
            .view(u32::MAX - 1, 60)
            .fill
                < 1.
        );
        assert!(Cooldown { start: 3, ready: 3 }.view(3, 1).ready);
    }
}
