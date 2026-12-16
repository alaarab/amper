// Copyright (c) 2017-2026, Arm Limited.
// SPDX-License-Identifier: MIT
// Ported from optimized-routines math/logf.c.

use super::log_data::{LN2, POLY, TABLE};

#[allow(clippy::disallowed_methods)] // Match GCC's contractions in glibc's logf FMA variant.
pub(in crate::det) fn ln(x: f32) -> f32 {
    let mut bits = x.to_bits();
    if bits == 0x3f80_0000 {
        return 0.0;
    }
    if bits.wrapping_sub(0x0080_0000) >= 0x7f00_0000 {
        if bits << 1 == 0 {
            return f32::NEG_INFINITY;
        }
        if x == f32::INFINITY {
            return x;
        }
        if bits >> 31 != 0 || x.is_nan() {
            return f32::NAN;
        }
        bits = (x * 8_388_608.0).to_bits().wrapping_sub(23 << 23);
    }

    // Split x into 2^k * z, then reduce z around the center c of its table interval.
    let offset = bits.wrapping_sub(0x3f33_0000);
    let k = (offset as i32) >> 23;
    let z = f32::from_bits(bits.wrapping_sub(offset & 0xff80_0000));
    let (inv_c, log_c) = TABLE[((offset >> 19) & 15) as usize];
    let r = f64::from(z).mul_add(inv_c, -1.0);
    let y0 = f64::from(k).mul_add(LN2, log_c);
    let [a0, a1, a2] = POLY;
    let r2 = r * r;
    let y = a1.mul_add(r, a2);
    let y = a0.mul_add(r2, y);
    y.mul_add(r2, y0 + r) as f32
}
