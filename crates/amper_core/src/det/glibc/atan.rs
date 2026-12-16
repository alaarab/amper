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
// Ported from glibc sysdeps/ieee754/flt-32/s_atanf.c.

use super::atan_data::{HI, LO, POLY};

pub(in crate::det) fn atan(x: f32) -> f32 {
    let bits = x.to_bits();
    let magnitude = bits & 0x7fff_ffff;
    if magnitude >= 0x4c00_0000 {
        if x.is_nan() {
            return x;
        }
        return (HI[3] + LO[3]).copysign(x);
    }
    if magnitude < 0x3100_0000 {
        return x;
    }

    let (x, interval) = if magnitude < 0x3ee0_0000 {
        (x, None)
    } else {
        let x = x.abs();
        if magnitude < 0x3f30_0000 {
            ((2.0 * x - 1.0) / (2.0 + x), Some(0))
        } else if magnitude < 0x3f98_0000 {
            ((x - 1.0) / (x + 1.0), Some(1))
        } else if magnitude < 0x401c_0000 {
            ((x - 1.5) / (1.0 + 1.5 * x), Some(2))
        } else {
            (-1.0 / x, Some(3))
        }
    };
    let z = x * x;
    let w = z * z;
    let [a0, a1, a2, a3, a4, a5, a6, a7, a8, a9, a10] = POLY;
    let s1 = z * (a0 + w * (a2 + w * (a4 + w * (a6 + w * (a8 + w * a10)))));
    let s2 = w * (a1 + w * (a3 + w * (a5 + w * (a7 + w * a9))));
    match interval {
        None => x - x * (s1 + s2),
        Some(i) => {
            let z = HI[i] - ((x * (s1 + s2) - LO[i]) - x);
            if bits >> 31 != 0 { -z } else { z }
        }
    }
}
