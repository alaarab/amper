//! One histogram for the whole clip. Spool RGB555 bin numbers, then map
//! each bin to its median-cut group without searching per pixel.
use std::{
    fs::File,
    io::{self, Read, Seek, Write},
};

#[derive(Default, Clone)]
struct Bin {
    count: u64,
    sum: [u64; 3],
}

pub(super) struct Gif {
    spool: File,
    bins: Vec<Bin>,
    frame_bins: Vec<u8>,
}

impl Gif {
    /// Create an empty colour histogram and temporary frame spool.
    ///
    /// # Errors
    ///
    /// Propagates temporary file creation failures.
    pub fn new() -> io::Result<Self> {
        Ok(Self {
            spool: tempfile::tempfile()?,
            bins: vec![Bin::default(); 32768],
            frame_bins: Vec::new(),
        })
    }

    /// Accumulate RGB colours from packed RGBA8 pixels and spool their bin indices, ignoring
    /// alpha.
    ///
    /// # Errors
    ///
    /// Propagates spool write failures.
    pub fn push(&mut self, rgba: &[u8]) -> io::Result<()> {
        self.frame_bins.clear();
        for p in rgba.as_chunks::<4>().0 {
            let index =
                (u16::from(p[0] >> 3) << 10) | (u16::from(p[1] >> 3) << 5) | u16::from(p[2] >> 3);
            let bin = &mut self.bins[index as usize];
            bin.count += 1;
            for (sum, channel) in bin.sum.iter_mut().zip(p) {
                *sum += u64::from(*channel);
            }
            self.frame_bins.extend(index.to_le_bytes());
        }
        self.spool.write_all(&self.frame_bins)
    }

    /// Encode the spooled frames as a looping GIF with a shared palette and centisecond delays.
    ///
    /// # Errors
    ///
    /// Propagates spool and GIF encoding errors.
    ///
    /// # Panics
    ///
    /// Panics if no pixels were recorded or if a frame delay is computed with zero fps.
    pub fn finish(
        mut self,
        file: &mut File,
        [w, h]: [u32; 2],
        fps: u32,
        count: u32,
    ) -> io::Result<()> {
        let (palette, lookup) = palette(&self.bins);
        self.spool.rewind()?;
        let mut encoder =
            gif::Encoder::new(file, w as u16, h as u16, &palette).map_err(io::Error::other)?;
        encoder
            .set_repeat(gif::Repeat::Infinite)
            .map_err(io::Error::other)?;
        let mut pixels = vec![0; (w * h) as usize];
        let time = |n| (100 * n + fps / 2) / fps;
        for i in 0..count {
            self.spool.read_exact(&mut self.frame_bins)?;
            for (pixel, b) in pixels.iter_mut().zip(self.frame_bins.as_chunks::<2>().0) {
                *pixel = lookup[u16::from_le_bytes(*b) as usize];
            }
            encoder
                .write_frame(&gif::Frame {
                    width: w as u16,
                    height: h as u16,
                    buffer: std::borrow::Cow::Borrowed(&pixels),
                    delay: (time(i + 1) - time(i)) as u16,
                    ..Default::default()
                })
                .map_err(io::Error::other)?;
        }
        encoder.into_inner().map_err(io::Error::other)?;
        Ok(())
    }
}

fn palette(bins: &[Bin]) -> (Vec<u8>, Vec<u8>) {
    let used = (0..bins.len())
        .filter(|&i| bins[i].count != 0)
        .collect::<Vec<_>>();
    let mut groups = vec![used];
    while groups.len() < 256 {
        let group = groups.iter_mut().max_by_key(|g| g.len()).unwrap();
        if group.len() < 2 {
            break;
        }
        // Split the most varied group along its widest RGB axis.
        let channel = |i: usize, shift: usize| (i >> shift) & 31;
        let axis = [0, 5, 10]
            .into_iter()
            .max_by_key(|&shift| {
                let values = group.iter().map(|&i| channel(i, shift));
                values.clone().max().unwrap() - values.min().unwrap()
            })
            .unwrap();
        group.sort_unstable_by_key(|&i| (channel(i, axis), i));
        let right = group.split_off(group.len() / 2);
        groups.push(right);
    }
    let mut colors = Vec::new();
    let mut lookup = vec![0; bins.len()];
    for (index, group) in groups.iter().enumerate() {
        let mut total = Bin::default();
        for &i in group {
            lookup[i] = index as u8;
            total.count += bins[i].count;
            for (sum, value) in total.sum.iter_mut().zip(bins[i].sum) {
                *sum += value;
            }
        }
        colors.extend(
            total
                .sum
                .map(|sum| ((sum + total.count / 2) / total.count) as u8),
        );
    }
    (colors, lookup)
}
