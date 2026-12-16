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

pub(super) const PI: f32 = f32::from_bits(0x4049_0fda);
pub(super) const PIO2_HI: f32 = f32::from_bits(0x3fc9_0fda);
pub(super) const PIO2_LO: f32 = f32::from_bits(0x33a2_2168);
pub(super) const P: [f32; 6] = [
    f32::from_bits(0x3e2a_aaab),
    f32::from_bits(0xbea6_b090),
    f32::from_bits(0x3e4e_0aa8),
    f32::from_bits(0xbd24_1146),
    f32::from_bits(0x3a4f_7f04),
    f32::from_bits(0x3811_ef08),
];
pub(super) const Q: [f32; 4] = [
    f32::from_bits(0xc019_d139),
    f32::from_bits(0x4001_572d),
    f32::from_bits(0xbf30_3361),
    f32::from_bits(0x3d9d_c62e),
];
