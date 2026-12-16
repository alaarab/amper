//! Stateful stereo inserts. All delay memory is prepared off the render thread.
use kira::Frame;
use serde::{Deserialize, Serialize};
use std::f32::consts::TAU;

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
/// Signal processing algorithm for one bus insert.
pub enum Effect {
    /// Feed delayed reflections back into a room model.
    Reverb {
        /// Feedback fraction from 0 to 0.98.
        decay: f32,
    },
    /// Repeat the signal at a fixed interval.
    Delay {
        /// Echo spacing from 0.001 to 2 seconds.
        seconds: f32,
        /// Fraction fed into the next echo, 0–0.98.
        feedback: f32,
    },
    /// Thicken the signal with a modulated delay.
    Chorus {
        /// Modulation frequency from 0.01 to 15 Hz.
        rate: f32,
    },
    /// Adjust six bands from 32 Hz to 10 kHz.
    Eq6(
        /// Low-to-high band gains in dB, each −24 to +24.
        [f32; 6],
    ),
    /// Adjust bands centred at 31.25, 62.5, 125, 250, 500, 1,000, 2,000, 4,000, 8,000 and 16,000 Hz.
    Eq10(
        /// Low-to-high band gains in dB, each −24 to +24.
        [f32; 10],
    ),
    /// Reduce dynamic range above a threshold.
    Compressor {
        /// Compression onset from −80 to 0 dB.
        threshold_db: f32,
        /// Input to output change ratio from 1 to 100.
        ratio: f32,
    },
    /// Restrict peaks to a maximum level.
    Limiter {
        /// Peak target from −80 to 0 dB.
        ceiling_db: f32,
    },
    /// Attenuate high frequencies.
    LowPass(
        /// Cutoff from 10 to 24,000 Hz.
        f32,
    ),
    /// Attenuate low frequencies.
    HighPass(
        /// Cutoff from 10 to 24,000 Hz.
        f32,
    ),
    /// Emphasize a frequency range by suppressing both extremes.
    BandPass(
        /// Centre frequency from 10 to 24,000 Hz.
        f32,
    ),
    /// Saturate the signal with a soft clipping curve.
    Distortion {
        /// Input multiplier from 1 to 100.
        drive: f32,
    },
    /// Sweep phase shifts through the signal.
    Phaser {
        /// Sweep frequency from 0.01 to 15 Hz.
        rate: f32,
    },
    /// Transpose audio using overlapping delay taps.
    PitchShift {
        /// Pitch offset from −24 to +24 semitones.
        semitones: f32,
    },
}
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
/// One switchable effect in a bus's ordered processing chain.
pub struct Insert {
    #[serde(default, skip_serializing_if = "Tuning::standard")]
    /// Effect-specific settings such as compressor timing and reverb damping. See [`Tuning`].
    pub tuning: Tuning,
    /// Processing algorithm and its primary controls.
    pub effect: Effect,
    /// Processed signal fraction from 0 (dry) to 1 (fully wet).
    pub wet: f32,
    /// Disable to bypass the effect. A live update can fade to the dry signal over one render block.
    pub enabled: bool,
}
/// Optional controls. Unused settings are ignored by each processor.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Tuning {
    /// Compressor attack time from 0.1 to 100 ms.
    pub attack_ms: f32,
    /// Compressor and limiter release time from 1 to 2,000 ms.
    pub release_ms: f32,
    /// Compressor makeup gain from −24 to +24 dB.
    pub makeup_db: f32,
    /// Filter and equalizer resonance factor from 0.1 to 12.
    pub resonance: f32,
    /// Chorus and phaser modulation depth from 0 to 1.
    pub depth: f32,
    /// Reverb damping factor from 0 to 0.99.
    pub damping: f32,
    /// Reverb delay length multiplier from 0.2 to 1.35.
    pub room_scale: f32,
}
impl Default for Tuning {
    fn default() -> Self {
        Self {
            attack_ms: 5.,
            release_ms: 100.,
            makeup_db: 0.,
            resonance: std::f32::consts::FRAC_1_SQRT_2,
            depth: 0.8,
            damping: 0.35,
            room_scale: 1.,
        }
    }
}
impl Tuning {
    fn standard(&self) -> bool {
        *self == Self::default()
    }
    fn valid(&self) -> bool {
        (0.1..=100.).contains(&self.attack_ms)
            && (1.0..=2000.).contains(&self.release_ms)
            && (-24.0..=24.).contains(&self.makeup_db)
            && (0.1..=12.).contains(&self.resonance)
            && (0.0..=1.).contains(&self.depth)
            && (0.0..=0.99).contains(&self.damping)
            && (0.2..=1.35).contains(&self.room_scale)
    }
}
impl Insert {
    /// Enables the effect with default tuning and a fully wet mix, or half wet for chorus and phaser.
    pub fn new(effect: Effect) -> Self {
        Self {
            tuning: Default::default(),
            wet: if matches!(effect, Effect::Chorus { .. } | Effect::Phaser { .. }) {
                0.5
            } else {
                1.
            },
            effect,
            enabled: true,
        }
    }
    pub(crate) fn valid(&self) -> bool {
        use Effect::*;
        self.tuning.valid()
            && (0.0..=1.).contains(&self.wet)
            && match &self.effect {
                Reverb { decay } => (0.0..=0.98).contains(decay),
                Delay { seconds, feedback } => {
                    (0.001..=2.).contains(seconds) && (0.0..=0.98).contains(feedback)
                }
                Chorus { rate } | Phaser { rate } => (0.01..=15.).contains(rate),
                Eq6(g) => g.iter().all(|x| (-24.0..=24.).contains(x)),
                Eq10(g) => g.iter().all(|x| (-24.0..=24.).contains(x)),
                Compressor {
                    threshold_db,
                    ratio,
                } => (-80.0..=0.).contains(threshold_db) && (1.0..=100.).contains(ratio),
                Limiter { ceiling_db } => (-80.0..=0.).contains(ceiling_db),
                LowPass(f) | HighPass(f) | BandPass(f) => (10.0..=24000.).contains(f),
                Distortion { drive } => (1.0..=100.).contains(drive),
                PitchShift { semitones } => (-24.0..=24.).contains(semitones),
            }
    }
}

#[derive(Clone, Copy, Default)]
struct Section {
    z1: Frame,
    z2: Frame,
    b: [f32; 5],
}
impl Section {
    fn tune(&mut self, kind: &Effect, hz: f32, gain: f32, dt: f32, q: f32) {
        let (s, c) = (TAU * (hz * dt).min(0.49)).sin_cos();
        let a = s / (2. * q);
        let [b0, b1, b2, a0, a1, a2] = match kind {
            Effect::LowPass(_) => [
                (1. - c) * 0.5,
                1. - c,
                (1. - c) * 0.5,
                1. + a,
                -2. * c,
                1. - a,
            ],
            Effect::HighPass(_) => [
                (1. + c) * 0.5,
                -1. - c,
                (1. + c) * 0.5,
                1. + a,
                -2. * c,
                1. - a,
            ],
            Effect::BandPass(_) => [a, 0., -a, 1. + a, -2. * c, 1. - a],
            _ => {
                let v = 10f32.powf(gain / 40.);
                [
                    1. + a * v,
                    -2. * c,
                    1. - a * v,
                    1. + a / v,
                    -2. * c,
                    1. - a / v,
                ]
            }
        };
        self.b = [b0, b1, b2, -a1, -a2].map(|x| x / a0);
    }
    fn tick(&mut self, x: Frame) -> Frame {
        let [a, b, c, d, e] = self.b;
        let y = x * a + self.z1;
        self.z1 = x * b + y * d + self.z2;
        self.z2 = x * c + y * e;
        y
    }
}
pub(crate) struct Processor {
    wet: f32,
    spec: Insert,
    ring: Vec<Frame>,
    pos: usize,
    phase: f32,
    sections: [Section; 10],
    envelope: f32,
    dt: f32,
}
impl Processor {
    // Keep tails and filter history across fader, wet and parameter edits.
    /// Transfers compatible processor history to preserve tails during parameter edits.
    pub fn inherit(&mut self, old: &mut Self) {
        if std::mem::discriminant(&self.spec.effect) == std::mem::discriminant(&old.spec.effect)
            && self.ring.len() == old.ring.len()
        {
            self.wet = old.wet;
            if !old.spec.enabled {
                return;
            }
            std::mem::swap(&mut self.ring, &mut old.ring);
            self.pos = old.pos;
            self.phase = old.phase;
            self.sections = old.sections;
            self.envelope = old.envelope;
        }
    }
    /// Stereo frames reserved for the delay ring at up to 192 kHz.
    pub fn memory(spec: &Insert) -> usize {
        let seconds: f32 = match spec.effect {
            // Reserve the complete editable range so a time drag can retain the existing tail.
            Effect::Delay { .. } => 2.,
            Effect::Reverb { .. } | Effect::PitchShift { .. } => 0.06,
            Effect::Chorus { .. } => 0.03,
            _ => 0.,
        };
        (seconds * 192000.).ceil() as usize + 2
    }
    /// Allocates delay storage and initializes the insert's processing state.
    pub fn new(spec: Insert) -> Self {
        Self {
            wet: if spec.enabled { spec.wet } else { 0. },
            ring: vec![Frame::ZERO; Self::memory(&spec)],
            spec,
            pos: 0,
            phase: 0.,
            sections: [Section::default(); 10],
            envelope: 1.,
            dt: 0.,
        }
    }
    fn tap(&self, n: f32) -> Frame {
        let n = n.clamp(1., (self.ring.len() - 1) as f32);
        let i = (self.pos + self.ring.len() - n as usize) % self.ring.len();
        let j = if i == 0 { self.ring.len() - 1 } else { i - 1 };
        self.ring[i] * (1. - n.fract()) + self.ring[j] * n.fract()
    }
    fn push(&mut self, x: Frame) {
        self.ring[self.pos] = x;
        self.pos = (self.pos + 1) % self.ring.len();
    }
    /// Processes stereo frames in place using the duration of one frame in seconds.
    pub fn process(&mut self, frames: &mut [Frame], dt: f32) {
        use Effect::*;
        if !self.spec.enabled && self.wet == 0. {
            return;
        }
        let kind = self.spec.effect.clone();
        let (freq, gains): (&[f32], &[f32]) = match &kind {
            Eq6(v) => (&[32., 100., 320., 1000., 3200., 10000.], v),
            Eq10(v) => (
                &[
                    31.25, 62.5, 125., 250., 500., 1000., 2000., 4000., 8000., 16000.,
                ],
                v,
            ),
            LowPass(h) | HighPass(h) | BandPass(h) => (std::slice::from_ref(h), &[0.]),
            _ => (&[], &[]),
        };
        if self.dt != dt {
            for ((section, h), g) in self.sections.iter_mut().zip(freq).zip(gains) {
                section.tune(&kind, *h, *g, dt, self.spec.tuning.resonance);
            }
            self.dt = dt;
        }
        let rate = dt.recip();
        let step = match kind {
            Chorus { rate } | Phaser { rate } => rate * dt,
            PitchShift { semitones } => (1. - 2f32.powf(semitones / 12.)) * dt / 0.05,
            _ => 0.,
        };
        let threshold = match kind {
            Limiter { ceiling_db }
            | Compressor {
                threshold_db: ceiling_db,
                ..
            } => 10f32.powf(ceiling_db / 20.),
            _ => 1.,
        };
        let t = &self.spec.tuning;
        let release = (-dt * 1000. / t.release_ms).exp();
        let attack = (-dt * 1000. / t.attack_ms).exp();
        let makeup = if matches!(kind, Compressor { .. }) {
            10f32.powf(t.makeup_db / 20.)
        } else {
            1.
        };
        let depth = t.depth;
        let damping = t.damping;
        let room = t.room_scale * rate;
        let from = self.wet;
        self.wet = if self.spec.enabled { self.spec.wet } else { 0. };
        let len = frames.len() as f32;
        for (i, frame) in frames.iter_mut().enumerate() {
            let x = *frame;
            let y = match kind {
                Delay { seconds, feedback } => {
                    let y = self.tap(seconds * rate);
                    self.push(x + y * feedback);
                    y
                }
                Reverb { decay } => {
                    // Four incommensurate taps with cross-channel feedback and high frequency damping.
                    let a = self.tap(0.0297 * room) + self.tap(0.0411 * room);
                    let b = self.tap(0.0371 * room) + self.tap(0.0437 * room);
                    let y = Frame {
                        left: a.left + b.right,
                        right: a.right + b.left,
                    } * 0.25;
                    let low = self.sections[0].z1 * damping + y * (1. - damping);
                    self.sections[0].z1 = low;
                    self.push(x + low * decay);
                    y
                }
                Chorus { .. } => {
                    let m = (TAU * self.phase).sin() * 0.005 * depth;
                    let l = self.tap((0.016 + m) * rate);
                    let r = self.tap((0.018 - m) * rate);
                    self.push(x);
                    Frame {
                        left: l.left,
                        right: r.right,
                    }
                }
                PitchShift { semitones: 0.0 } => x,
                PitchShift { .. } => {
                    let p = self.phase;
                    let q = (p + 0.5).fract();
                    let w = 0.5 - 0.5 * (TAU * p).cos();
                    let y = self.tap(2. + p * 0.05 * rate) * w
                        + self.tap(2. + q * 0.05 * rate) * (1. - w);
                    self.push(x);
                    y
                }
                Phaser { .. } => {
                    let a = 0.58 + 0.4 * depth * (TAU * self.phase).sin();
                    let mut y = x;
                    for section in &mut self.sections[..6] {
                        let z = section.z1 + y * (-a);
                        section.z1 = y + z * a;
                        y = z;
                    }
                    y
                }
                Distortion { drive } => Frame {
                    left: (x.left * drive).tanh(),
                    right: (x.right * drive).tanh(),
                },
                Compressor { .. } | Limiter { .. } => {
                    let peak = x.left.abs().max(x.right.abs()).max(threshold);
                    let (target, down) = if let Compressor { ratio, .. } = kind {
                        ((threshold / peak).powf(1. - ratio.recip()), attack)
                    } else {
                        (threshold / peak, 0.)
                    };
                    let k = if target < self.envelope {
                        down
                    } else {
                        release
                    };
                    self.envelope = target + (self.envelope - target) * k;
                    x * self.envelope * makeup
                }
                _ => self.sections[..freq.len()]
                    .iter_mut()
                    .fold(x, |v, s| s.tick(v)),
            };
            self.phase = (self.phase + step).rem_euclid(1.);
            let wet = from + (self.wet - from) * ((i + 1) as f32 / len);
            *frame = x * (1. - wet) + y * wet;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{Effect::*, *};
    use crate::{BusLayout, tests::allocations};
    fn suite() -> [Effect; 13] {
        [
            Reverb { decay: 0.7 },
            Delay {
                seconds: 0.01,
                feedback: 0.5,
            },
            Chorus { rate: 1. },
            Eq6([3.; 6]),
            Eq10([3.; 10]),
            Compressor {
                threshold_db: -12.,
                ratio: 4.,
            },
            Limiter { ceiling_db: -6. },
            LowPass(1000.),
            HighPass(1000.),
            BandPass(1000.),
            Distortion { drive: 2. },
            Phaser { rate: 1. },
            PitchShift { semitones: 12. },
        ]
    }
    #[test]
    fn impulse_signatures() {
        for effect in suite() {
            let mut p = Processor::new(Insert::new(effect.clone()));
            let mut buf = [Frame::ZERO; 4800];
            buf[0] = Frame {
                left: 1.,
                right: 0.,
            };
            p.process(&mut buf, 1. / 48000.);
            let at = |i: usize| buf[i].left;
            let good = match effect {
                Reverb { .. } => at(1426) > 0.14 && buf[1781].right > 0.15,
                Delay { .. } => (at(480) - 1.).abs() < 0.001 && (at(960) - 0.5).abs() < 0.001,
                Chorus { .. } => at(0) == 0.5 && buf[730..820].iter().any(|x| x.left > 0.2),
                Eq6(_) => at(0) > 1.1 && at(1) > 0.,
                Eq10(_) => at(0) > 1.2 && at(1) > 0.,
                Compressor { .. } => (at(0) - 0.9973).abs() < 0.0002,
                Limiter { .. } => (at(0) - 0.501187).abs() < 0.00001,
                LowPass(_) => (at(0) - 0.003916).abs() < 0.00001,
                HighPass(_) => (at(0) - 0.911587).abs() < 0.00001,
                BandPass(_) => (at(0) - 0.084497).abs() < 0.00001,
                Distortion { .. } => (at(0) - 0.964028).abs() < 0.00001,
                Phaser { .. } => (at(0) - 0.519034).abs() < 0.00001,
                PitchShift { .. } => at(0) == 0. && buf[598..604].iter().any(|x| x.left > 0.1),
            };
            assert!(good, "{effect:?} {} {}", at(0), at(1));
        }
    }
    #[test]
    fn full_depth_slow_phaser_stays_bounded() {
        let mut fx = Insert::new(Phaser { rate: 0.01 });
        fx.tuning.depth = 1.;
        let mut p = Processor::new(fx);
        let mut block = [Frame::ZERO; 128];
        // 30 seconds crosses the maximum positive all-pass coefficient.
        for i in 0..11250 {
            for (j, x) in block.iter_mut().enumerate() {
                x.left = if (i * 128 + j) % 2 == 0 { 0.5 } else { -0.5 };
            }
            p.process(&mut block, 1. / 48000.);
            assert!(block.iter().all(|x| x.left.abs() < 2.));
        }
    }

    #[test]
    fn retiming_delay_keeps_pending_echo() {
        let make = |seconds| {
            Processor::new(Insert::new(Delay {
                seconds,
                feedback: 0.,
            }))
        };
        let mut old = make(0.01);
        let mut first = [Frame::ZERO; 128];
        first[0].left = 1.;
        old.process(&mut first, 1. / 48000.);
        let mut next = make(0.005);
        next.inherit(&mut old);
        next.process(&mut first, 1. / 48000.);
        assert!(first[112].left > 0.999);
    }

    #[test]
    fn octave_doubles_a_sustained_tone() {
        for rate in [44100., 48000.] {
            let mut p = Processor::new(Insert::new(PitchShift { semitones: 12. }));
            let mut block = vec![Frame::ZERO; rate as usize];
            for (i, x) in block.iter_mut().enumerate() {
                x.left = (TAU * 440. * i as f32 / rate).sin();
            }
            p.process(&mut block, 1. / rate);
            let crossings = block[block.len() / 2..]
                .windows(2)
                .filter(|w| w[0].left <= 0. && w[1].left > 0.)
                .count();
            assert!((439..=441).contains(&crossings), "{rate} Hz: {crossings}");
        }
    }

    #[test]
    fn stereo_no_allocations() {
        let mut layout = BusLayout::default();
        layout.0[2].effects = suite().into_iter().map(Insert::new).collect();
        let mut renderer = layout.prepare().unwrap();
        let input = [Frame {
            left: 0.2,
            right: -0.1,
        }; 128];
        let mut out = [Frame::ZERO; 128];

        let count = allocations(|| {
            for _ in 0..375 {
                renderer.input(2, &input);
                renderer.render(&mut out, 48000.);
                std::hint::black_box(&out);
            }
        });
        assert_eq!(count, 0);
    }

    #[test]
    #[ignore = "real-time stereo budget on an idle host"]
    fn stereo_budget() {
        // wall-clock: real time for one second of stereo audio through every processor
        let start = std::time::Instant::now();
        stereo_no_allocations();
        let elapsed = start.elapsed();
        eprintln!("48k stereo, all inserts: {elapsed:?}");
        assert!(elapsed.as_secs_f32() < if cfg!(debug_assertions) { 8. } else { 1. });
    }
    #[test]
    fn sends_solo_bypass_and_cycles() {
        let mut layout = BusLayout::default();
        layout.0[2].send = Some("music".into());
        layout.0[2].solo = true;
        layout.0[1].db = -6.;
        layout.0[1].effects.push(Insert::new(LowPass(50.)));
        layout.0[1].bypass = true;
        let mut r = layout.prepare().unwrap();
        let mut out = [Frame::ZERO];
        for i in 0..5 {
            r.input(
                i,
                &[Frame {
                    left: 1.,
                    right: 0.,
                }],
            );
        }
        r.render(&mut out, 48000.);
        assert!((out[0].left - 0.501187).abs() < 0.00001);
        assert_eq!(r.peak(0)[1], 0.);
        layout.0[1].send = Some("sfx".into());
        assert!(layout.prepare().is_err());
    }
}
