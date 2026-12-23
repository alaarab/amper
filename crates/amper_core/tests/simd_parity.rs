//! Rules-style loops that a compiler can vectorise, pinned to exact bits.
//!
//! The native test and a wasm32-wasip1 release build, with and without
//! `--config .cargo/simd.toml`, must all reach the same constants. A mismatch
//! means a browser client would disagree with its server. Find the operation
//! that changed. Update a constant only for a deliberate rules change.

use amper_core::{Hasher64, Rng, det};

const BODIES: usize = 512;
const TICKS: usize = 600;

fn hash(values: &[f32]) -> u64 {
    let mut hash = Hasher64::new();
    for &value in values {
        assert!(value.is_finite());
        hash.f32(value);
    }
    hash.finish()
}

/// Separate columns give the vectoriser its easiest case.
#[test]
fn body_columns_keep_their_bits() {
    let mut rng = Rng::new(0x51ad, 7);
    let mut column = |scale: f32| -> Vec<f32> {
        (0..BODIES)
            .map(|_| (rng.next_f32() * 2.0 - 1.0) * scale)
            .collect()
    };
    let (mut x, mut y) = (column(40.0), column(40.0));
    let (mut vx, mut vy) = (column(9.0), column(9.0));
    let mut total = 0.0f32;
    for _ in 0..TICKS {
        for i in 0..BODIES {
            let speed = det::sqrt(vx[i] * vx[i] + vy[i] * vy[i]);
            let scale = det::min(speed, 7.5) / det::max(speed, 1e-6);
            vx[i] = (vx[i] - x[i] * 0.013) * scale;
            vy[i] = (vy[i] - y[i] * 0.017) * scale;
            x[i] = det::clamp(x[i] + vx[i] * (1.0 / 60.0), -40.0, 40.0);
            y[i] = det::clamp(y[i] + vy[i] * (1.0 / 60.0), -40.0, 40.0);
        }
        // A float sum depends on its order, so it must stay in sequence.
        total += x.iter().sum::<f32>() - y.iter().sum::<f32>();
    }
    let state: Vec<f32> = [x, y, vx, vy, vec![total]].concat();
    assert_eq!(hash(&state), 354_356_844_246_835_293);
}

/// Every operation runs over signed zeros, subnormals, ties and large values.
#[test]
fn edge_values_keep_their_bits() {
    let mut values = vec![
        0.0,
        -0.0,
        0.5,
        -0.5,
        1.5,
        -1.5,
        2.5,
        -2.5,
        f32::MIN_POSITIVE,
        -f32::MIN_POSITIVE,
        f32::from_bits(1),
        -f32::from_bits(1),
        8_388_607.5,
        -8_388_607.5,
        2_147_483_648.0,
        -2_147_483_648.0,
        f32::MAX,
        f32::MIN,
    ];
    let mut rng = Rng::new(0x51ad, 8);
    while values.len() < 4096 {
        let value = f32::from_bits(rng.next_u32());
        if value.is_finite() {
            values.push(value);
        }
    }
    let mut hash = Hasher64::new();
    for shift in [1, 2, 3, 17] {
        let mut other = values.clone();
        other.rotate_left(shift);
        let mut out = vec![0.0f32; values.len()];
        for op in [det::min, det::max] {
            for ((out, &a), &b) in out.iter_mut().zip(&values).zip(&other) {
                *out = op(a, b);
            }
            out.iter().for_each(|&v| _ = hash.f32(v));
        }
        for op in [
            det::round,
            det::round_away,
            det::floor,
            det::ceil,
            det::trunc,
            det::abs,
        ] {
            for (out, &a) in out.iter_mut().zip(&other) {
                *out = op(a);
            }
            out.iter().for_each(|&v| _ = hash.f32(v));
        }
        for (out, &a) in out.iter_mut().zip(&other) {
            *out = det::sqrt(det::abs(a));
        }
        out.iter().for_each(|&v| _ = hash.f32(v));
        let ints: Vec<i32> = other.iter().map(|&a| det::to_i32(a)).collect();
        ints.iter().for_each(|&v| _ = hash.i32(v));
    }
    assert_eq!(hash.finish(), 6_523_027_201_000_819_869);
}
