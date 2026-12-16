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
// Ported from glibc sysdeps/ieee754/flt-32/e_acosf.c.

use super::acos_data::{P, PI, PIO2_HI, PIO2_LO, Q};

fn ratio(z: f32) -> f32 {
    let [p0, p1, p2, p3, p4, p5] = P;
    let [q1, q2, q3, q4] = Q;
    let p = z * (p0 + z * (p1 + z * (p2 + z * (p3 + z * (p4 + z * p5)))));
    let q = 1.0 + z * (q1 + z * (q2 + z * (q3 + z * q4)));
    p / q
}

pub(in crate::det) fn acos(x: f32) -> f32 {
    let magnitude = x.to_bits() & 0x7fff_ffff;
    if magnitude == 0x3f80_0000 {
        if x.is_sign_positive() {
            0.0
        } else {
            PI + 2.0 * PIO2_LO
        }
    } else if magnitude > 0x3f80_0000 {
        f32::NAN
    } else if magnitude < 0x3f00_0000 {
        if magnitude <= 0x3280_0000 {
            return PIO2_HI + PIO2_LO;
        }
        let r = ratio(x * x);
        PIO2_HI - (x - (PIO2_LO - x * r))
    } else if x.is_sign_negative() {
        let z = (1.0 + x) * 0.5;
        let s = z.sqrt();
        let r = ratio(z);
        let w = r * s - PIO2_LO;
        PI - 2.0 * (s + w)
    } else {
        let z = (1.0 - x) * 0.5;
        let s = z.sqrt();
        let df = f32::from_bits(s.to_bits() & 0xffff_f000);
        let c = (z - df * df) / (s + df);
        let r = ratio(z);
        let w = r * s + c;
        2.0 * (df + w)
    }
}
