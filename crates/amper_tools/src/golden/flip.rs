// Copyright (c) 2020-2025, NVIDIA CORPORATION & AFFILIATES. All rights reserved.
// SPDX-License-Identifier: BSD-3-Clause
// The full notice is in docs/third-party.md.

//! NVIDIA's CPU LDR-FLIP algorithm for sRGB images.
//! <https://github.com/NVlabs/flip/blob/main/src/cpp/FLIP.h>

#![allow(clippy::disallowed_methods)]

use amper_client::glam::Vec3;
use std::f32::consts::{FRAC_1_SQRT_2, PI};

const PPD: f32 = 3840.0 * (PI / 180.0);
const COLOR_EXPONENT: f32 = 0.7;
const D65: Vec3 = Vec3::new(0.950_428_55, 1.0, 1.088_900_3);
const INV_D65: Vec3 = Vec3::new(1.052_156_9, 1.0, 0.918_357_7);

pub(super) fn error_map(a: &[u8], b: &[u8], size: [usize; 2]) -> Vec<f32> {
    let linear = std::array::from_fn::<_, 256, _>(|i| {
        let s = i as f32 / 255.0;
        if s <= 0.04045 {
            s / 12.92
        } else {
            ((s + 0.055) / 1.055).powf(2.4)
        }
    });
    let spatial = spatial_filter();
    let feature = feature_filter();
    let convert = |rgba: &[u8]| {
        let opponent: Vec<_> = rgba
            .as_chunks::<4>()
            .0
            .iter()
            .map(|p| {
                let rgb = Vec3::new(
                    linear[p[0] as usize],
                    linear[p[1] as usize],
                    linear[p[2] as usize],
                );
                let [x, y, z] = (linear_to_xyz(rgb) * INV_D65).to_array();
                [116.0 * y - 16.0, 500.0 * (x - y), 200.0 * (y - z)]
            })
            .collect();
        (
            colors(&opponent, size, &spatial),
            features(&opponent, size, &feature),
        )
    };
    let (color_a, feature_a) = convert(a);
    let (color_b, feature_b) = convert(b);
    let max_color = hyab(lab_hunt(Vec3::Y), lab_hunt(Vec3::Z)).powf(COLOR_EXPONENT);
    let pivot = 0.4 * max_color;

    color_a
        .into_iter()
        .zip(color_b)
        .zip(feature_a.into_iter().zip(feature_b))
        .map(|((a, b), (fa, fb))| {
            let color = hyab(a, b).powf(COLOR_EXPONENT);
            let color = if color < pivot {
                color * (0.95 / pivot)
            } else {
                0.95 + (color - pivot) / (max_color - pivot) * 0.05
            };
            let feature = (FRAC_1_SQRT_2 * (fa[0] - fb[0]).abs().max((fa[1] - fb[1]).abs())).sqrt();
            color.powf(1.0 - feature).clamp(0.0, 1.0)
        })
        .collect()
}

fn colors(opponent: &[[f32; 3]], size: [usize; 2], filter: &[[f32; 4]]) -> Vec<Vec3> {
    let horizontal = convolve(opponent, size, filter, [0, 1, 2, 2], false);
    convolve(&horizontal, size, filter, [0, 1, 2, 3], true)
        .into_iter()
        .map(|[y, cx, cz_a, cz_b]| {
            let y = (y + 16.0) / 116.0;
            let xyz = Vec3::new(cx / 500.0 + y, y, y - (cz_a + cz_b) / 200.0) * D65;
            let rgb = Vec3::new(
                xyz.dot(Vec3::new(3.241_003_3, -1.537_398_9, -0.498_615_86)),
                xyz.dot(Vec3::new(-0.969_224_33, 1.875_930_1, 0.041_554_224)),
                xyz.dot(Vec3::new(0.055_639_423, -0.204_011_2, 1.057_148_9)),
            );
            lab_hunt(rgb.clamp(Vec3::ZERO, Vec3::ONE))
        })
        .collect()
}

fn features(opponent: &[[f32; 3]], size: [usize; 2], filter: &[[f32; 3]]) -> Vec<[f32; 2]> {
    let gray: Vec<_> = opponent.iter().map(|p| [(p[0] + 16.0) / 116.0]).collect();
    let horizontal = convolve(&gray, size, filter, [0, 0, 0], false);
    let vertical_filter: Vec<_> = filter.iter().map(|&[g, dg, ddg]| [g, dg, g, ddg]).collect();
    convolve(&horizontal, size, &vertical_filter, [1, 0, 2, 0], true)
        .into_iter()
        .map(|[dx, dy, ddx, ddy]| [(dx * dx + dy * dy).sqrt(), (ddx * ddx + ddy * ddy).sqrt()])
        .collect()
}

fn spatial_filter() -> Vec<[f32; 4]> {
    // Cz is the sum of two 2D Gaussians, each separated with a square-root amplitude.
    let radius = (3.0 * (0.04 / (2.0 * PI * PI)).sqrt() * PPD).ceil() as i32;
    let mut filter: Vec<_> = (-radius..=radius)
        .map(|i| {
            let x = i as f32 / PPD;
            let gaussian = |b: f32| (-PI * PI * x * x / b).exp();
            [
                (PI / 0.0047).sqrt() * gaussian(0.0047),
                (PI / 0.0053).sqrt() * gaussian(0.0053),
                (34.1 * (PI / 0.04).sqrt()).sqrt() * gaussian(0.04),
                (13.5 * (PI / 0.025).sqrt()).sqrt() * gaussian(0.025),
            ]
        })
        .collect();
    let sums: [f32; 4] = std::array::from_fn(|c| filter.iter().map(|w| w[c]).sum());
    let cz_norm = (sums[2] * sums[2] + sums[3] * sums[3]).sqrt();
    for weights in &mut filter {
        for (value, norm) in weights.iter_mut().zip([sums[0], sums[1], cz_norm, cz_norm]) {
            *value /= norm;
        }
    }
    filter
}

fn feature_filter() -> Vec<[f32; 3]> {
    let sigma = 0.5 * 0.082 * PPD;
    let radius = (3.0 * sigma).ceil() as i32;
    let mut filter: Vec<_> = (-radius..=radius)
        .map(|i| {
            let x = i as f32;
            let g = (-x * x / (2.0 * sigma * sigma)).exp();
            [g, -x * g, (x * x / (sigma * sigma) - 1.0) * g]
        })
        .collect();
    // Normalize each derivative's positive and negative lobes independently.
    let positive: [f32; 3] = std::array::from_fn(|c| filter.iter().map(|w| w[c].max(0.0)).sum());
    let negative: [f32; 3] = std::array::from_fn(|c| filter.iter().map(|w| (-w[c]).max(0.0)).sum());
    for weights in &mut filter {
        for (c, value) in weights.iter_mut().enumerate() {
            *value /= if *value >= 0.0 {
                positive[c]
            } else {
                negative[c]
            };
        }
    }
    filter
}

fn linear_to_xyz(rgb: Vec3) -> Vec3 {
    Vec3::new(
        rgb.dot(Vec3::new(10135552.0, 8788810.0, 4435075.0) / 24577794.0),
        rgb.dot(Vec3::new(2613072.0, 8788810.0, 887015.0) / 12288897.0),
        rgb.dot(Vec3::new(1425312.0, 8788810.0, 70074185.0) / 73733382.0),
    )
}

fn lab_hunt(rgb: Vec3) -> Vec3 {
    let delta: f32 = 6.0 / 29.0;
    let [x, y, z] = (linear_to_xyz(rgb) * INV_D65).to_array().map(|t| {
        if t > delta * delta * delta {
            t.powf(1.0 / 3.0)
        } else {
            t / (3.0 * delta * delta) + 4.0 / 29.0
        }
    });
    let lightness = 116.0 * y - 16.0;
    Vec3::new(
        lightness,
        0.01 * lightness * (500.0 * (x - y)),
        0.01 * lightness * (200.0 * (y - z)),
    )
}

fn hyab(a: Vec3, b: Vec3) -> f32 {
    let [l, a, b] = (a - b).to_array();
    l.abs() + (a * a + b * b).sqrt()
}

fn convolve<const IN: usize, const OUT: usize>(
    image: &[[f32; IN]],
    [width, height]: [usize; 2],
    filter: &[[f32; OUT]],
    channels: [usize; OUT],
    vertical: bool,
) -> Vec<[f32; OUT]> {
    let radius = (filter.len() / 2) as isize;
    let mut output = Vec::with_capacity(image.len());
    for y in 0..height {
        for x in 0..width {
            let mut pixel = [0.0; OUT];
            for (tap, weights) in filter.iter().enumerate() {
                let offset = tap as isize - radius;
                let index = if vertical {
                    y.saturating_add_signed(offset).min(height - 1) * width + x
                } else {
                    y * width + x.saturating_add_signed(offset).min(width - 1)
                };
                let input = image[index];
                for c in 0..OUT {
                    pixel[c] += weights[c] * input[channels[c]];
                }
            }
            output.push(pixel);
        }
    }
    output
}
