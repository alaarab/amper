// Copyright (c) 2018-2026, Arm Limited.
// SPDX-License-Identifier: MIT
// Ported from optimized-routines math/sincosf_data.c and math/sincosf.h.

pub(super) const PIO2: f64 = f64::from_bits(0x3ff9_21fb_5444_2d18);
pub(super) const SCALED_INV_PIO2: f64 = f64::from_bits(0x4164_5f30_6dc9_c883);
pub(super) const PI63: f64 = f64::from_bits(0x3c19_21fb_5444_2d18);
pub(super) const SIGN: [f64; 4] = [1.0, -1.0, -1.0, 1.0];
pub(super) const COS: [[f64; 5]; 2] = [
    [
        f64::from_bits(0x3ff0_0000_0000_0000),
        f64::from_bits(0xbfdf_ffff_fd0c_621c),
        f64::from_bits(0x3fa5_5553_e106_8f19),
        f64::from_bits(0xbf56_c087_e89a_359d),
        f64::from_bits(0x3ef9_9343_027b_f8c3),
    ],
    [
        f64::from_bits(0xbff0_0000_0000_0000),
        f64::from_bits(0x3fdf_ffff_fd0c_621c),
        f64::from_bits(0xbfa5_5553_e106_8f19),
        f64::from_bits(0x3f56_c087_e89a_359d),
        f64::from_bits(0xbef9_9343_027b_f8c3),
    ],
];
pub(super) const SIN: [f64; 3] = [
    f64::from_bits(0xbfc5_5554_5995_a603),
    f64::from_bits(0x3f81_1076_0523_0bc4),
    f64::from_bits(0xbf29_94eb_3774_cf24),
];
pub(super) const INV_PIO4: [u32; 24] = [
    0x0000_00a2,
    0x0000_a2f9,
    0x00a2_f983,
    0xa2f9_836e,
    0xf983_6e4e,
    0x836e_4e44,
    0x6e4e_4415,
    0x4e44_1529,
    0x4415_29fc,
    0x1529_fc27,
    0x29fc_2757,
    0xfc27_57d1,
    0x2757_d1f5,
    0x57d1_f534,
    0xd1f5_34dd,
    0xf534_ddc0,
    0x34dd_c0db,
    0xddc0_db62,
    0xc0db_6295,
    0xdb62_9599,
    0x6295_993c,
    0x9599_3c43,
    0x993c_4390,
    0x3c43_9041,
];
