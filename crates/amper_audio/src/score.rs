//! Beat scheduling, intensity layers and music ducking.

use super::*;

/// The next grid line on the playing track. A bar holds the given number of beats.
#[derive(Clone, Copy, Debug)]
pub enum Boundary {
    /// Schedule at the next beat of the current track, or immediately if there is no current track.
    Beat,
    /// Schedule at the next bar measured from the current track's start, or immediately
    /// if there is no current track.
    Bar(
        /// Beats per bar, from 1 to 255.
        u8,
    ),
}

#[derive(Default)]
pub(super) struct Score {
    pub(super) queued: Option<(f64, Option<SoundId>, f32)>,
    intensity: Ramp,
    stems: Vec<Stem>,
    pub(super) duck: Option<Duck>,
    /// When the output stopped, while it stands still and the music with it.
    pub(super) stopped: Option<f64>,
}

#[derive(Default)]
struct Ramp {
    from: f32,
    to: f32,
    start: f64,
    duration: f32,
}
impl Ramp {
    fn at(&self, now: f64) -> f32 {
        lerp(
            self.from,
            self.to,
            progress(now - self.start, self.duration),
        )
    }
    fn target(&mut self, now: f64, to: f32, duration: f32) {
        *self = Self {
            from: self.at(now),
            to,
            start: now,
            duration: seconds(duration),
        };
    }
}
struct Stem {
    voice: VoiceHandle,
    gain: f32,
    low: f32,
    high: f32,
}
pub(super) struct Duck {
    bus: BusId,
    floor: f32,
    attack: f32,
    release: f32,
    gain: Ramp,
}

impl Audio {
    /// Queue a crossfade at the next beat or bar, returning its unscaled deadline.
    /// With no track, start now. Invalid tempo or meter leaves the queue alone.
    /// While the output stands still the music does too, and the deadline moves on with it.
    pub fn music_on(
        &mut self,
        track: Option<SoundId>,
        fade: f32,
        bpm: f64,
        boundary: Boundary,
    ) -> Option<f64> {
        let beats = match boundary {
            Boundary::Beat => 1,
            Boundary::Bar(n) => n,
        };
        let period = 60. * f64::from(beats) / bpm;
        if !period.is_finite() || period <= 0. {
            return None;
        }
        let Some(current) = self.current_music.and_then(|i| self.music[i]) else {
            self.music(track, fade);
            return Some(self.now);
        };
        let now = self.score.stopped.unwrap_or(self.now);
        let at = current.start + (((now - current.start) / period).floor() + 1.) * period;
        if !at.is_finite() || at <= now {
            return None;
        }
        self.score.queued = Some((at, track, fade));
        // Keep the queue on the music clock until resume_score adds the full pause.
        // The caller needs the deadline on the current frame clock.
        Some(at + (self.now - now))
    }

    /// Start a predecoded loop on the music bus. Its gain rises from silence at
    /// low to full at high. Stop it independently with Audio::stop.
    pub fn music_stem(&mut self, sound: SoundId, low: f32, high: f32) -> Option<VoiceHandle> {
        if !(0. <= low && low < high && high <= 1.) {
            return None;
        }
        let cue = &self.sounds.get_index(sound.0 as usize)?.1;
        if !self.buses.0[cue.bus.index()].includes(Bus::Music.into()) {
            return None;
        }
        let gain = cue.variation(sound, 0).2;
        let volume = slider((self.score.intensity.at(self.now) - low) / (high - low));
        let voice = self.play_loop(
            sound,
            Emit::Ui,
            &PlayParams {
                volume,
                ..Default::default()
            },
        )?;
        self.score
            .stems
            .retain(|s| self.voices.get(s.voice).is_some());
        self.score.stems.push(Stem {
            voice,
            gain,
            low,
            high,
        });
        Some(voice)
    }

    /// Ramp the shared stem parameter to a normalized value over unscaled seconds.
    pub fn set_intensity(&mut self, value: f32, fade: f32) {
        self.score.intensity.target(self.now, slider(value), fade);
        self.mix_stems();
    }

    fn mix_stems(&mut self) {
        if self.score.stems.is_empty() {
            return;
        }
        let amount = self.score.intensity.at(self.now);
        self.score.stems.retain(|stem| {
            let Some(v) = self.voices.get_mut(stem.voice) else {
                return false;
            };
            let gain = stem.gain * slider((amount - stem.low) / (stem.high - stem.low));
            if v.source_gain != gain {
                v.source_gain = gain;
                v.mix.gain = gain;
                if let Some(sample) = &mut v.pending {
                    sample.mix = v.mix
                } else if let Some(output) = &mut self.output {
                    output.mix(v.bus, v.handle, v.mix)
                }
            }
            true
        });
    }

    /// Reduce Music while the selected bus or any descendant has live cues.
    /// Set the bus to None to remove this rule. Attack and release are seconds.
    pub fn duck_music(&mut self, bus: Option<BusId>, floor: f32, attack: f32, release: f32) {
        self.score.duck = bus.map(|bus| Duck {
            bus,
            floor: slider(floor),
            attack,
            release,
            gain: Ramp {
                from: 1.,
                to: 1.,
                ..Default::default()
            },
        });
        self.apply_volumes();
    }

    pub(super) fn music_duck(&mut self) -> f32 {
        let Some(d) = &self.score.duck else { return 1. };
        let active = self.active_voices(d.bus) > 0;
        let d = self.score.duck.as_mut().unwrap();
        let target = if active { d.floor } else { 1. };
        if d.gain.to != target {
            d.gain
                .target(self.now, target, if active { d.attack } else { d.release });
        }
        d.gain.at(self.now)
    }

    /// The output runs again: moves the beats on by the time the music stood still.
    pub(super) fn resume_score(&mut self) {
        let Some(stopped) = self.score.stopped.take() else {
            return;
        };
        let lost = self.now - stopped;
        for track in self.music.iter_mut().flatten() {
            track.start = if track.start < stopped {
                track.start + lost
            } else {
                self.now
            };
        }
        if let Some((at, ..)) = &mut self.score.queued {
            *at += lost;
        }
    }

    pub(super) fn advance_score(&mut self) {
        if let Some((at, track, fade)) = self.score.queued
            && self.score.stopped.is_none()
            && self.now >= at
        {
            self.music(track, fade);
        }
        self.mix_stems();
    }
}
