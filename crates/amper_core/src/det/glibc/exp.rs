// Copyright (c) 2017-2026, Arm Limited.
// SPDX-License-Identifier: MIT
// Ported from optimized-routines math/expf.c.

use super::exp_data::{INV_LN2_SCALED, POLY, SHIFT, TABLE};

const OVERFLOW: f32 = f32::from_bits(0x42b1_7217); // log(2^128)
const UNDERFLOW: f32 = f32::from_bits(0xc2cf_f1b4); // log(2^-150)
const MAY_UNDERFLOW: f32 = f32::from_bits(0xc2ce_8ecf); // log(2^-149)

#[allow(clippy::disallowed_methods)] // Match GCC's contractions in glibc's expf FMA variant.
pub(in crate::det) fn exp(x: f32) -> f32 {
    if x.to_bits() & 0x7ff0_0000 >= 88.0_f32.to_bits() {
        if x == f32::NEG_INFINITY {
            return 0.0;
        }
        if !x.is_finite() {
            return x;
        }
        if x > OVERFLOW {
            return f32::INFINITY;
        }
        if x < UNDERFLOW {
            return 0.0;
        }
        if x < MAY_UNDERFLOW {
            return f32::from_bits(1);
        }
    }

    let x = f64::from(x);
    // The shift rounds k to an integer and makes its low bits available for the table lookup.
    let shifted = x.mul_add(INV_LN2_SCALED, SHIFT);
    let index = shifted.to_bits();
    let k = shifted - SHIFT;
    let r = x.mul_add(INV_LN2_SCALED, -k);
    let scale = f64::from_bits(TABLE[(index & 31) as usize].wrapping_add(index << 47));
    let [c0, c1, c2] = POLY;
    let high = c0.mul_add(r, c1);
    let r2 = r * r;
    let low = c2.mul_add(r, 1.0);
    (high.mul_add(r2, low) * scale) as f32
}
