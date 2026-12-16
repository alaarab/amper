//! A point or direction on the ground plane. Do not "simplify" the arithmetic: the order of
//! operations is part of the deterministic contract.

use crate::det;
use core::ops::{Add, Div, Mul, Neg, Sub};

/// A point or direction on the ground plane. The field order and every operation match the
/// rules contract, so do not substitute `glam` vectors inside a step.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Vec2 {
    /// First ground coordinate, corresponding to world X.
    pub x: f32,
    /// Second ground coordinate, corresponding to world Z.
    pub y: f32,
}

impl Vec2 {
    /// The ground origin or a displacement of zero length.
    pub const ZERO: Vec2 = Vec2 { x: 0.0, y: 0.0 };

    /// Stores world X and Z in `x` and `y` respectively, without normalization.
    #[inline]
    pub const fn new(x: f32, y: f32) -> Self {
        Vec2 { x, y }
    }

    /// `X * X + Y * Y`.
    #[inline]
    pub fn length_sq(self) -> f32 {
        self.x * self.x + self.y * self.y
    }

    /// `MathF.Sqrt(X * X + Y * Y)`.
    #[inline]
    pub fn length(self) -> f32 {
        det::sqrt(self.x * self.x + self.y * self.y)
    }

    /// Unit-length copy, or zero when the length is 1e-6 or less.
    #[inline]
    pub fn normalized(self) -> Self {
        let len = self.length();
        if len > 1e-6 {
            Vec2::new(self.x / len, self.y / len)
        } else {
            Vec2::ZERO
        }
    }

    /// Shortens vectors exceeding a nonnegative maximum length while preserving direction.
    #[inline]
    pub fn clamp_length(self, max: f32) -> Self {
        let len_sq = self.length_sq();
        if len_sq <= max * max {
            return self;
        }
        let scale = max / det::sqrt(len_sq);
        Vec2::new(self.x * scale, self.y * scale)
    }

    /// Turned 90 degrees counter-clockwise.
    #[inline]
    pub fn perp(self) -> Self {
        Vec2::new(-self.y, self.x)
    }

    /// Turns the vector by the given radians, with positive angles rotating positive X toward positive Y.
    #[inline]
    pub fn rotated(self, radians: f32) -> Self {
        let c = det::cos(radians);
        let s = det::sin(radians);
        Vec2::new(self.x * c - self.y * s, self.x * s + self.y * c)
    }

    /// Scalar product of the two vectors, equal to the signed projection onto `b` when `b` is a unit vector.
    #[inline]
    pub fn dot(a: Vec2, b: Vec2) -> f32 {
        let x = a.x * b.x;
        let y = a.y * b.y;
        x + y
    }

    /// Straight-line separation of two ground points in their original units.
    #[inline]
    pub fn distance(a: Vec2, b: Vec2) -> f32 {
        (a - b).length()
    }

    /// Checks that neither component is infinite or NaN.
    #[inline]
    pub fn is_finite(self) -> bool {
        self.x.is_finite() && self.y.is_finite()
    }
}

impl Add for Vec2 {
    type Output = Vec2;
    #[inline]
    fn add(self, b: Vec2) -> Vec2 {
        Vec2::new(self.x + b.x, self.y + b.y)
    }
}
impl Sub for Vec2 {
    type Output = Vec2;
    #[inline]
    fn sub(self, b: Vec2) -> Vec2 {
        Vec2::new(self.x - b.x, self.y - b.y)
    }
}
impl Neg for Vec2 {
    type Output = Vec2;
    #[inline]
    fn neg(self) -> Vec2 {
        Vec2::new(-self.x, -self.y)
    }
}
impl Mul<f32> for Vec2 {
    type Output = Vec2;
    #[inline]
    fn mul(self, s: f32) -> Vec2 {
        Vec2::new(self.x * s, self.y * s)
    }
}
impl Div<f32> for Vec2 {
    type Output = Vec2;
    #[inline]
    fn div(self, s: f32) -> Vec2 {
        Vec2::new(self.x / s, self.y / s)
    }
}
