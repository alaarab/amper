/*
 * ====================================================
 * Copyright (C) 1993 by Sun Microsystems, Inc. All rights reserved.
 *
 * Developed at SunPro, a Sun Microsystems, Inc. business.
 * Permission to use, copy, modify, and distribute this
 * software is freely granted, provided that this notice
 * is preserved.
 * ====================================================
 */
// Ported from glibc sysdeps/ieee754/flt-32/s_tanf.c.

// The tangent kernel below is also from glibc sysdeps/ieee754/flt-32/k_tanf.c.

use super::sincos::{FAST_TOP, reduce_fast_unfused, reduce_large, top12};
use super::tan_data::POLY;

const PIO4_HI: f32 = f32::from_bits(0x3f49_0fda);
const PIO4_LO: f32 = f32::from_bits(0x3322_2168);

pub(in crate::det) fn tan(x: f32) -> f32 {
    if x.abs() <= PIO4_HI {
        return kernel(x, 0.0, 1.0);
    }
    if !x.is_finite() {
        return f32::NAN;
    }

    let (reduced, quadrant) = if top12(x) < FAST_TOP {
        reduce_fast_unfused(f64::from(x))
    } else {
        let (reduced, quadrant) = reduce_large(x.to_bits());
        let reduced = if x.is_sign_negative() {
            -reduced
        } else {
            reduced
        };
        (reduced, quadrant)
    };
    let hi = reduced as f32;
    let lo = (reduced - f64::from(hi)) as f32;
    kernel(hi, lo, if quadrant & 1 == 0 { 1.0 } else { -1.0 })
}

fn kernel(mut x: f32, mut y: f32, mode: f32) -> f32 {
    let magnitude = x.to_bits() & 0x7fff_ffff;
    if magnitude < 0x3900_0000 {
        return if mode > 0.0 {
            x
        } else if magnitude == 0 {
            f32::INFINITY
        } else {
            -1.0 / x
        };
    }
    let reflect = magnitude >= 0x3f2c_a140;
    let sign = 1.0_f32.copysign(x);
    if reflect {
        let z = PIO4_HI - x.abs();
        let w = PIO4_LO - y * sign;
        x = z + w;
        y = 0.0;
        if x.abs().to_bits() < 0x3900_0000 {
            return sign * mode * (1.0 - 2.0 * mode * x);
        }
    }

    let z = x * x;
    let w = z * z;
    let [t0, t1, t2, t3, t4, t5, t6, t7, t8, t9, t10, t11, t12] = POLY;
    let r = t1 + w * (t3 + w * (t5 + w * (t7 + w * (t9 + w * t11))));
    let v = z * (t2 + w * (t4 + w * (t6 + w * (t8 + w * (t10 + w * t12)))));
    let s = z * x;
    let r = y + z * (s * (r + v) + y);
    let r = r + t0 * s;
    let w = x + r;
    if reflect {
        return sign * (mode - 2.0 * (x - (w * w / (w + mode) - r)));
    }
    if mode > 0.0 {
        return w;
    }

    // The split terms refine the negative reciprocal for odd quadrants.
    let z = f32::from_bits(w.to_bits() & 0xffff_f000);
    let v = r - (z - x);
    let a = -1.0 / w;
    let t = f32::from_bits(a.to_bits() & 0xffff_f000);
    let s = 1.0 + t * z;
    t + a * (s + t * v)
}
