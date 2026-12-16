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

pub(super) const HI: [f32; 4] = [
    f32::from_bits(0x3eed_6338),
    f32::from_bits(0x3f49_0fda),
    f32::from_bits(0x3f7b_985e),
    f32::from_bits(0x3fc9_0fda),
];
pub(super) const LO: [f32; 4] = [
    f32::from_bits(0x31ac_3769),
    f32::from_bits(0x3322_2168),
    f32::from_bits(0x3314_0fb4),
    f32::from_bits(0x33a2_2168),
];
pub(super) const POLY: [f32; 11] = [
    f32::from_bits(0x3eaa_aaab),
    f32::from_bits(0xbe4c_cccd),
    f32::from_bits(0x3e12_4925),
    f32::from_bits(0xbde3_8e38),
    f32::from_bits(0x3dba_2e6e),
    f32::from_bits(0xbd9d_8795),
    f32::from_bits(0x3d88_6b35),
    f32::from_bits(0xbd6e_f16b),
    f32::from_bits(0x3d4b_da59),
    f32::from_bits(0xbd15_a221),
    f32::from_bits(0x3c85_69d7),
];
