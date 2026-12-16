mod encode;
pub(super) use encode::encode;

// BC7 format partition and fix-up tables. Row-major texels occupy the low bits first.

// Table data checked against https://github.com/richgel999/bc7enc_rdo/blob/master/bc7decomp.cpp.

const TWO_SUBSETS: [u16; 64] = [
    0xcccc, 0x8888, 0xeeee, 0xecc8, 0xc880, 0xfeec, 0xfec8, 0xec80, 0xc800, 0xffec, 0xfe80, 0xe800,
    0xffe8, 0xff00, 0xfff0, 0xf000, 0xf710, 0x008e, 0x7100, 0x08ce, 0x008c, 0x7310, 0x3100, 0x8cce,
    0x088c, 0x3110, 0x6666, 0x366c, 0x17e8, 0x0ff0, 0x718e, 0x399c, 0xaaaa, 0xf0f0, 0x5a5a, 0x33cc,
    0x3c3c, 0x55aa, 0x9696, 0xa55a, 0x73ce, 0x13c8, 0x324c, 0x3bdc, 0x6996, 0xc33c, 0x9966, 0x0660,
    0x0272, 0x04e4, 0x4e40, 0x2720, 0xc936, 0x936c, 0x39c6, 0x639c, 0x9336, 0x9cc6, 0x817e, 0xe718,
    0xccf0, 0x0fcc, 0x7744, 0xee22,
];

const THREE_SUBSETS: [u32; 64] = [
    0xaa685050, 0x6a5a5040, 0x5a5a4200, 0x5450a0a8, 0xa5a50000, 0xa0a05050, 0x5555a0a0, 0x5a5a5050,
    0xaa550000, 0xaa555500, 0xaaaa5500, 0x90909090, 0x94949494, 0xa4a4a4a4, 0xa9a59450, 0x2a0a4250,
    0xa5945040, 0x0a425054, 0xa5a5a500, 0x55a0a0a0, 0xa8a85454, 0x6a6a4040, 0xa4a45000, 0x1a1a0500,
    0x0050a4a4, 0xaaa59090, 0x14696914, 0x69691400, 0xa08585a0, 0xaa821414, 0x50a4a450, 0x6a5a0200,
    0xa9a58000, 0x5090a0a8, 0xa8a09050, 0x24242424, 0x00aa5500, 0x24924924, 0x24499224, 0x50a50a50,
    0x500aa550, 0xaaaa4444, 0x66660000, 0xa5a0a5a0, 0x50a050a0, 0x69286928, 0x44aaaa44, 0x66666600,
    0xaa444444, 0x54a854a8, 0x95809580, 0x96969600, 0xa85454a8, 0x80959580, 0xaa141414, 0x96960000,
    0xaaaa1414, 0xa05050a0, 0xa0a5a5a0, 0x96000000, 0x40804080, 0xa9a8a9a8, 0xaaaaaa44, 0x2a4a5254,
];

const TWO_ANCHORS: [u16; 64] = [
    0x8001, 0x8001, 0x8001, 0x8001, 0x8001, 0x8001, 0x8001, 0x8001, 0x8001, 0x8001, 0x8001, 0x8001,
    0x8001, 0x8001, 0x8001, 0x8001, 0x8001, 0x0005, 0x0101, 0x0005, 0x0005, 0x0101, 0x0101, 0x8001,
    0x0005, 0x0101, 0x0005, 0x0005, 0x0101, 0x0101, 0x0005, 0x0005, 0x8001, 0x8001, 0x0041, 0x0101,
    0x0005, 0x0101, 0x8001, 0x8001, 0x0005, 0x0101, 0x0005, 0x0005, 0x0005, 0x8001, 0x8001, 0x0041,
    0x0041, 0x0005, 0x0041, 0x0101, 0x8001, 0x8001, 0x0005, 0x0005, 0x8001, 0x8001, 0x8001, 0x8001,
    0x8001, 0x0005, 0x0005, 0x8001,
];

const THREE_ANCHORS: [u16; 64] = [
    0x8009, 0x0109, 0x8101, 0x8009, 0x8101, 0x8009, 0x8009, 0x8101, 0x8101, 0x8101, 0x8041, 0x8041,
    0x8041, 0x8021, 0x8009, 0x0109, 0x8009, 0x0109, 0x8101, 0x8009, 0x8009, 0x0109, 0x8041, 0x0501,
    0x0029, 0x8101, 0x0141, 0x0441, 0x8101, 0x8021, 0x8401, 0x8101, 0x8101, 0x8009, 0x8009, 0x0421,
    0x0441, 0x0501, 0x0301, 0x8401, 0x8041, 0x8009, 0x8101, 0x8021, 0x8009, 0x8041, 0x8041, 0x8101,
    0x8009, 0x8009, 0x8021, 0x8021, 0x8021, 0x8101, 0x8021, 0x8401, 0x8021, 0x8401, 0x8101, 0xa001,
    0x8009, 0x9001, 0x8009, 0x0109,
];

#[derive(Clone, Copy)]
struct Mode {
    subsets: usize,
    partition_bits: u32,
    color_bits: u32,
    alpha_bits: u32,
    pbits: Pbits,
    index_bits: u32,
    alpha_index_bits: u32,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Pbits {
    None,
    PerEndpoint,
    Shared,
}

const MODES: [Mode; 8] = [
    Mode {
        subsets: 3,
        partition_bits: 4,
        color_bits: 4,
        alpha_bits: 0,
        pbits: Pbits::PerEndpoint,
        index_bits: 3,
        alpha_index_bits: 0,
    },
    Mode {
        subsets: 2,
        partition_bits: 6,
        color_bits: 6,
        alpha_bits: 0,
        pbits: Pbits::Shared,
        index_bits: 3,
        alpha_index_bits: 0,
    },
    Mode {
        subsets: 3,
        partition_bits: 6,
        color_bits: 5,
        alpha_bits: 0,
        pbits: Pbits::None,
        index_bits: 2,
        alpha_index_bits: 0,
    },
    Mode {
        subsets: 2,
        partition_bits: 6,
        color_bits: 7,
        alpha_bits: 0,
        pbits: Pbits::PerEndpoint,
        index_bits: 2,
        alpha_index_bits: 0,
    },
    Mode {
        subsets: 1,
        partition_bits: 0,
        color_bits: 5,
        alpha_bits: 6,
        pbits: Pbits::None,
        index_bits: 2,
        alpha_index_bits: 3,
    },
    Mode {
        subsets: 1,
        partition_bits: 0,
        color_bits: 7,
        alpha_bits: 8,
        pbits: Pbits::None,
        index_bits: 2,
        alpha_index_bits: 2,
    },
    Mode {
        subsets: 1,
        partition_bits: 0,
        color_bits: 7,
        alpha_bits: 7,
        pbits: Pbits::PerEndpoint,
        index_bits: 4,
        alpha_index_bits: 0,
    },
    Mode {
        subsets: 2,
        partition_bits: 6,
        color_bits: 5,
        alpha_bits: 5,
        pbits: Pbits::PerEndpoint,
        index_bits: 2,
        alpha_index_bits: 0,
    },
];

struct BitReader {
    data: u128,
    offset: u32,
}

impl BitReader {
    fn read(&mut self, count: u32) -> usize {
        if count == 0 {
            return 0;
        }
        let bits = (self.data >> self.offset) & ((1 << count) - 1);
        self.offset += count;
        bits as usize
    }
}

pub(super) fn decode(bytes: &[u8]) -> [[u8; 4]; 16] {
    let data = u128::from_le_bytes(bytes.try_into().expect("BC7 block is 16 bytes"));
    let id = data.trailing_zeros() as usize;
    let Some(&mode) = MODES.get(id) else {
        return [[0; 4]; 16];
    };
    let mut bits = BitReader {
        data,
        offset: id as u32 + 1,
    };
    let partition = bits.read(mode.partition_bits);
    let rotation = bits.read(if mode.alpha_index_bits == 0 { 0 } else { 2 });
    let swap_indices = id == 4 && bits.read(1) != 0;

    let mut storage = [[0; 4]; 6];
    let endpoints = &mut storage[..mode.subsets * 2];
    for (channel, count) in [
        mode.color_bits,
        mode.color_bits,
        mode.color_bits,
        mode.alpha_bits,
    ]
    .into_iter()
    .enumerate()
    {
        for endpoint in &mut *endpoints {
            endpoint[channel] = bits.read(count) as u16;
        }
    }
    let mut pbits = [0; 6];
    match mode.pbits {
        Pbits::None => {}
        Pbits::PerEndpoint => {
            for bit in &mut pbits[..endpoints.len()] {
                *bit = bits.read(1) as u16;
            }
        }
        Pbits::Shared => {
            for pair in pbits[..endpoints.len()].as_chunks_mut::<2>().0 {
                pair.fill(bits.read(1) as u16);
            }
        }
    }
    let has_pbit = u32::from(mode.pbits != Pbits::None);
    for (endpoint, pbit) in endpoints.iter_mut().zip(pbits) {
        for (channel, value) in endpoint.iter_mut().enumerate() {
            let count = if channel == 3 {
                mode.alpha_bits
            } else {
                mode.color_bits
            };
            *value = if count == 0 {
                255
            } else {
                let width = count + has_pbit;
                let msb = ((*value << has_pbit) | pbit) << (8 - width);
                msb | (msb >> width)
            };
        }
    }

    let anchors = match mode.subsets {
        2 => TWO_ANCHORS[partition],
        3 => THREE_ANCHORS[partition],
        _ => 1,
    };
    let primary: [u16; 16] = std::array::from_fn(|i| {
        let count = mode.index_bits - u32::from(anchors & (1 << i) != 0);
        weight(mode.index_bits, bits.read(count))
    });
    std::array::from_fn(|i| {
        let subset = match mode.subsets {
            2 => ((TWO_SUBSETS[partition] >> i) & 1) as usize,
            3 => ((THREE_SUBSETS[partition] >> (2 * i)) & 3) as usize,
            _ => 0,
        };
        let secondary = if mode.alpha_index_bits != 0 {
            weight(
                mode.alpha_index_bits,
                bits.read(mode.alpha_index_bits - u32::from(i == 0)),
            )
        } else {
            primary[i]
        };
        let (color, alpha) = if swap_indices {
            (secondary, primary[i])
        } else {
            (primary[i], secondary)
        };
        let [a, b] = [endpoints[2 * subset], endpoints[2 * subset + 1]];
        let mut pixel = std::array::from_fn(|channel| {
            let w = if channel == 3 { alpha } else { color };
            ((a[channel] * (64 - w) + b[channel] * w + 32) >> 6) as u8
        });
        if rotation != 0 {
            pixel.swap(3, rotation - 1);
        }
        pixel
    })
}

fn weight(count: u32, index: usize) -> u16 {
    const WEIGHTS: [&[u16]; 3] = [
        &[0, 21, 43, 64],
        &[0, 9, 18, 27, 37, 46, 55, 64],
        &[0, 4, 9, 13, 17, 21, 26, 30, 34, 38, 43, 47, 51, 55, 60, 64],
    ];
    WEIGHTS[(count - 2) as usize][index]
}
