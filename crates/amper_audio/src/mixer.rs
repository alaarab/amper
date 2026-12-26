//! Persistent Kira sounds with preallocated, reusable cue slots.

use std::{
    convert::Infallible,
    sync::{
        Arc, Mutex,
        atomic::{AtomicU32, Ordering},
    },
};

use kira::{
    Frame, Panning,
    info::Info,
    sound::{Sound, SoundData},
};

use crate::{
    Mix, VoiceHandle,
    bank::{Clip, lerp, progress},
};

/// How long a voice that loses its slot takes to fade out: a stolen voice, or one still fading when the pool has
/// no other slot for a new cue.
pub(crate) const STEAL_FADE: f32 = 0.005;

pub(crate) struct Sample {
    pub route: Option<crate::spatial::Route>,
    pub clip: Arc<Clip>,
    pub rate: f32,
    pub looped: bool,
    pub spatial: bool,
    pub mix: Mix,
}

type Retired = [Option<(Arc<Clip>, Vec<crate::CueFade>)>; 2];

#[derive(Default)]
struct Command {
    start: Option<(u32, Sample)>,
    window: crate::CueWindow,
    mix: Option<Mix>,
    motion: Option<(Option<crate::spatial::Route>, f32)>,
    stop: Option<f32>,
    /// Clips of voices the mixer is done with, for the game thread to drop: the slot's voice and its tail.
    retired: Retired,
}

#[derive(Default)]
struct Slot {
    command: Mutex<Command>,
    finished: AtomicU32,
}

pub(crate) struct CueMixer {
    bus: usize,
    ports: Arc<crate::layout::Ports>,
    shared: Arc<[Slot]>,
    voices: Vec<Option<Playing>>,
    /// Per slot, the voice a new start displaced, fading out over at most [STEAL_FADE].
    tails: Vec<Option<Playing>>,
}

#[derive(Clone)]
pub(crate) struct CueMixerHandle(Arc<[Slot]>);

impl CueMixer {
    /// Allocates reusable cue slots for a single bus.
    pub fn new(capacity: usize, ports: Arc<crate::layout::Ports>, bus: usize) -> Self {
        let shared = (0..capacity).map(|_| Slot::default()).collect();
        let voices = (0..capacity).map(|_| None).collect();
        let tails = (0..capacity).map(|_| None).collect();
        Self {
            shared,
            bus,
            ports,
            voices,
            tails,
        }
    }
}

impl CueMixerHandle {
    /// Queues playback from the start of the sample.
    ///
    /// # Panics
    /// Requires an allocated slot with an unpoisoned command lock.
    pub fn start(&self, handle: VoiceHandle, sample: Sample) {
        self.start_at(handle, sample, Default::default());
    }
    pub fn start_at(&self, handle: VoiceHandle, sample: Sample, window: crate::CueWindow) {
        let slot = &self.0[handle.slot() as usize];
        slot.finished.store(0, Ordering::Relaxed);
        *slot.command.lock().expect("audio command") = Command {
            start: Some((handle.generation(), sample)),
            window,
            ..Command::default()
        };
    }

    /// Queues an area send and playback multiplier. A busy voice slot can delay the update.
    ///
    /// # Panics
    /// Requires an allocated slot with an unpoisoned command lock.
    pub fn motion(&self, h: VoiceHandle, route: Option<crate::spatial::Route>, rate: f32) {
        self.0[h.slot() as usize].command.lock().unwrap().motion = Some((route, rate));
    }
    /// Queues new gain and pan for the voice slot.
    ///
    /// # Panics
    /// Requires an allocated slot with an unpoisoned command lock.
    pub fn mix(&self, handle: VoiceHandle, mix: Mix) {
        self.0[handle.slot() as usize]
            .command
            .lock()
            .expect("audio command")
            .mix = Some(mix);
    }

    /// Requests a stop after a fade in seconds.
    ///
    /// # Panics
    /// Requires an allocated slot with an unpoisoned command lock.
    pub fn stop(&self, handle: VoiceHandle, fade: f32) {
        self.0[handle.slot() as usize]
            .command
            .lock()
            .expect("audio command")
            .stop = Some(fade);
    }

    /// Drops retired clips off the render thread.
    ///
    /// # Panics
    /// A poisoned slot command lock prevents collection.
    pub fn collect_retired(&self) {
        for slot in self.0.iter() {
            let retired = std::mem::take(&mut slot.command.lock().expect("audio command").retired);
            drop(retired);
        }
    }

    /// Whether the mixer has taken the cue last started in this slot.
    ///
    /// # Panics
    /// Requires an allocated slot with an unpoisoned command lock.
    pub fn started(&self, handle: VoiceHandle) -> bool {
        let slot = &self.0[handle.slot() as usize];
        slot.command.lock().expect("audio command").start.is_none()
    }

    /// Tests completion for this generation of the slot.
    ///
    /// # Panics
    /// The slot must be allocated.
    pub fn finished(&self, handle: VoiceHandle) -> bool {
        self.0[handle.slot() as usize]
            .finished
            .load(Ordering::Relaxed)
            == handle.generation()
    }
}

impl SoundData for CueMixer {
    type Error = Infallible;
    type Handle = CueMixerHandle;

    fn into_sound(self) -> Result<(Box<dyn Sound>, Self::Handle), Self::Error> {
        let handle = CueMixerHandle(Arc::clone(&self.shared));
        Ok((Box::new(self), handle))
    }
}

impl Sound for CueMixer {
    fn on_start_processing(&mut self) {
        let slots = self
            .shared
            .iter()
            .zip(&mut self.voices)
            .zip(&mut self.tails);
        for ((slot, playing), tail) in slots {
            // Audio keeps rendering the last state if a game-thread write is in progress.
            let Ok(mut command) = slot.command.try_lock() else {
                continue;
            };
            // Only the game thread empties the retirement cells. A voice whose clip finds no free cell stays
            // here, silent, without being freed.
            if tail.as_ref().is_some_and(|voice| voice.finished) {
                retire(&mut command.retired, tail);
            }
            if playing.as_ref().is_some_and(|voice| voice.finished) {
                retire(&mut command.retired, playing);
            }
            if command.start.is_some() && playing.is_some() {
                // The slot is taken again while its voice still sounds (a steal, or a fade the pool could not
                // wait for). The voice fades out in the tail instead of stopping on this sample. An older tail
                // has at most STEAL_FADE left and gives way; without a free cell for either clip the start waits.
                if playing.as_ref().is_some_and(|voice| voice.finished)
                    || (tail.is_some() && !retire(&mut command.retired, tail))
                {
                    continue;
                }
                *tail = playing.take();
                if let Some(voice) = tail {
                    voice.fade_out(STEAL_FADE);
                }
            }
            // Process old stops during the silent startup ramp, but keep a new click's attack.
            if command
                .start
                .as_ref()
                .is_some_and(|(_, sample)| !sample.looped)
                && command.stop.is_none()
                && self.ports.quiet.load(Ordering::Relaxed)
            {
                continue;
            }
            if let Some((generation, sample)) = command.start.take() {
                *playing = Some(Playing {
                    generation,
                    bus: self.bus,
                    rate: Ramp::constant(sample.rate),
                    old_route: sample.route,
                    send_gain: None,
                    gain: Ramp::constant(sample.mix.gain),
                    pan: Ramp::constant(sample.mix.pan),
                    elapsed: 0.,
                    cursor: f64::from(command.window.offset) * f64::from(sample.clip.sample_rate),
                    window: std::mem::take(&mut command.window),
                    sample,
                    stopping: false,
                    finished: false,
                });
            }
            let (mix, stop) = (command.mix.take(), command.stop.take());
            if let Some(playing) = playing {
                if let Some((route, rate)) = command.motion.take() {
                    playing.sample.route = route;
                    if playing.sample.rate != rate {
                        playing.rate.retarget(rate, 0.01);
                        playing.sample.rate = rate;
                    }
                }
                if let Some(mix) = mix.filter(|_| !playing.stopping) {
                    playing.gain.retarget(mix.gain, 0.01);
                    playing.pan.retarget(mix.pan, 0.01);
                }
                if let Some(fade) = stop {
                    playing.gain.retarget(0.0, fade);
                    playing.stopping = true;
                }
            }
        }
    }

    fn process(&mut self, out: &mut [Frame], dt: f64, _: &Info) {
        out.fill(Frame::ZERO);
        let slots = self
            .shared
            .iter()
            .zip(&mut self.voices)
            .zip(&mut self.tails);
        for ((slot, playing), tail) in slots {
            if let Some(voice) = playing
                && !voice.finished
                && !voice.routed(out, dt, &self.ports)
            {
                slot.finished.store(voice.generation, Ordering::Relaxed);
                voice.finished = true;
            }
            // A tail's handle is no longer tracked by the game thread, so it reports nothing.
            if let Some(voice) = tail
                && !voice.finished
                && !voice.routed(out, dt, &self.ports)
            {
                voice.finished = true;
            }
        }
    }

    fn finished(&self) -> bool {
        false
    }
}

/// Moves a voice's clip to a free retirement cell and empties the voice; returns whether there was a cell.
fn retire(retired: &mut Retired, voice: &mut Option<Playing>) -> bool {
    let Some(cell) = retired.iter_mut().find(|cell| cell.is_none()) else {
        return false;
    };
    *cell = voice
        .take()
        .map(|voice| (voice.sample.clip, voice.window.fades));
    true
}

struct Playing {
    bus: usize,
    old_route: Option<crate::spatial::Route>,
    send_gain: Option<f32>,
    rate: Ramp,
    generation: u32,
    gain: Ramp,
    pan: Ramp,
    sample: Sample,
    cursor: f64,
    window: crate::CueWindow,
    elapsed: f64,
    stopping: bool,
    finished: bool,
}

impl Playing {
    /// Fades to silence within `limit` seconds, keeping a stop fade that already ends sooner.
    fn fade_out(&mut self, limit: f32) {
        if !self.stopping || self.gain.remaining() > f64::from(limit) {
            self.gain.retarget(0.0, limit);
        }
        self.stopping = true;
    }

    fn routed(&mut self, out: &mut [Frame], dt: f64, ports: &crate::layout::Ports) -> bool {
        let old = self.old_route;
        let new = self.sample.route;
        if old.is_none() && new.is_none() {
            return self.render(out, dt);
        }
        self.old_route = new;
        let mut block = [Frame::ZERO; crate::layout::BLOCK];
        let scratch = &mut block[..out.len()];
        let alive = self.render(scratch, dt);
        let source = ports.source_gain(self.bus);
        let from = self.send_gain.replace(source).unwrap_or(source);
        if from == source
            && old == new
            && let Some(crate::spatial::Route(bus, amount)) = new
        {
            let scale = if ports.route_scaled(bus, scratch, amount * source) {
                1. - amount
            } else {
                1.
            };
            for (dest, x) in out.iter_mut().zip(scratch) {
                *dest += *x * scale;
            }
            return alive;
        }
        let len = out.len() as f32;
        for (j, (dest, x)) in out.iter_mut().zip(scratch.iter()).enumerate() {
            let t = (j + 1) as f32 / len;
            let wet = old.map_or(0., |r| r.1) * (1. - t) + new.map_or(0., |r| r.1) * t;
            *dest += *x * (1. - wet);
        }
        for (route, enter) in [(old, false), (new, true)] {
            if let Some(crate::spatial::Route(bus, amount)) = route {
                let mut send = [Frame::ZERO; crate::layout::BLOCK];
                for (j, x) in scratch.iter().enumerate() {
                    let t = (j + 1) as f32 / len;
                    send[j] = *x * (from + (source - from) * t) * if enter { t } else { 1. - t };
                }
                if !ports.route_scaled(bus, &send[..out.len()], amount) {
                    for (dest, x) in out.iter_mut().zip(send) {
                        *dest += x * amount;
                    }
                }
            }
        }
        alive
    }
    fn render(&mut self, out: &mut [Frame], dt: f64) -> bool {
        let clip = &self.sample.clip;
        let len = clip.len();
        let step = f64::from(clip.sample_rate);
        for frame in out {
            let index = self.cursor as usize;
            if index >= len || (self.stopping && self.gain.done()) {
                return false;
            }
            let fraction = (self.cursor - index as f64) as f32;
            let next = if index + 1 < len {
                clip.frame(index + 1)
            } else if self.sample.looped {
                clip.frame(0)
            } else {
                Frame::ZERO
            };
            let mut mixed = clip.frame(index) * (1.0 - fraction) + next * fraction;
            if self.sample.spatial {
                mixed = mixed.as_mono().panned(Panning(self.pan.value()));
            }
            if self.window.duration > 0. {
                let t = self.elapsed as f32;
                let left = self.window.duration - t;
                if left <= 0. {
                    return false;
                }
                mixed *= self.window.gain_at(t);
                self.elapsed += dt;
            } else if self.window.faded() {
                // Without a duration the excerpt ends with the sample, at the rate it plays now.
                let left = if self.sample.looped {
                    f32::INFINITY
                } else {
                    ((len as f64 - self.cursor) / (step * f64::from(self.rate.value()))) as f32
                };
                mixed *= self.window.gain(self.elapsed as f32, left);
                self.elapsed += dt;
            }
            *frame += mixed * self.gain.value();
            self.gain.advance(dt);
            self.pan.advance(dt);
            self.cursor += step * f64::from(self.rate.value()) * dt;
            self.rate.advance(dt);
            if self.sample.looped && self.cursor >= len as f64 {
                self.cursor %= len as f64;
            }
        }
        true
    }
}

pub(crate) struct Ramp {
    from: f32,
    to: f32,
    duration: f32,
    elapsed: f64,
}

impl Ramp {
    /// Starts a linear interpolation between two levels over a duration in seconds.
    pub fn new(from: f32, to: f32, duration: f32) -> Self {
        Self {
            from,
            to,
            duration,
            elapsed: 0.0,
        }
    }

    /// Creates a completed ramp holding one level.
    pub fn constant(value: f32) -> Self {
        Self::new(value, value, 0.0)
    }

    /// Starts a new ramp from the current level over the specified seconds.
    pub fn retarget(&mut self, to: f32, duration: f32) {
        *self = Self::new(self.value(), to, duration);
    }

    /// Interpolated level at the accumulated elapsed time.
    pub fn value(&self) -> f32 {
        lerp(self.from, self.to, progress(self.elapsed, self.duration))
    }

    /// Adds the elapsed interval in seconds to the ramp clock.
    pub fn advance(&mut self, dt: f64) {
        self.elapsed += dt;
    }

    /// Whether elapsed time has reached the ramp duration.
    pub fn done(&self) -> bool {
        self.elapsed >= f64::from(self.duration)
    }

    fn remaining(&self) -> f64 {
        f64::from(self.duration) - self.elapsed
    }
}
