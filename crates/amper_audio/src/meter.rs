//! Offline sample peaks and a gated, K-weighted integrated loudness estimate.
use super::*;
use bank::ClipSamples;

impl Audio {
    /// Enumerate bank names and original relative media URIs without starting a device.
    pub fn sound_files(&self) -> impl Iterator<Item = (&str, &[String])> {
        self.sounds
            .iter()
            .map(|(name, cue)| (name.as_str(), cue.files()))
    }
}

#[derive(Debug)]
/// Offline peak and loudness measurements for a decoded clip.
pub struct Levels {
    /// Absolute sample peak, where one is full scale.
    pub peak: f32,
    /// None for silence or a signal below the absolute gate.
    pub lufs: Option<f64>,
}

/// Decode one entire clip with the bank decoder. This is an offline operation.
pub fn measure_clip(bytes: Arc<[u8]>) -> Result<Levels, Error> {
    let clip = bank::Decoders::default().decode(bytes)?;
    let rate = clip.sample_rate;
    if rate < 4000 || clip.len() == 0 {
        return Err("empty clip or unsupported sample rate".into());
    }
    let channels = if matches!(clip.samples, ClipSamples::Mono(_)) {
        1
    } else {
        2
    };
    let mut filters = [Weight::new(f64::from(rate)); 2];
    let mut peak = 0f32;
    // Four overlapping 100 ms hops per window. For a short effect use its actual length.
    let hop = (rate as usize + 5) / 10;
    let mut blocks = Vec::new();
    let mut ring = [0.; 4];
    for i in 0..clip.len() {
        let frame = clip.frame(i);
        let bin = (i / hop) % 4;
        if i % hop == 0 {
            ring[bin] = 0.;
        }
        for (filter, x) in filters
            .iter_mut()
            .zip([frame.left, frame.right])
            .take(channels)
        {
            if !x.is_finite() {
                return Err("non-finite audio sample".into());
            }
            peak = peak.max(x.abs());
            let y = filter.process(f64::from(x));
            ring[bin] += y * y;
        }
        if i + 1 >= 4 * hop && (i + 1) % hop == 0 {
            blocks.push(ring.iter().sum::<f64>() / (4 * hop) as f64);
        }
    }
    if blocks.is_empty() {
        blocks.push(ring.iter().sum::<f64>() / clip.len() as f64);
    }
    let average = |gate: f64| {
        let mut n = 0;
        let mut sum = 0.;
        for &e in &blocks {
            if e > gate {
                sum += e;
                n += 1;
            }
        }
        (n > 0).then(|| sum / f64::from(n))
    };
    let absolute = 10f64.powf((-70. + 0.691) / 10.);
    let lufs = average(absolute)
        .and_then(|mean| average(absolute.max(mean / 10.)))
        .map(|energy| -0.691 + 10. * energy.log10());
    Ok(Levels { peak, lufs })
}

// K weighting: high shelf followed by the low-frequency rolloff.
// Bilinear transform at the file's own rate, independent state per channel.
#[derive(Clone, Copy)]
struct Weight {
    shelf: Biquad,
    high_pass: Biquad,
}
impl Weight {
    fn new(rate: f64) -> Self {
        let shelf = Biquad::new(rate, 1681.974, 0.707175, Some(3.999844));
        let high_pass = Biquad::new(rate, 38.13547, 0.500327, None);
        Self { shelf, high_pass }
    }
    fn process(&mut self, x: f64) -> f64 {
        self.high_pass.process(self.shelf.process(x))
    }
}
#[derive(Clone, Copy)]
struct Biquad {
    b: [f64; 3],
    a: [f64; 2],
    z: [f64; 2],
}
impl Biquad {
    fn new(rate: f64, freq: f64, q: f64, shelf: Option<f64>) -> Self {
        let k = (std::f64::consts::PI * freq / rate).tan();
        let d = 1. + k / q + k * k;
        let a = [2. * (k * k - 1.) / d, (1. - k / q + k * k) / d];
        let b = if let Some(db) = shelf {
            let v = 10f64.powf(db / 20.);
            let m = v.sqrt() * k / q;
            [
                (v + m + k * k) / d,
                2. * (k * k - v) / d,
                (v - m + k * k) / d,
            ]
        } else {
            [1., -2., 1.]
        };
        Self { a, b, z: [0.; 2] }
    }
    fn process(&mut self, x: f64) -> f64 {
        let y = self.b[0] * x + self.z[0];
        self.z = [
            self.b[1] * x - self.a[0] * y + self.z[1],
            self.b[2] * x - self.a[1] * y,
        ];
        y
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn mono_reference_and_silence() {
        let mut bytes = crate::tests::pcm_wave(48000, 1);
        bytes[44..].fill(128);
        assert!(measure_clip(bytes.clone().into()).unwrap().lufs.is_none());
        for (i, x) in bytes[44..].iter_mut().enumerate() {
            *x = (128. + 64. * (std::f64::consts::TAU * i as f64 / 48.).sin()).round() as u8;
        }
        let levels = measure_clip(bytes.into()).unwrap();
        assert_eq!(levels.peak, 0.5);
        assert!((levels.lufs.unwrap() + 9.05).abs() < 0.15);
    }
    #[test]
    fn headless_load_still_needs_no_files() {
        let mut audio = Audio::with_capacity(1);
        audio
            .load_bank(&DataPath::from_bytes(
                "bank.json",
                &br#"{"x":{"files":["absent.wav"],"bus":"ui"}}"#[..],
                0,
            ))
            .unwrap();
        assert_eq!(audio.sample_bytes(), 0);
        assert_eq!(audio.sound_files().next().unwrap().0, "x");
    }
}
