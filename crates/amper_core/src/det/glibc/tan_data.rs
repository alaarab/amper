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
// Ported from glibc sysdeps/ieee754/flt-32/k_tanf.c.

pub(super) const POLY: [f32; 13] = [
    f32::from_bits(0x3eaa_aaab),
    f32::from_bits(0x3e08_8889),
    f32::from_bits(0x3d5d_0dd1),
    f32::from_bits(0x3cb3_27a4),
    f32::from_bits(0x3c11_371f),
    f32::from_bits(0x3b6b_6916),
    f32::from_bits(0x3abe_de48),
    f32::from_bits(0x3a1a_26c8),
    f32::from_bits(0x3981_37b9),
    f32::from_bits(0x38a3_f445),
    f32::from_bits(0x3895_c07a),
    f32::from_bits(0xb79b_ae5f),
    f32::from_bits(0x37d9_5384),
];
