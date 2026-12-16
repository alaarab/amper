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
// Ported from glibc sysdeps/ieee754/flt-32/e_atan2f.c.

use super::atan::atan;
use std::f32::consts::{FRAC_PI_2, FRAC_PI_4, PI};

const PI_LO: f32 = f32::from_bits(0xb3bb_bd2e);

pub(in crate::det) fn atan2(y: f32, x: f32) -> f32 {
    let ix = x.to_bits() & 0x7fff_ffff;
    let iy = y.to_bits() & 0x7fff_ffff;
    let x_negative = x.is_sign_negative();
    if x.is_nan() || y.is_nan() {
        return f32::NAN;
    }
    if x == 1.0 {
        return atan(y);
    }
    if iy == 0 {
        return if x_negative { PI.copysign(y) } else { y };
    }
    if ix == 0 {
        return FRAC_PI_2.copysign(y);
    }
    if x.is_infinite() {
        let angle = match (x_negative, y.is_infinite()) {
            (false, false) => 0.0,
            (true, false) => PI,
            (false, true) => FRAC_PI_4,
            (true, true) => 3.0 * FRAC_PI_4,
        };
        return angle.copysign(y);
    }
    if y.is_infinite() {
        return FRAC_PI_2.copysign(y);
    }

    let k = ((iy as i32) - (ix as i32)) >> 23;
    let z = if k > 60 {
        FRAC_PI_2 + 0.5 * PI_LO
    } else if x_negative && k < -60 {
        0.0
    } else {
        atan((y / x).abs())
    };
    if x_negative {
        if y.is_sign_negative() {
            (z - PI_LO) - PI
        } else {
            PI - (z - PI_LO)
        }
    } else {
        z.copysign(y)
    }
}
