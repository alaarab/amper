use super::{acos, asin, atan, atan2, cos, exp, ln, sin, tan};

// Expected bits measured with glibc 2.39 on x86-64 with AVX2 and FMA.
fn check(f: fn(f32) -> f32, cases: &[(u32, u32)]) {
    for &(x, expected) in cases {
        assert_eq!(f(f32::from_bits(x)).to_bits(), expected, "x={x:#010x}");
    }
}

#[test]
fn sin_matches_glibc() {
    check(
        sin,
        &[
            (0x8000_0000, 0x8000_0000),
            (0x39e8_9769, 0x39e8_9769),
            (0x4255_b0a9, 0xbc7d_08a9), // FMA range reduction
            (0x7f7f_ffff, 0xbf05_99b3),
        ],
    );
}

#[test]
fn cos_matches_glibc() {
    check(
        cos,
        &[
            (0x8000_0000, 0x3f80_0000),
            (0x3f49_0fdd, 0x3f35_04f1),
            (0x418a_3adb, 0xb7b4_f770), // FMA range reduction
            (0x7f7f_ffff, 0x3f5a_5f96),
        ],
    );
}

#[test]
fn tan_matches_glibc() {
    check(
        tan,
        &[
            (0x8000_0000, 0x8000_0000),
            (0x39b8_9ba3, 0x39b8_9ba4),
            (0x3fc9_0fdb, 0xcbae_8a4b),
            (0x7f7f_ffff, 0xbf1c_9eca),
        ],
    );
}

#[test]
fn asin_signed_zero_and_domain_values() {
    // These values are shared with glibc. See the license note in docs/third-party.md.
    check(
        asin,
        &[
            (0x8000_0000, 0x8000_0000),
            (0x3f00_0000, 0x3f06_0a92),
            (0xbf80_0000, 0xbfc9_0fdb),
        ],
    );
}

#[test]
fn acos_matches_glibc() {
    check(
        acos,
        &[
            (0x0000_0000, 0x3fc9_0fdb),
            (0xbf80_0000, 0x4049_0fdb),
            (0x3f00_0000, 0x3f86_0a92),
            (0x3f7f_ffff, 0x39b5_04f3),
        ],
    );
}

#[test]
fn atan_matches_glibc() {
    check(
        atan,
        &[
            (0x8000_0000, 0x8000_0000),
            (0x3a27_ba3b, 0x3a27_ba39),
            (0x3f98_0000, 0x3f5e_f387),
            (0xff7f_ffff, 0xbfc9_0fdb),
        ],
    );
}

#[test]
fn atan2_matches_glibc() {
    for (y, x, expected) in [
        (0x8000_0000, 0x8000_0000, 0xc049_0fdb),
        (0x8000_0000, 0x0000_0000, 0x8000_0000),
        (0x3aa7_ba3b, 0x4000_0000, 0x3a27_ba39),
        (0x3f80_0000, 0xbf80_0000, 0x4016_cbe4),
        (0xbf80_0000, 0xbf80_0000, 0xc016_cbe4),
        (0x7f7f_ffff, 0x0000_0001, 0x3fc9_0fdb),
    ] {
        let actual = atan2(f32::from_bits(y), f32::from_bits(x));
        assert_eq!(actual.to_bits(), expected, "y={y:#010x}, x={x:#010x}");
    }
}

#[test]
fn exp_matches_glibc() {
    check(
        exp,
        &[
            (0x3380_0000, 0x3f80_0001),
            (0x4202_422f, 0x56fc_9f1c), // FMA polynomial and reduction
            (0xc2cf_f1b4, 0x0000_0001),
            (0xc2cf_f1b5, 0x0000_0000),
            (0x42b1_7218, 0x7f80_0000),
        ],
    );
}

#[test]
fn ln_matches_glibc() {
    check(
        ln,
        &[
            (0x0000_028c, 0xc2c1_9907),
            (0x8000_0000, 0xff80_0000),
            (0x3f80_0000, 0x0000_0000),
            (0x7f7f_ffff, 0x42b1_7218),
        ],
    );
}
