use super::{MODES, Pbits, TWO_ANCHORS, TWO_SUBSETS, weight};

type Pixels = [[u8; 4]; 16];

#[derive(Clone, Copy)]
struct Fit {
    error: u32,
    codes: [[u8; 4]; 2],
    pbits: [u8; 2],
    indices: [u8; 16],
}

impl Fit {
    const EMPTY: Self = Self {
        error: u32::MAX,
        codes: [[0; 4]; 2],
        pbits: [0; 2],
        indices: [0; 16],
    };

    fn fix_anchor(&mut self, anchor: usize, mask: u16, bits: u32) {
        let half = 1 << (bits - 1);
        if self.indices[anchor] >= half {
            self.codes.swap(0, 1);
            self.pbits.swap(0, 1);
            for i in texels(mask) {
                self.indices[i] ^= 2 * half - 1;
            }
        }
    }
}

#[derive(Clone, Copy)]
struct Line {
    start: usize,
    channels: usize,
    bits: u32,
    pbits: Pbits,
    index_bits: u32,
}

impl Line {
    fn color(mode: usize) -> Self {
        let mode = MODES[mode];
        Self {
            start: 0,
            channels: if mode.alpha_index_bits == 0 && mode.alpha_bits != 0 {
                4
            } else {
                3
            },
            bits: mode.color_bits,
            pbits: mode.pbits,
            index_bits: mode.index_bits,
        }
    }

    fn fit(self, pixels: &Pixels, mask: u16, mut endpoints: [[f32; 4]; 2]) -> Fit {
        let mut best = Fit::EMPTY;
        let patterns: &[[u8; 2]] = match self.pbits {
            // Opaque tiles must remain opaque even when the RGB parity prefers another p-bit.
            Pbits::PerEndpoint if self.channels == 4 && pixels.iter().all(|p| p[3] == 255) => {
                &[[1, 1]]
            }
            Pbits::None => &[[0, 0]],
            Pbits::Shared => &[[0, 0], [1, 1]],
            Pbits::PerEndpoint => &[[0, 0], [1, 1], [0, 1], [1, 0]],
        };
        for _ in 0..3 {
            let previous = best.error;
            for &pbits in patterns {
                let mut codes = [[0; 4]; 2];
                let mut expanded = [[0; 4]; 2];
                let has_pbit = u32::from(self.pbits != Pbits::None);
                let width = self.bits + has_pbit;
                let step = (1 << has_pbit) as f32;
                let scale = ((1 << width) - 1) as f32 / 255.0;
                for end in 0..2 {
                    for c in self.start..self.start + self.channels {
                        let code = ((endpoints[end][c] * scale - f32::from(pbits[end])) / step)
                            .round()
                            .clamp(0.0, ((1 << self.bits) - 1) as f32)
                            as u8;
                        codes[end][c] = code;
                        let msb =
                            ((u16::from(code) << has_pbit) | u16::from(pbits[end])) << (8 - width);
                        expanded[end][c] = msb | (msb >> width);
                    }
                }
                let count = 1 << self.index_bits;
                let mut palette = [[0; 4]; 16];
                for (index, entry) in palette[..count].iter_mut().enumerate() {
                    let w = weight(self.index_bits, index);
                    *entry = std::array::from_fn(|c| {
                        (expanded[0][c] * (64 - w) + expanded[1][c] * w + 32) >> 6
                    });
                }
                let mut error = 0;
                let mut indices = [0; 16];
                for i in texels(mask) {
                    let mut closest = (u32::MAX, 0);
                    for (index, color) in palette[..count].iter().enumerate() {
                        let distance = match (self.start, self.channels) {
                            (3, 1) => squared(pixels[i][3], color[3]),
                            (0, 3) => {
                                squared(pixels[i][0], color[0])
                                    + squared(pixels[i][1], color[1])
                                    + squared(pixels[i][2], color[2])
                            }
                            _ => {
                                squared(pixels[i][0], color[0])
                                    + squared(pixels[i][1], color[1])
                                    + squared(pixels[i][2], color[2])
                                    + squared(pixels[i][3], color[3])
                            }
                        };
                        if distance < closest.0 {
                            closest = (distance, index as u8);
                        }
                    }
                    error += closest.0;
                    if error >= best.error {
                        break;
                    }
                    indices[i] = closest.1;
                }
                if error < best.error {
                    best = Fit {
                        error,
                        codes,
                        pbits,
                        indices,
                    };
                }
            }
            if best.error == 0 || best.error == previous {
                break;
            }
            let mut aa = 0.0;
            let mut ab = 0.0;
            let mut bb = 0.0;
            let mut ax = [0.0; 4];
            let mut bx = [0.0; 4];
            for i in texels(mask) {
                let b = f32::from(weight(self.index_bits, best.indices[i] as usize)) / 64.0;
                let a = 1.0 - b;
                aa += a * a;
                ab += a * b;
                bb += b * b;
                for c in self.start..self.start + self.channels {
                    ax[c] += a * f32::from(pixels[i][c]);
                    bx[c] += b * f32::from(pixels[i][c]);
                }
            }
            let determinant = aa * bb - ab * ab;
            if determinant <= 0.0 {
                break;
            }
            endpoints = [
                std::array::from_fn(|c| (bb * ax[c] - ab * bx[c]) / determinant),
                std::array::from_fn(|c| (aa * bx[c] - ab * ax[c]) / determinant),
            ];
        }
        best
    }
}

fn squared(pixel: u8, color: u16) -> u32 {
    (i32::from(pixel) - i32::from(color)).pow(2) as u32
}

fn texels(mut mask: u16) -> impl Iterator<Item = usize> {
    std::iter::from_fn(move || {
        if mask == 0 {
            return None;
        }
        let i = mask.trailing_zeros() as usize;
        mask &= mask - 1;
        Some(i)
    })
}

fn principal_endpoints<const N: usize>(pixels: &Pixels, mask: u16) -> [[f32; 4]; 2] {
    let count = mask.count_ones() as f32;
    let mut sum = [0.0; N];
    let mut products = [[0.0; N]; N];
    for i in texels(mask) {
        let p: [f32; N] = std::array::from_fn(|c| f32::from(pixels[i][c]));
        for r in 0..N {
            sum[r] += p[r];
            for c in r..N {
                products[r][c] += p[r] * p[c];
            }
        }
    }
    for r in 0..N {
        for c in r..N {
            let covariance = products[r][c] - sum[r] * sum[c] / count;
            products[r][c] = covariance;
            products[c][r] = covariance;
        }
    }
    let major = (0..N)
        .max_by(|&a, &b| products[a][a].total_cmp(&products[b][b]))
        .expect("at least one channel");
    let mean = sum.map(|s| s / count);
    let mut axis = products[major];
    for _ in 0..4 {
        let scale = axis.iter().fold(0.0_f32, |a, b| a.max(b.abs()));
        if scale == 0.0 {
            return [std::array::from_fn(|c| mean.get(c).copied().unwrap_or(0.0)); 2];
        }
        axis = axis.map(|v| v / scale);
        axis = products.map(|row| row.iter().zip(axis).map(|(a, b)| a * b).sum());
    }
    let norm = axis.iter().map(|v| v * v).sum::<f32>().sqrt();
    axis = axis.map(|v| v / norm);
    let mut range = [f32::INFINITY, f32::NEG_INFINITY];
    for i in texels(mask) {
        let position = (0..N)
            .map(|c| (f32::from(pixels[i][c]) - mean[c]) * axis[c])
            .sum::<f32>();
        range = [range[0].min(position), range[1].max(position)];
    }
    range.map(|end| std::array::from_fn(|c| if c < N { mean[c] + axis[c] * end } else { 0.0 }))
}

// Rank all 64 partitions from their two RGB covariance matrices. The Frobenius norm
// approximates the principal eigenvalue; the remaining variance estimates error off the line.
// Nibble tables sum the moments without revisiting every texel for each partition.
fn partitions(pixels: &Pixels) -> [usize; 4] {
    let add = |a: [i32; 9], b: [i32; 9]| std::array::from_fn(|i| a[i] + b[i]);
    let mut sums = [[[0; 9]; 16]; 4];
    for (row, entries) in sums.iter_mut().enumerate() {
        for mask in 1..16_usize {
            let [r, g, b, _] = pixels[row * 4 + mask.trailing_zeros() as usize].map(i32::from);
            entries[mask] = add(
                entries[mask & (mask - 1)],
                [r, g, b, r * r, g * g, b * b, r * g, r * b, g * b],
            );
        }
    }
    let total = sums.iter().fold([0; 9], |sum, row| add(sum, row[15]));
    let residual = |moments: [i32; 9], n: f32| {
        let [r, g, b, rr, gg, bb, rg, rb, gb] = moments.map(|x| x as f32);
        let [rr, gg, bb] = [rr - r * r / n, gg - g * g / n, bb - b * b / n];
        let [rg, rb, gb] = [rg - r * g / n, rb - r * b / n, gb - g * b / n];
        let trace = rr + gg + bb;
        trace * 1.025 - (rr * rr + gg * gg + bb * bb + 2.0 * (rg * rg + rb * rb + gb * gb)).sqrt()
    };
    let mut best = [(f32::INFINITY, 0); 4];
    for (id, mask) in TWO_SUBSETS.into_iter().enumerate() {
        let mut selected = [0; 9];
        for (row, entries) in sums.iter().enumerate() {
            selected = add(selected, entries[(usize::from(mask) >> (4 * row)) & 15]);
        }
        let n = mask.count_ones() as f32;
        let error = residual(selected, n)
            + residual(std::array::from_fn(|i| total[i] - selected[i]), 16.0 - n);
        if let Some(rank) = best.iter().position(|&(score, _)| error < score) {
            best[rank..].rotate_right(1);
            best[rank] = (error, id);
        }
    }
    best.map(|(_, id)| id)
}

fn solid(pixel: [u8; 4]) -> [u8; 16] {
    // Mode 5 has an independent 8-bit alpha endpoint. The RGB endpoints bracket each
    // byte with two adjacent 7-bit codes, so their one-third interpolant is exact.
    let expand = |code: u8| code * 2 + (code >> 6);
    let mut color = Fit::EMPTY;
    let mut alpha = Fit::EMPTY;
    for (c, value) in pixel[..3].iter().copied().enumerate() {
        let mut low = value / 2;
        if expand(low) > value {
            low -= 1;
        }
        let high = (low + 1).min(127);
        let [a, b] = if value == expand(low) {
            [low, low]
        } else if value - expand(low) <= expand(high) - value {
            [low, high]
        } else {
            [high, low]
        };
        color.codes[0][c] = a;
        color.codes[1][c] = b;
    }
    color.indices.fill(1);
    alpha.codes[0][3] = pixel[3];
    alpha.codes[1][3] = pixel[3];
    pack(5, 0, 0, color, alpha)
}

pub(in crate::texture) fn encode(pixels: &Pixels) -> [u8; 16] {
    if pixels.iter().all(|p| *p == pixels[0]) {
        return solid(pixels[0]);
    }
    let mut primary =
        Line::color(6).fit(pixels, u16::MAX, principal_endpoints::<4>(pixels, u16::MAX));
    let mut secondary = Fit::EMPTY;
    let mut mode = 6;
    let mut partition = 0;
    let mut rotation = 0;
    let mut error = primary.error;
    if error != 0 && pixels.iter().all(|p| p[3] == 255) {
        for candidate in partitions(pixels) {
            if error == 0 {
                break;
            }
            let mask = TWO_SUBSETS[candidate];
            let endpoints = [
                principal_endpoints::<3>(pixels, !mask),
                principal_endpoints::<3>(pixels, mask),
            ];
            for id in [1, 3] {
                let line = Line::color(id);
                let a = line.fit(pixels, !mask, endpoints[0]);
                if a.error >= error {
                    continue;
                }
                let b = line.fit(pixels, mask, endpoints[1]);
                if a.error + b.error < error {
                    (mode, partition, primary, secondary) = (id, candidate, a, b);
                    error = a.error + b.error;
                }
            }
        }
    } else if error != 0 {
        let alpha_line = Line {
            start: 3,
            channels: 1,
            bits: 8,
            pbits: Pbits::None,
            index_bits: 2,
        };
        for rot in 0..4 {
            if error == 0 {
                break;
            }
            let mut rotated = *pixels;
            if rot != 0 {
                for p in &mut rotated {
                    p.swap(3, rot - 1);
                }
            }
            let color = Line::color(5).fit(
                &rotated,
                u16::MAX,
                principal_endpoints::<3>(&rotated, u16::MAX),
            );
            if color.error >= error {
                continue;
            }
            let (min, max) = rotated
                .iter()
                .fold((255, 0), |(min, max), p| (min.min(p[3]), max.max(p[3])));
            let alpha = alpha_line.fit(
                &rotated,
                u16::MAX,
                [
                    [0.0, 0.0, 0.0, f32::from(min)],
                    [0.0, 0.0, 0.0, f32::from(max)],
                ],
            );
            if color.error + alpha.error < error {
                (mode, rotation, primary, secondary) = (5, rot, color, alpha);
                error = color.error + alpha.error;
            }
        }
    }
    pack(mode, partition, rotation, primary, secondary)
}

fn pack(id: usize, partition: usize, rotation: usize, mut a: Fit, mut b: Fit) -> [u8; 16] {
    let mode = MODES[id];
    let mask = if mode.subsets == 2 {
        TWO_SUBSETS[partition]
    } else {
        0
    };
    let anchors = if mode.subsets == 2 {
        TWO_ANCHORS[partition]
    } else {
        1
    };
    a.fix_anchor(0, !mask, mode.index_bits);
    if mode.subsets == 2 {
        b.fix_anchor(
            (anchors & !1).trailing_zeros() as usize,
            mask,
            mode.index_bits,
        );
    } else if id == 5 {
        b.fix_anchor(0, u16::MAX, mode.alpha_index_bits);
        for (a, b) in a.codes.iter_mut().zip(b.codes) {
            a[3] = b[3];
        }
    }
    let mut data = 1_u128 << id;
    let mut offset = id as u32 + 1;
    let mut write = |value: u8, bits: u32| {
        if bits != 0 {
            data |= u128::from(value) << offset;
            offset += bits;
        }
    };
    write(partition as u8, mode.partition_bits);
    if id == 5 {
        write(rotation as u8, 2);
    }
    let subsets = [a, b];
    for (c, width) in [
        mode.color_bits,
        mode.color_bits,
        mode.color_bits,
        mode.alpha_bits,
    ]
    .into_iter()
    .enumerate()
    {
        for subset in &subsets[..mode.subsets] {
            for endpoint in subset.codes {
                write(endpoint[c], width);
            }
        }
    }
    for subset in &subsets[..mode.subsets] {
        match mode.pbits {
            Pbits::None => {}
            Pbits::Shared => write(subset.pbits[0], 1),
            Pbits::PerEndpoint => {
                write(subset.pbits[0], 1);
                write(subset.pbits[1], 1);
            }
        }
    }
    for (i, (first, second)) in a.indices.into_iter().zip(b.indices).enumerate() {
        let index = if mask & (1 << i) == 0 { first } else { second };
        write(index, mode.index_bits - u32::from(anchors & (1 << i) != 0));
    }
    if id == 5 {
        for (i, index) in b.indices.into_iter().enumerate() {
            write(index, mode.alpha_index_bits - u32::from(i == 0));
        }
    }
    debug_assert_eq!(offset, 128);
    data.to_le_bytes()
}
