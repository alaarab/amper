//! Pixel error maps, masked score summaries and comparison images.

use super::flip;
use amper_client::{Error, capture::Image};
use serde::{Deserialize, Serialize};

/// Lower FLIP and higher SSIM are better.
#[derive(Clone, Copy, Debug, Deserialize, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Scores {
    /// Average perceptual error across selected pixels, from zero to one.
    pub flip_mean: f64,
    /// Nearest-rank 99th percentile of pixel errors from zero to one, highlighting local
    /// differences.
    pub flip_p99: f64,
    /// Mean structural similarity of Rec. 709 luma from −1 to 1. Identical RGBA buffers score
    /// exactly 1, while alpha-only changes can produce a score just below 1 through rounding.
    pub ssim: f64,
}

impl Scores {
    pub(super) fn valid(self) -> bool {
        (0.0..=1.0).contains(&self.flip_mean)
            && (0.0..=1.0).contains(&self.flip_p99)
            && (-1.0..=1.0).contains(&self.ssim)
    }

    pub(super) fn meets(self, limit: Self) -> bool {
        self.flip_mean <= limit.flip_mean
            && self.flip_p99 <= limit.flip_p99
            && self.ssim >= limit.ssim
    }
}

pub(super) struct MetricMaps {
    flip: Vec<f32>,
    ssim: Vec<f64>,
}

impl MetricMaps {
    /// Compute per-pixel FLIP and SSIM maps once for all regions.
    ///
    /// # Errors
    ///
    /// Rejects unequal, empty or overflowing dimensions and incorrectly sized RGBA buffers.
    pub fn compare(reference: &Image, actual: &Image) -> Result<Self, Error> {
        let [w, h] = [reference.width as usize, reference.height as usize];
        if w == 0 || h == 0 || [reference.width, reference.height] != [actual.width, actual.height]
        {
            return Err("comparison requires equal, nonzero image dimensions".into());
        }
        let pixels = w.checked_mul(h).ok_or("image dimensions are too large")?;
        let bytes = pixels
            .checked_mul(4)
            .ok_or("image dimensions are too large")?;
        let a = &reference.rgba;
        let b = &actual.rgba;
        if a.len() != bytes || b.len() != bytes {
            return Err("comparison requires tightly packed RGBA images".into());
        }
        if a == b {
            return Ok(Self {
                flip: vec![0.0; pixels],
                ssim: vec![1.0; pixels],
            });
        }
        Ok(Self {
            flip: flip::error_map(a, b, [w, h]),
            ssim: ssim_map(a, b, [w, h]),
        })
    }

    /// Summarize all pixels or only those marked true in row-major order.
    ///
    /// # Errors
    ///
    /// Rejects a selection containing no pixels.
    ///
    /// # Panics
    ///
    /// Panics if the mask is shorter than the pixel count.
    pub fn score(&self, mask: Option<&[bool]>) -> Result<Scores, Error> {
        let mut distribution = Vec::with_capacity(self.flip.len());
        let mut flip_sum = 0.0;
        let mut ssim_sum = 0.0;
        for (i, (&flip, &ssim)) in self.flip.iter().zip(&self.ssim).enumerate() {
            if mask.is_none_or(|mask| mask[i]) {
                distribution.push(flip);
                flip_sum += f64::from(flip);
                ssim_sum += ssim;
            }
        }
        let count = distribution.len();
        if count == 0 {
            return Err("mask selects no pixels".into());
        }
        // Nearest-rank percentile, with the highest score selected for small masks.
        let rank = count - count / 100 - 1;
        let (_, p99, _) = distribution.select_nth_unstable_by(rank, f32::total_cmp);
        Ok(Scores {
            flip_mean: flip_sum / count as f64,
            flip_p99: f64::from(*p99),
            ssim: ssim_sum / count as f64,
        })
    }

    /// Place the reference, rendered image and FLIP heat map side by side.
    ///
    /// # Panics
    ///
    /// Panics for zero reference width or an unsupported buffer capacity. With overflow checks, the
    /// row stride, tripled buffer length or tripled width can also overflow and panic.
    pub fn montage(&self, reference: &Image, actual: &Image) -> Image {
        let stride = reference.width as usize * 4;
        let mut rgba = Vec::with_capacity(reference.rgba.len() * 3);
        for ((left, middle), heat) in reference
            .rgba
            .chunks_exact(stride)
            .zip(actual.rgba.chunks_exact(stride))
            .zip(self.flip.chunks_exact(reference.width as usize))
        {
            rgba.extend_from_slice(left);
            rgba.extend_from_slice(middle);
            for &error in heat {
                rgba.extend_from_slice(&heat_color(error));
            }
        }
        Image {
            width: reference.width * 3,
            height: reference.height,
            rgba,
        }
    }
}

#[allow(clippy::disallowed_methods)]
fn heat_color(error: f32) -> [u8; 4] {
    const STOPS: [[f32; 3]; 5] = [
        [0.0, 0.0, 0.0],
        [82.0, 20.0, 117.0],
        [181.0, 54.0, 122.0],
        [251.0, 136.0, 97.0],
        [252.0, 253.0, 191.0],
    ];
    let scale = error * (STOPS.len() - 1) as f32;
    let index = (scale as usize).min(STOPS.len() - 2);
    let fraction = scale - index as f32;
    let mix = |c: usize| {
        (STOPS[index][c] + fraction * (STOPS[index + 1][c] - STOPS[index][c])).round() as u8
    };
    [mix(0), mix(1), mix(2), 255]
}

fn ssim_map(a: &[u8], b: &[u8], size: [usize; 2]) -> Vec<f64> {
    // Wang et al. 2004, eq. 13. Compare Rec. 709 luma of the encoded sRGB
    // pixels with an 11x11 Gaussian window and edge replication.
    let luma = |p: &[u8]| {
        (0.2126 * f64::from(p[0]) + 0.7152 * f64::from(p[1]) + 0.0722 * f64::from(p[2])) / 255.0
    };
    let (a, _) = a.as_chunks::<4>();
    let (b, _) = b.as_chunks::<4>();
    let moments: Vec<_> = a
        .iter()
        .zip(b)
        .map(|(a, b)| {
            let a = luma(a);
            let b = luma(b);
            [a, b, a * a, b * b, a * b]
        })
        .collect();
    let mut weights: [f64; 11] = std::array::from_fn(|i| {
        let x = i as f64 - 5.0;
        (-x * x / (2.0 * 1.5 * 1.5)).exp()
    });
    let sum: f64 = weights.iter().sum();
    for w in &mut weights {
        *w /= sum;
    }
    let horizontal = blur_moments(&moments, size, &weights, false);
    drop(moments);
    blur_moments(&horizontal, size, &weights, true)
        .into_iter()
        .map(|[a, b, aa, bb, ab]| {
            let variance_a = (aa - a * a).max(0.0);
            let variance_b = (bb - b * b).max(0.0);
            let covariance = ab - a * b;
            let c1 = 0.01 * 0.01;
            let c2 = 0.03 * 0.03;
            ((2.0 * a * b + c1) * (2.0 * covariance + c2)
                / ((a * a + b * b + c1) * (variance_a + variance_b + c2)))
                .clamp(-1.0, 1.0)
        })
        .collect()
}

fn blur_moments(
    moments: &[[f64; 5]],
    [width, height]: [usize; 2],
    weights: &[f64; 11],
    vertical: bool,
) -> Vec<[f64; 5]> {
    let mut output = Vec::with_capacity(moments.len());
    for y in 0..height {
        for x in 0..width {
            let mut pixel = [0.0; 5];
            for (tap, &weight) in weights.iter().enumerate() {
                let offset = tap as isize - 5;
                let index = if vertical {
                    y.saturating_add_signed(offset).min(height - 1) * width + x
                } else {
                    y * width + x.saturating_add_signed(offset).min(width - 1)
                };
                for (sum, value) in pixel.iter_mut().zip(moments[index]) {
                    *sum += weight * value;
                }
            }
            output.push(pixel);
        }
    }
    output
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn metric_scores_match_an_independent_spatial_filter_fixture() -> Result<(), Error> {
        let rgba = [32, 40, 48, 255].repeat(19 * 15);
        let reference = Image {
            width: 19,
            height: 15,
            rgba,
        };
        let mut perturbed = reference.clone();
        let mut mask = vec![false; 19 * 15];
        for y in 5..10 {
            for x in 8..11 {
                let i = y * 19 + x;
                perturbed.rgba[i * 4..i * 4 + 4].copy_from_slice(&[210, 80, 30, 255]);
                mask[i] = true;
            }
        }
        let identical = MetricMaps::compare(&perturbed, &perturbed)?;
        let perfect = Scores {
            flip_mean: 0.0,
            flip_p99: 0.0,
            ssim: 1.0,
        };
        assert_eq!(identical.score(None)?, perfect);
        assert_eq!(identical.score(Some(&mask))?, perfect);

        // Independently calculated via direct 2D convolutions in double precision
        // from NVIDIA's LDR-FLIP equations and Wang et al. eq. 13.
        let maps = MetricMaps::compare(&reference, &perturbed)?;
        for (actual, expected) in [
            (maps.score(None)?, [0.150770456, 0.945302220, 0.710123447]),
            (
                maps.score(Some(&mask))?,
                [0.861569275, 0.963991993, 0.045622330],
            ),
        ] {
            println!("{actual:?}");
            for (value, expected) in [actual.flip_mean, actual.flip_p99, actual.ssim]
                .into_iter()
                .zip(expected)
            {
                assert!(
                    (value - expected).abs() < 0.000_01,
                    "metric {value} differs from {expected}"
                );
            }
        }
        Ok(())
    }
}
