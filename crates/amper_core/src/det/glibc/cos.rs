// Copyright (c) 2018-2024, Arm Limited.
// SPDX-License-Identifier: MIT
// Ported from optimized-routines math/cosf.c.

use super::sincos::{PIO4_TOP, SMALL_TOP, poly, reduced_poly, top12};

pub(in crate::det) fn cos(x: f32) -> f32 {
    let top = top12(x);
    if top < SMALL_TOP {
        1.0
    } else if top < PIO4_TOP {
        let x = f64::from(x);
        poly(x, x * x, false, true)
    } else {
        reduced_poly(x, top, 1)
    }
}
