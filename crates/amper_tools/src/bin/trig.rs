//! The M1 trig check (docs/m1-contract.md 7 and 9).
//!
//! `trig buckets <out-dir> [function]` writes the contract's bucket files from `amper_core::det` (pure Rust), for
//! comparison with `csharp-ref trig` (C# `MathF` on .NET 10 Linux, which calls glibc).
//! `trig buckets-glibc <out-dir>` writes the same files from glibc (FFI), the C runtime under C# `MathF`.
//! `trig compare <rust-dir> <csharp-dir>` lists the buckets that differ.
//! `trig glibc` compares `amper_core::det` with glibc's own `sinf`, `cosf`, ... over every finite f32 input
//! (and the atan2 pair stream), counting mismatches and printing the first few, so a mismatching
//! bucket can be explained without .NET. Linux only.
#![cfg_attr(target_os = "linux", allow(unsafe_code))] // FFI for the glibc comparison.

use amper_core::{Rng, det};
use std::fs;
use std::path::Path;

const BUCKET: u32 = 1 << 16;
const OFFSET: u64 = 14_695_981_039_346_656_037;
const PRIME: u64 = 1_099_511_628_211;
const UNARY: [&str; 8] = ["sin", "cos", "tan", "asin", "acos", "atan", "exp", "log"];
const ATAN2_BUCKETS: u32 = 4096;

#[cfg(target_os = "linux")]
unsafe extern "C" {
    fn sinf(x: f32) -> f32;
    fn cosf(x: f32) -> f32;
    fn tanf(x: f32) -> f32;
    fn asinf(x: f32) -> f32;
    fn acosf(x: f32) -> f32;
    fn atanf(x: f32) -> f32;
    fn expf(x: f32) -> f32;
    fn logf(x: f32) -> f32;
    fn atan2f(y: f32, x: f32) -> f32;
}

fn det_unary(name: &str) -> fn(f32) -> f32 {
    match name {
        "sin" => det::sin,
        "cos" => det::cos,
        "tan" => det::tan,
        "asin" => det::asin,
        "acos" => det::acos,
        "atan" => det::atan,
        "exp" => det::exp,
        "log" => det::ln,
        _ => unreachable!(),
    }
}

#[cfg(target_os = "linux")]
fn glibc_unary(name: &str) -> fn(f32) -> f32 {
    fn wrap(f: unsafe extern "C" fn(f32) -> f32, x: f32) -> f32 {
        // SAFETY: pure libm functions with no preconditions.
        unsafe { f(x) }
    }
    match name {
        "sin" => |x| wrap(sinf, x),
        "cos" => |x| wrap(cosf, x),
        "tan" => |x| wrap(tanf, x),
        "asin" => |x| wrap(asinf, x),
        "acos" => |x| wrap(acosf, x),
        "atan" => |x| wrap(atanf, x),
        "exp" => |x| wrap(expf, x),
        "log" => |x| wrap(logf, x),
        _ => unreachable!(),
    }
}

#[cfg(target_os = "linux")]
fn glibc_atan2(y: f32, x: f32) -> f32 {
    // SAFETY: pure libm function with no preconditions.
    unsafe { atan2f(y, x) }
}

fn out_bits(v: f32) -> u32 {
    if v.is_nan() { 0x7fc0_0000 } else { v.to_bits() }
}

fn mix(mut h: u64, v: f32) -> u64 {
    for b in out_bits(v).to_le_bytes() {
        h = (h ^ b as u64).wrapping_mul(PRIME);
    }
    h
}

fn unary_bucket(f: fn(f32) -> f32, k: u32) -> u64 {
    let hi = k << 16;
    if hi & 0x7f80_0000 == 0x7f80_0000 {
        return OFFSET;
    }
    (0..BUCKET).fold(OFFSET, |h, lo| mix(h, f(f32::from_bits(hi | lo))))
}

/// The pair stream positioned at bucket `k` (each pair is two draws).
fn atan2_stream(k: u32) -> Rng {
    let mut rng = Rng::new(0x5eed, 2);
    for _ in 0..(k as u64 * BUCKET as u64 * 2) {
        rng.next_u32();
    }
    rng
}

/// Runs `job` over `0..count` and returns the results in order.
fn parallel<T: Send + Default + Clone>(count: u32, job: impl Fn(u32) -> T + Sync) -> Vec<T> {
    let mut out = vec![T::default(); count as usize];
    fill_chunks(&mut out, |start, slice| {
        for (i, slot) in slice.iter_mut().enumerate() {
            *slot = job(start + i as u32);
        }
    });
    out
}

#[cfg(not(target_arch = "wasm32"))]
fn fill_chunks<T: Send>(out: &mut [T], fill: impl Fn(u32, &mut [T]) + Sync) {
    let threads = std::thread::available_parallelism().map_or(4, |n| n.get());
    let chunk = out.len().div_ceil(threads);
    std::thread::scope(|s| {
        for (i, slice) in out.chunks_mut(chunk).enumerate() {
            let fill = &fill;
            s.spawn(move || fill((i * chunk) as u32, slice));
        }
    });
}

#[cfg(target_arch = "wasm32")]
fn fill_chunks<T>(out: &mut [T], fill: impl Fn(u32, &mut [T])) {
    fill(0, out);
}

fn write_buckets(dir: &Path, name: &str, buckets: &[u64]) {
    let bytes: Vec<u8> = buckets.iter().flat_map(|b| b.to_le_bytes()).collect();
    fs::write(dir.join(format!("{name}.buckets")), bytes).expect("write buckets");
}

fn read_buckets(dir: &Path, name: &str) -> Vec<u64> {
    let bytes = fs::read(dir.join(format!("{name}.buckets"))).expect("read buckets");
    bytes
        .as_chunks::<8>()
        .0
        .iter()
        .map(|c| u64::from_le_bytes(*c))
        .collect()
}

fn buckets(
    dir: &Path,
    only: Option<&str>,
    unary: impl Fn(&str) -> fn(f32) -> f32,
    atan2: fn(f32, f32) -> f32,
) {
    fs::create_dir_all(dir).expect("out dir");
    for name in UNARY
        .into_iter()
        .filter(|&name| only.is_none_or(|f| f == name))
    {
        let f = unary(name);
        write_buckets(dir, name, &parallel(BUCKET, |k| unary_bucket(f, k)));
        println!("{name}: {BUCKET} buckets");
    }
    if only.is_none_or(|f| f == "atan2") {
        write_buckets(dir, "atan2", &atan2_all(atan2));
        println!("atan2: {ATAN2_BUCKETS} buckets");
    }
}

fn atan2_pairs(rng: &mut Rng) -> impl Iterator<Item = (f32, f32)> {
    (0..BUCKET).filter_map(|_| {
        let y = f32::from_bits(rng.next_u32());
        let x = f32::from_bits(rng.next_u32());
        (y.is_finite() && x.is_finite()).then_some((y, x))
    })
}

fn atan2_all(f: fn(f32, f32) -> f32) -> Vec<u64> {
    let mut out = vec![0u64; ATAN2_BUCKETS as usize];
    // Each chunk positions the stream once and processes its buckets in order.
    fill_chunks(&mut out, |start, slice| {
        let mut rng = atan2_stream(start);
        for slot in slice {
            *slot = atan2_pairs(&mut rng).fold(OFFSET, |h, (y, x)| mix(h, f(y, x)));
        }
    });
    out
}

fn compare(rust: &Path, csharp: &Path) -> bool {
    let mut all_equal = true;
    for name in UNARY.iter().copied().chain(["atan2"]) {
        let (a, b) = (read_buckets(rust, name), read_buckets(csharp, name));
        let diff: Vec<usize> = (0..a.len().min(b.len()))
            .filter(|&i| a[i] != b[i])
            .collect();
        all_equal &= diff.is_empty() && a.len() == b.len();
        let first: Vec<String> = diff.iter().take(8).map(|k| format!("{k:#06x}")).collect();
        println!(
            "{name}: {} of {} buckets differ {}",
            diff.len(),
            a.len(),
            first.join(" ")
        );
    }
    all_equal
}

#[cfg(target_os = "linux")]
fn glibc() -> bool {
    let mut all_equal = true;
    for name in UNARY {
        let (ours, theirs) = (det_unary(name), glibc_unary(name));
        let rows = parallel(BUCKET, |k| {
            let hi = k << 16;
            if hi & 0x7f80_0000 == 0x7f80_0000 {
                return (0u64, None);
            }
            let mut n = 0u64;
            let mut first = None;
            for lo in 0..BUCKET {
                let x = f32::from_bits(hi | lo);
                let (a, b) = (ours(x), theirs(x));
                if out_bits(a) != out_bits(b) {
                    n += 1;
                    first.get_or_insert((x, a, b));
                }
            }
            (n, first)
        });
        let total: u64 = rows.iter().map(|r| r.0).sum();
        all_equal &= total == 0;
        let examples: Vec<String> = rows
            .iter()
            .filter_map(|r| r.1)
            .take(4)
            .map(|(x, a, b)| format!("x={x:e} ({:#010x}) det={a:e} glibc={b:e}", x.to_bits()))
            .collect();
        println!(
            "{name}: {total} of ~4.26e9 finite inputs differ; {}",
            examples.join("; ")
        );
    }
    let mut mismatches = vec![0u64; ATAN2_BUCKETS as usize];
    fill_chunks(&mut mismatches, |start, slice| {
        let mut rng = atan2_stream(start);
        for n in slice {
            *n = atan2_pairs(&mut rng)
                .filter(|&(y, x)| out_bits(det::atan2(y, x)) != out_bits(glibc_atan2(y, x)))
                .count() as u64;
        }
    });
    let total: u64 = mismatches.iter().sum();
    let buckets = mismatches.iter().filter(|&&n| n != 0).count();
    all_equal &= total == 0;
    println!(
        "atan2: {total} finite pairs differ in {buckets} of {ATAN2_BUCKETS} buckets (2^28 generated pairs)"
    );
    all_equal
}

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let ok = match args
        .iter()
        .map(String::as_str)
        .collect::<Vec<_>>()
        .as_slice()
    {
        ["buckets", dir] => {
            buckets(Path::new(dir), None, det_unary, det::atan2);
            true
        }
        ["buckets", dir, name] if UNARY.contains(name) || *name == "atan2" => {
            buckets(Path::new(dir), Some(name), det_unary, det::atan2);
            true
        }
        #[cfg(target_os = "linux")]
        ["buckets-glibc", dir] => {
            buckets(Path::new(dir), None, glibc_unary, glibc_atan2);
            true
        }
        ["compare", rust, csharp] => compare(Path::new(rust), Path::new(csharp)),
        #[cfg(target_os = "linux")]
        ["glibc"] => glibc(),
        _ => {
            eprintln!("usage: trig buckets <dir> [function] | compare <rust-dir> <csharp-dir>");
            #[cfg(target_os = "linux")]
            eprintln!("glibc checks: trig buckets-glibc <dir> | glibc");
            std::process::exit(2);
        }
    };
    std::process::exit(if ok { 0 } else { 1 });
}
