//! Deterministic f32 math.
//!
//! `+ - * /` and `sqrt` are correctly rounded on x86-64, aarch64 and wasm32, and Rust never fuses
//! or reassociates them, so plain operators are safe. Everything else goes through this module:
//! - transcendentals use pure-Rust ports of the glibc algorithms or the `libm` crate;
//! - `min`, `max`, `clamp` and `round` follow .NET semantics so the C# rules can be ported
//!   bit for bit (Rust's `f32::min` does not promise which zero comes back, and `f32::round`
//!   rounds half away from zero where `MathF.Round` rounds half to even).
//!
//! The glibc ports reproduce the x86-64 FMA build on every target. See `docs/third-party.md`.

mod glibc;

#[cfg(test)]
mod glibc_tests;

/// The raw bits of an f32, as written in traces and hashes.
#[inline]
pub fn f32_bits(x: f32) -> u32 {
    x.to_bits()
}

/// Correctly rounded square root (IEEE 754 on every target).
#[inline]
pub fn sqrt(x: f32) -> f32 {
    x.sqrt()
}

/// Sine of an angle in radians, in −1 to 1 for finite input.
#[inline]
pub fn sin(x: f32) -> f32 {
    glibc::sin::sin(x)
}
/// Cosine of an angle in radians, in −1 to 1 for finite input.
#[inline]
pub fn cos(x: f32) -> f32 {
    glibc::cos::cos(x)
}
/// Tangent of an angle in radians, with NaN for infinite input.
#[inline]
pub fn tan(x: f32) -> f32 {
    glibc::tan::tan(x)
}
/// Principal arcsine in radians from −π/2 to π/2, or NaN outside the input range −1 to 1.
#[inline]
pub fn asin(x: f32) -> f32 {
    // glibc uses an LGPL contribution for its single-precision expansion.
    libm::asinf(x)
}
/// Principal arccosine in radians from zero to π, or NaN outside the input range −1 to 1.
#[inline]
pub fn acos(x: f32) -> f32 {
    glibc::acos::acos(x)
}
/// Principal arctangent in radians from −π/2 to π/2.
#[inline]
pub fn atan(x: f32) -> f32 {
    glibc::atan::atan(x)
}
/// `MathF.Atan2(y, x)`.
#[inline]
pub fn atan2(y: f32, x: f32) -> f32 {
    glibc::atan2::atan2(y, x)
}
/// Raises Euler’s number to `x`, producing positive infinity on overflow.
#[inline]
pub fn exp(x: f32) -> f32 {
    glibc::exp::exp(x)
}
/// Natural log, `MathF.Log(x)`.
#[inline]
pub fn ln(x: f32) -> f32 {
    glibc::ln::ln(x)
}
/// Raises `x` to `y`. A finite negative base with a finite noninteger exponent gives NaN.
#[inline]
pub fn pow(x: f32, y: f32) -> f32 {
    libm::powf(x, y)
}

/// `MathF.Floor`. Exact on every target.
#[inline]
pub fn floor(x: f32) -> f32 {
    libm::floorf(x)
}
/// `MathF.Ceiling`. Exact on every target.
#[inline]
pub fn ceil(x: f32) -> f32 {
    libm::ceilf(x)
}
/// `MathF.Truncate`.
#[inline]
pub fn trunc(x: f32) -> f32 {
    libm::truncf(x)
}
/// `MathF.Abs`.
#[inline]
pub fn abs(x: f32) -> f32 {
    x.abs()
}
/// `MathF.Sign`, except that NaN returns 0 instead of throwing (no NaN may reach the rules).
#[inline]
pub fn sign(x: f32) -> i32 {
    if x > 0.0 {
        1
    } else if x < 0.0 {
        -1
    } else {
        0
    }
}

/// `MathF.Round(x)`: round half to even (.NET's default `MidpointRounding.ToEven`).
#[inline]
pub fn round(x: f32) -> f32 {
    x.round_ties_even()
}

/// `MathF.Round(x, MidpointRounding.AwayFromZero)`.
#[inline]
#[allow(clippy::disallowed_methods)] // This is the rules API for midpoint rounding away from zero.
pub fn round_away(x: f32) -> f32 {
    x.round()
}

/// `MathF.Min` / `Math.Min(float, float)` on .NET Core 3.0+ (IEEE 754-2019 `minimum`):
/// NaN propagates and -0 is less than +0.
#[inline]
pub fn min(a: f32, b: f32) -> f32 {
    if a != b {
        if !a.is_nan() {
            return if a < b { a } else { b };
        }
        return a;
    }
    if a.is_sign_negative() { a } else { b }
}

/// `MathF.Max` / `Math.Max(float, float)` on .NET Core 3.0+ (IEEE 754-2019 `maximum`):
/// NaN propagates and +0 is greater than -0.
#[inline]
pub fn max(a: f32, b: f32) -> f32 {
    if a != b {
        if !a.is_nan() {
            return if b < a { a } else { b };
        }
        return a;
    }
    if b.is_sign_negative() { a } else { b }
}

/// `Math.Clamp(value, lo, hi)` for floats: plain comparisons, so NaN passes through and
/// `clamp(-0.0, 0.0, 1.0)` returns -0.0. Panics when `lo > hi`, as .NET throws.
#[inline]
pub fn clamp(value: f32, lo: f32, hi: f32) -> f32 {
    assert!(lo <= hi, "clamp: lo > hi");
    if value < lo {
        lo
    } else if value > hi {
        hi
    } else {
        value
    }
}

/// `Math.Clamp(value, lo, hi)` for ints.
#[inline]
pub fn clamp_i32(value: i32, lo: i32, hi: i32) -> i32 {
    assert!(lo <= hi, "clamp: lo > hi");
    value.clamp(lo, hi)
}

/// C# `(int)x`: truncates toward zero and, on .NET 9+, saturates (NaN becomes 0). Rust's `as`
/// does exactly this; the function exists so call sites read as a deliberate port.
#[inline]
pub fn to_i32(x: f32) -> i32 {
    x as i32
}

/// C# `float.IsFinite`.
#[inline]
pub fn is_finite(x: f32) -> bool {
    x.is_finite()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn min_max_follow_dotnet_zero_and_nan_rules() {
        assert!(min(0.0, -0.0).is_sign_negative());
        assert!(min(-0.0, 0.0).is_sign_negative());
        assert!(!max(0.0, -0.0).is_sign_negative());
        assert!(!max(-0.0, 0.0).is_sign_negative());
        assert!(min(f32::NAN, 1.0).is_nan());
        assert!(min(1.0, f32::NAN).is_nan());
        assert!(max(f32::NAN, 1.0).is_nan());
        assert!(max(1.0, f32::NAN).is_nan());
        assert_eq!(min(1.0, 2.0), 1.0);
        assert_eq!(max(1.0, 2.0), 2.0);
    }

    #[test]
    fn clamp_keeps_negative_zero_and_nan() {
        assert!(clamp(-0.0, 0.0, 1.0).is_sign_negative());
        assert!(clamp(f32::NAN, 0.0, 1.0).is_nan());
        assert_eq!(clamp(2.0, 0.0, 1.0), 1.0);
        assert_eq!(clamp(-2.0, 0.0, 1.0), 0.0);
    }

    #[test]
    fn round_is_ties_to_even() {
        assert_eq!(round(0.5), 0.0);
        assert_eq!(round(1.5), 2.0);
        assert_eq!(round(2.5), 2.0);
        assert_eq!(round(-2.5), -2.0);
        assert_eq!(round_away(2.5), 3.0);
    }

    #[test]
    fn casts_saturate_like_dotnet9() {
        assert_eq!(to_i32(f32::NAN), 0);
        assert_eq!(to_i32(3e10), i32::MAX);
        assert_eq!(to_i32(-3e10), i32::MIN);
        assert_eq!(to_i32(-1.9), -1);
    }
}
