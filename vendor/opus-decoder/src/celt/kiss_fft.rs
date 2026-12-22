#![allow(dead_code)]

//! Minimal CELT FFT primitives for decoder path.
//!
//! This module intentionally implements only the inverse transform behavior
//! needed by the decoder. It follows the libopus scaling convention where the
//! inverse FFT is unscaled and the forward path applies `1/N`.

use core::f32::consts::PI;

/// Complex number used by CELT FFT/MDCT primitives.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) struct Complex32 {
    /// Real component.
    pub re: f32,
    /// Imaginary component.
    pub im: f32,
}

impl Complex32 {
    /// Create a complex value from real and imaginary parts.
    ///
    /// Params: `re` is the real component, `im` is the imaginary component.
    /// Returns: a new `Complex32`.
    pub const fn new(re: f32, im: f32) -> Self {
        Self { re, im }
    }
}

/// Inverse-only FFT plan for CELT decoder usage.
#[derive(Debug, Clone)]
pub(crate) struct KissFft {
    nfft: usize,
    inv_twiddles: Vec<Complex32>,
}

impl KissFft {
    /// Build an inverse FFT plan with runtime twiddle generation.
    ///
    /// Params: `nfft` is the FFT size.
    /// Returns: a plan containing precomputed inverse twiddles.
    pub fn new(nfft: usize) -> Self {
        let mut inv_twiddles = Vec::with_capacity(nfft);
        for k in 0..nfft {
            let phase = 2.0 * PI * (k as f32) / (nfft as f32);
            inv_twiddles.push(Complex32::new(phase.cos(), phase.sin()));
        }
        Self { nfft, inv_twiddles }
    }

    /// Return FFT size configured in this plan.
    ///
    /// Params: none.
    /// Returns: number of points in the transform.
    pub fn len(&self) -> usize {
        self.nfft
    }

    /// Compute unscaled inverse FFT.
    ///
    /// Params: `input` is frequency-domain complex spectrum, `output` is
    /// destination time-domain buffer and must have length `self.len()`.
    /// Returns: `Ok(())` on success, otherwise a static validation error.
    pub fn ifft(&self, input: &[Complex32], output: &mut [Complex32]) -> Result<(), &'static str> {
        if input.len() != self.nfft || output.len() != self.nfft {
            return Err("kiss_fft length mismatch");
        }
        for out in output.iter_mut() {
            *out = Complex32::new(0.0, 0.0);
        }
        for (n, out) in output.iter_mut().enumerate() {
            let mut acc_re = 0.0f32;
            let mut acc_im = 0.0f32;
            for (k, xk) in input.iter().enumerate() {
                let tw = self.inv_twiddles[(k * n) % self.nfft];
                acc_re += xk.re * tw.re - xk.im * tw.im;
                acc_im += xk.re * tw.im + xk.im * tw.re;
            }
            *out = Complex32::new(acc_re, acc_im);
        }
        Ok(())
    }

    /// Compute unscaled forward FFT.
    ///
    /// Params: `input` is time-domain complex vector, `output` is destination
    /// frequency-domain buffer and must have length `self.len()`.
    /// Returns: `Ok(())` on success, otherwise a static validation error.
    pub fn fft(&self, input: &[Complex32], output: &mut [Complex32]) -> Result<(), &'static str> {
        if input.len() != self.nfft || output.len() != self.nfft {
            return Err("kiss_fft length mismatch");
        }
        for out in output.iter_mut() {
            *out = Complex32::new(0.0, 0.0);
        }
        for (n, out) in output.iter_mut().enumerate() {
            let mut acc_re = 0.0f32;
            let mut acc_im = 0.0f32;
            for (k, xk) in input.iter().enumerate() {
                let tw = self.inv_twiddles[(k * n) % self.nfft];
                // Conjugate inverse twiddle gives forward phase.
                acc_re += xk.re * tw.re + xk.im * tw.im;
                acc_im += -xk.re * tw.im + xk.im * tw.re;
            }
            *out = Complex32::new(acc_re, acc_im);
        }
        Ok(())
    }
}

/// Forward FFT plan for flat interleaved `[re0, im0, re1, im1, ...]` buffers.
///
/// Mixed radix 4, 2, 3 and 5, which covers every CELT size (480, 240, 120 and
/// 60). It works in `f64` and rounds once at the end, as the direct sum it
/// replaces did.
#[derive(Debug, Clone)]
pub(crate) struct ForwardFft {
    /// `exp(-2 pi i k / n)` for `k` in `0..n`.
    twiddles: Vec<(f64, f64)>,
}

impl ForwardFft {
    /// Build a plan for `n` complex points.
    ///
    /// # Panics
    /// If `n` is zero or has a prime factor above 5.
    pub fn new(n: usize) -> Self {
        let mut rest = n;
        while rest > 1 {
            rest /= radix(rest);
        }
        assert_eq!(rest, 1, "empty FFT");
        let step = -2.0 * core::f64::consts::PI / n as f64;
        let twiddles = (0..n)
            .map(|k| {
                let (sin, cos) = (step * k as f64).sin_cos();
                (cos, sin)
            })
            .collect();
        Self { twiddles }
    }

    /// Number of complex points in the transform.
    pub fn len(&self) -> usize {
        self.twiddles.len()
    }

    /// Write the unscaled forward transform of `input` to `output`.
    ///
    /// # Panics
    /// If either buffer holds fewer than `2 * self.len()` values.
    pub fn process(&self, input: &[f32], output: &mut [f32]) {
        let n = self.len();
        assert!(input.len() >= 2 * n && output.len() >= 2 * n);
        let mut work = vec![(0.0, 0.0); n];
        self.stage(input, 0, 1, &mut work);
        for (out, (re, im)) in output.chunks_exact_mut(2).zip(work) {
            out[0] = re as f32;
            out[1] = im as f32;
        }
    }

    /// Transform `out.len()` points of `input`, taken every `stride` from `start`.
    fn stage(&self, input: &[f32], start: usize, stride: usize, out: &mut [(f64, f64)]) {
        let n = out.len();
        if n == 1 {
            out[0] = (input[2 * start] as f64, input[2 * start + 1] as f64);
            return;
        }
        let radix = radix(n);
        let span = n / radix;
        for (q, part) in out.chunks_exact_mut(span).enumerate() {
            self.stage(input, start + q * stride, stride * radix, part);
        }
        let total = self.len();
        let mut terms = [(0.0, 0.0); 5];
        for k in 0..span {
            for (q, term) in terms[..radix].iter_mut().enumerate() {
                *term = mul(out[q * span + k], self.twiddles[q * k * stride]);
            }
            for j in 0..radix {
                let mut sum = terms[0];
                for (q, &term) in terms[..radix].iter().enumerate().skip(1) {
                    let (re, im) = mul(term, self.twiddles[(q * j % radix) * (total / radix)]);
                    sum = (sum.0 + re, sum.1 + im);
                }
                out[j * span + k] = sum;
            }
        }
    }
}

/// The factor the next stage of an `n`-point transform splits off.
fn radix(n: usize) -> usize {
    *[4, 2, 3, 5]
        .iter()
        .find(|&&radix| n > 0 && n % radix == 0)
        .expect("FFT size has a factor other than 2, 3 and 5")
}

fn mul(a: (f64, f64), b: (f64, f64)) -> (f64, f64) {
    (a.0 * b.0 - a.1 * b.1, a.0 * b.1 + a.1 * b.0)
}

#[cfg(test)]
mod tests {
    use super::{Complex32, ForwardFft, KissFft};
    use core::f32::consts::PI;

    /// Compute libopus-style forward DFT with `1/N` scaling for tests.
    ///
    /// Params: `input` is time-domain complex vector.
    /// Returns: scaled frequency-domain vector.
    fn forward_scaled(input: &[Complex32]) -> Vec<Complex32> {
        let n = input.len();
        let mut out = vec![Complex32::new(0.0, 0.0); n];
        for (k, yk) in out.iter_mut().enumerate() {
            let mut acc_re = 0.0f32;
            let mut acc_im = 0.0f32;
            for (n_idx, xn) in input.iter().enumerate() {
                let phase = -2.0 * PI * (k as f32) * (n_idx as f32) / (n as f32);
                let c = phase.cos();
                let s = phase.sin();
                acc_re += xn.re * c - xn.im * s;
                acc_im += xn.re * s + xn.im * c;
            }
            *yk = Complex32::new(acc_re / (n as f32), acc_im / (n as f32));
        }
        out
    }

    #[test]
    fn ifft_roundtrip_matches_input() {
        let n = 60usize;
        let fft = KissFft::new(n);
        let mut input = Vec::with_capacity(n);
        for i in 0..n {
            let t = i as f32 / n as f32;
            input.push(Complex32::new(
                (2.0 * PI * 3.0 * t).sin(),
                (2.0 * PI * 5.0 * t).cos(),
            ));
        }
        let freq = forward_scaled(&input);
        let mut recon = vec![Complex32::new(0.0, 0.0); n];
        fft.ifft(&freq, &mut recon).expect("ifft must succeed");
        for (a, b) in input.iter().zip(recon.iter()) {
            assert!(
                (a.re - b.re).abs() < 2e-5,
                "re mismatch: {} vs {}",
                a.re,
                b.re
            );
            assert!(
                (a.im - b.im).abs() < 2e-5,
                "im mismatch: {} vs {}",
                a.im,
                b.im
            );
        }
    }

    #[test]
    fn forward_fft_matches_the_direct_sum() {
        // Every size CELT uses, then one of each radix.
        for n in [480usize, 240, 120, 60, 5, 4, 3, 2, 1] {
            let mut seed = 0x2545_f491u32;
            let input: Vec<f32> = (0..2 * n)
                .map(|_| {
                    seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
                    seed as i32 as f32 / i32::MAX as f32
                })
                .collect();
            let mut output = vec![0.0f32; 2 * n];
            ForwardFft::new(n).process(&input, &mut output);
            for k in 0..n {
                let (mut re, mut im) = (0.0f64, 0.0f64);
                for j in 0..n {
                    let angle = -2.0 * core::f64::consts::PI * (k * j % n) as f64 / n as f64;
                    let (sin, cos) = angle.sin_cos();
                    let (a, b) = (input[2 * j] as f64, input[2 * j + 1] as f64);
                    re += a * cos - b * sin;
                    im += a * sin + b * cos;
                }
                let error = (output[2 * k] as f64 - re)
                    .abs()
                    .max((output[2 * k + 1] as f64 - im).abs());
                assert!(error < 1e-5, "n {n} bin {k}: off by {error:e}");
            }
        }
    }
}
