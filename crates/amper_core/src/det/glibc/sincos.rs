// Copyright (c) 2018-2026, Arm Limited.
// SPDX-License-Identifier: MIT
// Ported from optimized-routines math/sincosf.h.

use super::sincos_data::{COS, INV_PIO4, PI63, PIO2, SCALED_INV_PIO2, SIGN, SIN};

pub(super) const PIO4_TOP: u32 = top12(f32::from_bits(0x3f49_0fdb));
pub(super) const SMALL_TOP: u32 = top12(f32::from_bits(0x3980_0000)); // 2^-12
pub(super) const FAST_TOP: u32 = top12(120.0);
pub(super) const INF_TOP: u32 = top12(f32::INFINITY);

pub(super) const fn top12(x: f32) -> u32 {
    (x.to_bits() >> 20) & 0x7ff
}

pub(super) fn fast_quadrant(x: f64) -> i32 {
    // The scaled 2/pi constant puts the quadrant in bits 24 and above.
    ((x * SCALED_INV_PIO2) as i32 + 0x80_0000) >> 24
}

pub(super) fn reduce_fast_unfused(x: f64) -> (f64, i32) {
    let n = fast_quadrant(x);
    (x - f64::from(n) * PIO2, n)
}

#[allow(clippy::disallowed_methods)] // The glibc FMA variants fuse the range reduction.
fn reduce_fast(x: f64) -> (f64, i32) {
    let n = fast_quadrant(x);
    (f64::from(-n).mul_add(PIO2, x), n)
}

pub(super) fn reduce_large(bits: u32) -> (f64, i32) {
    // Take a 96-bit window of 4/pi and form the 2.62-bit fixed-point remainder.
    let index = ((bits >> 26) & 15) as usize;
    let shift = (bits >> 23) & 7;
    let mantissa = ((bits & 0xff_ffff) | 0x80_0000) << shift;
    let high = mantissa.wrapping_mul(INV_PIO4[index]);
    let middle = u64::from(mantissa) * u64::from(INV_PIO4[index + 4]);
    let low = u64::from(mantissa) * u64::from(INV_PIO4[index + 8]);
    let fixed = ((u64::from(high) << 32) | (low >> 32)).wrapping_add(middle);
    let n = fixed.wrapping_add(1 << 61) >> 62;
    let reduced = fixed.wrapping_sub(n << 62) as i64;
    (reduced as f64 * PI63, n as i32)
}

pub(super) fn reduced_poly(x: f32, top: u32, offset: i32) -> f32 {
    let (reduced, quadrant, sign_quadrant) = if top < FAST_TOP {
        let (reduced, n) = reduce_fast(f64::from(x));
        (reduced, n, n)
    } else if top < INF_TOP {
        let bits = x.to_bits();
        let (reduced, n) = reduce_large(bits);
        (reduced, n, n + (bits >> 31) as i32)
    } else {
        return f32::NAN;
    };
    let sign = SIGN[(sign_quadrant & 3) as usize];
    poly(
        reduced * sign,
        reduced * reduced,
        sign_quadrant & 2 != 0,
        (quadrant ^ offset) & 1 != 0,
    )
}

#[allow(clippy::disallowed_methods)] // Match GCC's contractions in the glibc FMA polynomials.
pub(super) fn poly(x: f64, x2: f64, negate_cos: bool, cosine: bool) -> f32 {
    if cosine {
        let [c0, c1, c2, c3, c4] = COS[usize::from(negate_cos)];
        let x4 = x2 * x2;
        let high = x2.mul_add(c4, c3);
        let low = x2.mul_add(c1, c0);
        let x6 = x4 * x2;
        let low = x4.mul_add(c2, low);
        x6.mul_add(high, low) as f32
    } else {
        let [s1, s2, s3] = SIN;
        let x3 = x * x2;
        let high = x2.mul_add(s3, s2);
        let x5 = x3 * x2;
        let low = x3.mul_add(s1, x);
        x5.mul_add(high, low) as f32
    }
}
