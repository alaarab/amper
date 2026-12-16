//! Run with `cargo run --offline --release -p amper_core --example det_bench`.
//! The same example runs under WASI with engine/amper_tools/run-wasi.mjs.

use amper_core::{Rng, det};
use std::hint::black_box;
use std::time::Instant;

const INPUTS: usize = 4096;
const ROUNDS: usize = 512;
const TRIALS: usize = 5;

#[allow(clippy::disallowed_methods)] // Timing belongs to this benchmark, outside rules execution.
fn ns_per_call<T: Copy>(inputs: &[T; INPUTS], f: impl Fn(T) -> f32) -> f64 {
    let start = Instant::now();
    for _ in 0..ROUNDS {
        for &input in inputs {
            black_box(f(black_box(input)));
        }
    }
    start.elapsed().as_nanos() as f64 / (ROUNDS * INPUTS) as f64
}

fn compare<T: Copy>(
    name: &str,
    inputs: &[T; INPUTS],
    det: impl Fn(T) -> f32,
    libm: impl Fn(T) -> f32,
) {
    let mut det_times = [0.0; TRIALS];
    let mut libm_times = [0.0; TRIALS];
    for (det_time, libm_time) in det_times.iter_mut().zip(&mut libm_times) {
        *det_time = ns_per_call(inputs, &det);
        *libm_time = ns_per_call(inputs, &libm);
    }
    det_times.sort_unstable_by(f64::total_cmp);
    libm_times.sort_unstable_by(f64::total_cmp);
    let det = det_times[TRIALS / 2];
    let libm = libm_times[TRIALS / 2];
    println!("{name:5} {det:8.2} {libm:8.2}");
}

fn main() {
    let mut rng = Rng::new(0x5eed, 2);
    let unit: [f32; INPUTS] =
        std::array::from_fn(|_| (rng.next_u32() >> 8) as f32 * (1.0 / 16_777_216.0));
    let wide: [f32; INPUTS] = std::array::from_fn(|_| {
        loop {
            let x = f32::from_bits(rng.next_u32());
            if x.is_finite() {
                break x;
            }
        }
    });
    let angles = std::array::from_fn(|i| {
        if i % 2 == 0 {
            wide[i]
        } else {
            unit[i] * 240.0 - 120.0
        }
    });
    let bounded = unit.map(|x| 2.0 * x - 1.0);
    let pairs = std::array::from_fn(|i| (angles[i], angles[(i + 1) % INPUTS]));
    let exponents = unit.map(|x| 188.0 * x - 100.0);
    let positive = wide.map(f32::abs);

    println!("ns/call      det     libm");
    compare("sin", &angles, det::sin, libm::sinf);
    compare("cos", &angles, det::cos, libm::cosf);
    compare("tan", &angles, det::tan, libm::tanf);
    compare("asin", &bounded, det::asin, libm::asinf);
    compare("acos", &bounded, det::acos, libm::acosf);
    compare("atan", &bounded, det::atan, libm::atanf);
    compare(
        "atan2",
        &pairs,
        |(y, x)| det::atan2(y, x),
        |(y, x)| libm::atan2f(y, x),
    );
    compare("exp", &exponents, det::exp, libm::expf);
    compare("ln", &positive, det::ln, libm::logf);
}
