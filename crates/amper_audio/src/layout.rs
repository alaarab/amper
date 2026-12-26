//! Serializable right-to-left bus graph and its prepared renderer.
use super::{
    Audio, Bus, BusId, BusSpec, Error, MAX_BUSES,
    fx::{Insert, Processor},
};
use kira::{Frame, effect::Effect, info::Info};
use serde::{Deserialize, Serialize};
use std::sync::{
    Arc, Mutex,
    atomic::{AtomicU32, Ordering::Relaxed},
};

/// An axis-aligned audio region in world metres. Its owning strip receives the send.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Room {
    /// Centre of the send volume in world metres.
    pub center: [f32; 3],
    /// Positive full extents along each world axis in metres.
    pub size: [f32; 3],
    /// Fraction of source audio sent to this strip, from 0 to 1.
    pub amount: f32,
    /// Higher values win when a source lies inside several rooms.
    pub priority: i32,
}
impl Default for Room {
    fn default() -> Self {
        Self {
            center: [0.; 3],
            size: [10.; 3],
            amount: 0.35,
            priority: 0,
        }
    }
}
impl Room {
    fn area(&self, bus: BusId) -> super::AudioArea {
        let center = super::Vec3::from_array(self.center);
        let half = super::Vec3::from_array(self.size) * 0.5;
        super::AudioArea {
            min: center - half,
            max: center + half,
            amount: self.amount,
            priority: self.priority,
            bus,
        }
    }
}
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
/// One named bus with routing, fader and ordered insert settings.
pub struct Strip {
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    /// World volumes that send sources into this strip.
    pub areas: Vec<Room>,
    /// Unique nonblank identifier used by sends.
    pub name: String,
    /// None routes to master. Master has no send.
    pub send: Option<String>,
    /// Fader level from −80 to +12 dB. The minimum silences the strip.
    pub db: f32,
    /// Silence this strip's output.
    pub mute: bool,
    /// Isolate this strip and its inputs while retaining the route to master.
    pub solo: bool,
    /// Skip the insert chain while retaining bus routing.
    pub bypass: bool,
    /// Inserts applied in list order, at most 32 per strip.
    pub effects: Vec<Insert>,
}
impl Strip {
    /// Creates an unmuted 0 dB strip without effects or rooms.
    pub fn new(name: impl Into<String>) -> Self {
        Self {
            areas: vec![],
            name: name.into(),
            send: None,
            db: 0.,
            mute: false,
            solo: false,
            bypass: false,
            effects: vec![],
        }
    }
}
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
/// Serializable mixer graph with up to 64 strips.
pub struct BusLayout(
    /// Master first, then children after their send destinations.
    pub Vec<Strip>,
);
impl Default for BusLayout {
    fn default() -> Self {
        Self(Bus::NAMES.into_iter().map(Strip::new).collect())
    }
}
impl BusLayout {
    fn parent(&self, i: usize) -> Option<usize> {
        self.0[i].send.as_ref().map_or(Some(0), |name| {
            self.0[..i].iter().position(|s| s.name == *name)
        })
    }
    /// Checks the graph and its processing budget before installation.
    ///
    /// # Errors
    /// Rejects invalid names, routing, levels, rooms or effects and delay storage above 64 MiB.
    pub fn validate(&self) -> Result<(), Error> {
        if self.0.is_empty()
            || self.0.len() > MAX_BUSES
            || self.0[0].name != "master"
            || self.0[0].send.is_some()
        {
            return Err("Expected master first and at most 64 buses".into());
        }
        for (i, s) in self.0.iter().enumerate() {
            if s.name.trim().is_empty()
                || self.0[..i].iter().any(|other| other.name == s.name)
                || self.parent(i).is_none()
                || !(-80.0..=12.).contains(&s.db)
                || s.areas.iter().any(|room| {
                    let a = room.area(BusId(i as u16));
                    !a.min.is_finite()
                        || !a.max.is_finite()
                        || !a.min.cmplt(a.max).all()
                        || !(0.0..=1.).contains(&room.amount)
                })
                || s.effects.len() > 32
                || !s.effects.iter().all(Insert::valid)
            {
                return Err(format!("Invalid bus, send or insert on {}", s.name).into());
            }
        }
        let frames: usize = self
            .0
            .iter()
            .flat_map(|s| &s.effects)
            .map(Processor::memory)
            .sum();
        if frames > 8 * 1024 * 1024 {
            return Err("Bus delay memory exceeds 64 MiB".into());
        }
        Ok(())
    }
    /// Allocates a renderer and resolves solo routing on the calling thread.
    /// Call this outside the audio thread.
    ///
    /// # Errors
    /// Propagates layout validation failures.
    pub fn prepare(&self) -> Result<BusRenderer, Error> {
        self.validate()?;
        let any = self.0.iter().any(|s| s.solo);
        let mut feed = vec![false; self.0.len()];
        let mut pass = feed.clone();
        for (i, s) in self.0.iter().enumerate() {
            feed[i] = !any || s.solo || (i > 0 && feed[self.parent(i).unwrap()]);
            if s.solo {
                let mut j = i;
                while j > 0 {
                    j = self.parent(j).unwrap();
                    pass[j] = true;
                }
            }
        }
        Ok(BusRenderer(
            self.0
                .iter()
                .enumerate()
                .map(|(i, s)| Channel {
                    parent: self.parent(i).unwrap(),
                    gain: if s.mute || s.db <= -80. || !(feed[i] || pass[i]) {
                        0.
                    } else {
                        10f32.powf(s.db / 20.)
                    },
                    trim: if s.mute || s.db <= -80. {
                        0.
                    } else {
                        10f32.powf(s.db / 20.)
                    },
                    last_gain: None,
                    direct: feed[i],
                    chain: s
                        .effects
                        .iter()
                        .cloned()
                        .map(|mut ins| {
                            ins.enabled &= !s.bypass;
                            Processor::new(ins)
                        })
                        .collect(),
                    frames: [Frame::ZERO; BLOCK],
                    peak: [0.; 2],
                })
                .collect(),
        ))
    }
}
pub(crate) const BLOCK: usize = 128;
struct Channel {
    parent: usize,
    gain: f32,
    trim: f32,
    last_gain: Option<f32>,
    direct: bool,
    chain: Vec<Processor>,
    frames: [Frame; BLOCK],
    peak: [f32; 2],
}
/// Prepared stereo bus graph that accumulates inputs for each render block.
pub struct BusRenderer(Vec<Channel>);
impl BusRenderer {
    /// Accumulate one stereo block, then call render once with the same frame count.
    pub fn input(&mut self, bus: usize, frames: &[Frame]) {
        assert!(frames.len() <= BLOCK, "input exceeds 128 frames");
        let c = &mut self.0[bus];
        if c.direct {
            for (a, b) in c.frames.iter_mut().zip(frames) {
                *a += *b;
            }
        }
    }
    /// Left and right linear peaks for the indexed strip.
    ///
    /// # Panics
    /// The index must refer to a prepared strip.
    pub fn peak(&self, bus: usize) -> [f32; 2] {
        self.0[bus].peak
    }
    /// Render up to 128 stereo frames, consuming all inputs.
    pub fn render(&mut self, out: &mut [Frame], sample_rate: f32) {
        assert!(sample_rate.is_finite() && sample_rate > 0.);
        assert!(out.len() <= BLOCK, "output exceeds 128 frames");
        self.mix(out, sample_rate.recip(), None);
        for c in &mut self.0 {
            c.frames[out.len()..].fill(Frame::ZERO);
        }
    }
    fn mix(&mut self, out: &mut [Frame], dt: f32, io: Option<&Ports>) {
        for i in (0..self.0.len()).rev() {
            let (left, right) = self.0.split_at_mut(i);
            let c = &mut right[0];
            let frames = &mut c.frames[..out.len()];
            for p in &mut c.chain {
                p.process(frames, dt);
            }
            let dest = if i == 0 {
                &mut *out
            } else {
                &mut left[c.parent].frames[..out.len()]
            };
            let gain = c.gain
                * io.filter(|_| i != 0)
                    .map_or(1., |io| f32::from_bits(io.bus[i].gain.load(Relaxed)));
            c.peak = [0.; 2];
            let from = c.last_gain.replace(gain).unwrap_or(gain);
            let len = frames.len() as f32;
            for (j, (x, y)) in frames.iter_mut().zip(dest).enumerate() {
                let g = from + (gain - from) * ((j + 1) as f32 / len);
                let v = *x * g;
                c.peak[0] = c.peak[0].max(v.left.abs());
                c.peak[1] = c.peak[1].max(v.right.abs());
                if i == 0 {
                    *y = v
                } else {
                    *y += v
                }
                *x = Frame::ZERO;
            }
            if let Some(io) = io {
                for (cell, v) in io.bus[i].peak.iter().zip(c.peak) {
                    cell.fetch_max(v.to_bits(), Relaxed);
                }
            }
        }
    }
}
struct Port {
    frames: Mutex<[Frame; BLOCK]>,
    source: AtomicU32,
    gain: AtomicU32,
    peak: [AtomicU32; 2],
}
#[derive(Default)]
struct Swap {
    pending: Option<BusRenderer>,
    retired: Option<BusRenderer>,
}
pub(crate) struct Ports {
    bus: Vec<Port>,
    swap: Mutex<Swap>,
    active: AtomicU32,
    callbacks: AtomicU32,
    #[cfg(not(target_arch = "wasm32"))]
    pub(crate) played: AtomicU32,
    #[cfg(not(target_arch = "wasm32"))]
    pub(crate) rate: AtomicU32,
    pub(crate) quiet: std::sync::atomic::AtomicBool,
}
impl Ports {
    /// Creates shared bus buffers and a pending renderer slot.
    pub fn new() -> Arc<Self> {
        Arc::new(Self {
            bus: (0..MAX_BUSES)
                .map(|_| Port {
                    frames: Mutex::new([Frame::ZERO; BLOCK]),
                    source: AtomicU32::new(1f32.to_bits()),
                    gain: AtomicU32::new(1f32.to_bits()),
                    peak: Default::default(),
                })
                .collect(),
            swap: Mutex::default(),
            active: AtomicU32::new(0),
            callbacks: AtomicU32::new(0),
            #[cfg(not(target_arch = "wasm32"))]
            played: AtomicU32::new(0),
            #[cfg(not(target_arch = "wasm32"))]
            rate: AtomicU32::new(0),
            quiet: Default::default(),
        })
    }
    #[cfg(not(target_arch = "wasm32"))]
    pub(crate) fn master_muted(&self) -> bool {
        f32::from_bits(self.bus[0].gain.load(Relaxed)) == 0.0
    }

    /// Publishes a linear bus gain to the render thread.
    ///
    /// # Panics
    /// The index must fit the bus table.
    pub fn gain(&self, i: usize, g: f32) {
        self.bus[i].gain.store(g.to_bits(), Relaxed);
    }
    /// Queues a prepared graph for the next swap and drops the retired graph.
    ///
    /// # Panics
    /// The swap mutex must not be poisoned.
    pub fn install(&self, r: BusRenderer) {
        let mut s = self.swap.lock().unwrap();
        s.retired = None;
        s.pending = Some(r);
    }
    /// Combines source and slider gains, using a gain of 1 for master to avoid applying it twice.
    ///
    /// # Panics
    /// The index must fit the bus table.
    pub fn source_gain(&self, i: usize) -> f32 {
        // Every return already passes through Master on its way to the device.
        if i == 0 {
            return 1.;
        }
        let p = &self.bus[i];
        f32::from_bits(p.source.load(Relaxed)) * f32::from_bits(p.gain.load(Relaxed))
    }
    /// Adds scaled frames to the bus buffer without blocking, reporting false for inactive or busy buses.
    pub fn route_scaled(&self, i: usize, input: &[Frame], scale: f32) -> bool {
        if i >= self.active.load(Relaxed) as usize {
            return false;
        }
        if let Ok(mut frames) = self.bus[i].frames.try_lock() {
            for (x, y) in frames.iter_mut().zip(input) {
                *x += *y * scale;
            }
            return true;
        }
        false
    }
}
pub(crate) struct Tap(pub Arc<Ports>, pub usize);
impl Effect for Tap {
    fn process(&mut self, input: &mut [Frame], _: f64, _: &Info) {
        if self.0.route_scaled(self.1, input, 1.) {
            input.fill(Frame::ZERO);
        }
    }
}
pub(crate) struct Master(pub Arc<Ports>, pub Option<BusRenderer>);
impl Effect for Master {
    fn process(&mut self, out: &mut [Frame], dt: f64, _: &Info) {
        if let Some(r) = &mut self.1 {
            r.input(0, out);
            for (i, port) in self.0.bus.iter().enumerate().take(r.0.len()) {
                if let Ok(mut frames) = port.frames.try_lock() {
                    r.input(i, &frames[..out.len()]);
                    frames[..out.len()].fill(Frame::ZERO);
                }
            }
            r.mix(out, dt as f32, Some(&self.0));
        }
    }
    fn on_start_processing(&mut self) {
        self.0.callbacks.fetch_add(1, Relaxed);
        // Swap before any tracks render. The control thread reclaims the displaced graph.
        if let Ok(mut s) = self.0.swap.try_lock()
            && let Some(mut next) = s.pending.take()
        {
            if let Some(old) = &mut self.1 {
                for (a, b) in next.0.iter_mut().zip(&mut old.0) {
                    a.last_gain = b.last_gain;
                    for (new, previous) in a.chain.iter_mut().zip(&mut b.chain) {
                        new.inherit(previous);
                    }
                }
            }
            for (port, c) in self.0.bus.iter().zip(&next.0) {
                port.source.store(c.trim.to_bits(), Relaxed);
            }
            self.0.active.store(next.0.len() as u32, Relaxed);
            s.retired = self.1.replace(next);
        }
    }
}
impl Audio {
    /// Wrapping count of output callbacks, or `None` without a mixer.
    /// A change means output is pulling samples, even when muted. An offline
    /// mixer advances only when rendered explicitly.
    pub fn output_callbacks(&self) -> Option<u32> {
        self.output
            .as_ref()
            .map(|output| output.ports.callbacks.load(Relaxed))
    }

    /// Layout starts with the registered buses in registration order. Append new buses by name.
    pub fn apply_layout(&mut self, layout: &BusLayout) -> Result<(), Error> {
        let r = layout.prepare()?;
        let n = self.buses.0.len();
        if layout.0.len() < n
            || self
                .buses
                .0
                .iter()
                .zip(&layout.0)
                .any(|(b, s)| b.spec.name != s.name)
        {
            return Err("Layout must start with registered buses in order".into());
        }
        // Keep admission, bank checks and rendered sends on the same ancestry.
        let mut buses = super::Buses(vec![self.buses.0[0].clone()]);
        let mut rooms = vec![];
        for (i, s) in layout.0.iter().enumerate() {
            rooms.extend(s.areas.iter().map(|room| room.area(BusId(i as u16))));
            if i > 0 {
                let mut spec = self
                    .buses
                    .0
                    .get(i)
                    .map_or_else(|| BusSpec::new(&s.name), |b| b.spec.clone());
                spec.parent = Some(BusId(layout.parent(i).unwrap() as u16));
                buses.push(spec)?;
            }
        }
        if let Some(out) = &mut self.output {
            out.add_buses(self.capacity, &buses.0[n..])?;
        }
        for b in &buses.0[n..] {
            self.install_bus(b.clone());
        }
        self.buses = buses;
        // Parents precede their children. Preserve solo pass-through for
        // descendants even when a parent's own direct input is silent.
        let mut path = [1.; MAX_BUSES];
        for (i, channel) in r.0.iter().enumerate() {
            path[i] = channel.gain * path[channel.parent];
            self.layout_gain[i] = if channel.direct { path[i] } else { 0. };
        }
        if !rooms.is_empty()
            || self
                .layout
                .as_ref()
                .is_some_and(|l| l.0.iter().any(|s| !s.areas.is_empty()))
        {
            self.space.areas = rooms;
        }
        if let Some(out) = &self.output {
            out.ports.install(r);
        }
        self.layout = Some(layout.clone());
        Ok(())
    }
    /// Direct source gain through the authored sends and runtime controls.
    /// External decoders can follow mixer levels without running the effects chain.
    pub fn effective_gain(&self, bus: impl Into<BusId>) -> f32 {
        let bus = bus.into();
        let Some(entry) = self.buses.0.get(bus.index()) else {
            return 0.;
        };
        entry.ancestors.iter().fold(
            self.layout_gain[bus.index()] * self.bus_volume(bus),
            |gain, parent| gain * self.bus_volume(*parent),
        )
    }
    /// Stereo peaks since the previous read, before the device master volume and safety limiter.
    pub fn take_peak(&self, bus: impl Into<BusId>) -> [f32; 2] {
        self.output.as_ref().map_or([0.; 2], |o| {
            o.ports.bus[bus.into().index()]
                .peak
                .each_ref()
                .map(|x| f32::from_bits(x.swap(0, Relaxed)))
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        Effect as Fx, Emit,
        mix_tests::{play, render, rendered},
        tests::allocations,
    };
    #[cfg(not(target_arch = "wasm32"))]
    #[test]
    fn output_progress_counts_mixer_callbacks_even_when_silent() {
        let mut audio = Audio::with_capacity(1);
        assert_eq!(audio.output_callbacks(), None);
        audio.enable_offline_output().unwrap();
        audio.set_muted(true);
        assert_eq!(audio.output_callbacks(), Some(0));
        assert!(audio.render_offline(&mut [[0.; 2]; 128]));
        assert_eq!(audio.output_callbacks(), Some(1));
    }

    #[test]
    fn master_room_send_applies_trim_once() {
        let mut a = rendered(
            2,
            br#"{"tone":{"files":["tone.wav"],"bus":"master","loop":true}}"#,
        );
        let mut layout = BusLayout::default();
        layout.0[0].db = -6.;
        layout.0[2].areas.push(Room {
            amount: 1.,
            ..Room::default()
        });
        a.apply_layout(&layout).unwrap();
        play(&mut a, "tone", Emit::World(crate::Vec3::ZERO));
        render(&mut a);
        let sent = a.take_peak(Bus::Sfx)[0];
        assert!(sent > 0.);
        assert!((a.take_peak(Bus::Master)[0] / sent - 0.501187).abs() < 0.00001);
    }

    #[test]
    fn authored_room_obeys_source_mute_and_send_quotas() {
        let mut a = rendered(
            3,
            br#"{"tone":{"files":["tone.wav"],"bus":"sfx","loop":true}}"#,
        );
        let mut layout = BusLayout::default();
        layout.0[2].send = Some("music".into());
        layout.0[2].mute = true;
        layout.0[3].areas.push(Room {
            amount: 1.,
            ..Room::default()
        });
        a.apply_layout(&layout).unwrap();
        play(&mut a, "tone", Emit::World(crate::Vec3::ZERO));
        assert_eq!(a.active_voices(Bus::Music), 1);
        assert!(render(&mut a).iter().all(|&x| x == 0.));
        layout.0[2].mute = false;
        a.apply_layout(&layout).unwrap();
        render(&mut a);
        assert!(a.take_peak(Bus::Ui)[0] > 0.);
    }

    #[test]
    fn moving_between_dry_and_wet_buses() {
        use crate::{AudioArea, FrameTime, Vec3};
        let mut a = rendered(
            2,
            br#"{"tone":{"files":["tone.wav"],"bus":"sfx","loop":true}}"#,
        );
        let mut layout = BusLayout::default();
        layout.0.push(Strip::new("hall"));
        layout.0[5]
            .effects
            .push(Insert::new(Fx::Reverb { decay: 0.7 }));
        a.apply_layout(&layout).unwrap();
        let hall = a.bus("hall").unwrap();
        a.set_audio_areas(vec![AudioArea {
            min: Vec3::splat(-0.5),
            max: Vec3::splat(0.5),
            priority: 1,
            bus: hall,
            amount: 1.,
        }])
        .unwrap();
        let h = play(&mut a, "tone", Emit::World(Vec3::ZERO));
        assert!(render(&mut a).iter().all(|&x| x == 0.));
        assert_eq!(a.take_peak(Bus::Sfx), [0.; 2]);
        for _ in 0..14 {
            render(&mut a);
        }
        assert!(a.take_peak(hall)[0] > 0.);
        a.move_source(h, Vec3::X);
        a.update(
            FrameTime {
                index: 1,
                now: 0.04,
                real_dt: 0.04,
                ..Default::default()
            },
            Vec3::ZERO,
            &[],
        );
        render(&mut a);
        assert!(a.take_peak(Bus::Sfx)[1] > 0.);
        assert!(a.take_peak(hall)[0] > 0.);
    }

    #[test]
    fn wet_history_survives_unrelated_fader_edit() {
        let mut a = rendered(
            2,
            br#"{"tone":{"files":["tone.wav"],"bus":"ui","loop":true}}"#,
        );
        let mut layout = BusLayout::default();
        layout.0[3].effects.push(Insert::new(Fx::Delay {
            seconds: 0.004,
            feedback: 0.,
        }));
        a.apply_layout(&layout).unwrap();
        play(&mut a, "tone", Emit::Ui);
        assert!(render(&mut a).iter().all(|&x| x == 0.));
        layout.0[1].db = -3.;
        a.apply_layout(&layout).unwrap();
        assert!(render(&mut a)[255] > 0.4);
    }

    #[test]
    fn live_swap_and_meter() {
        let mut a = rendered(
            2,
            br#"{"tone":{"files":["tone.wav"],"bus":"ui","loop":true}}"#,
        );
        let mut layout = BusLayout::default();
        layout.0[3].send = Some("sfx".into());
        layout.0[2]
            .effects
            .push(Insert::new(Fx::Limiter { ceiling_db: -12. }));
        a.apply_layout(&layout).unwrap();
        play(&mut a, "tone", Emit::Ui);
        let first = render(&mut a);
        assert!((first[0] - 0.251189).abs() < 0.001, "{}", first[0]);
        assert_eq!(a.take_peak(Bus::Ui), [0.5; 2]);
        assert_eq!(a.take_peak(Bus::Ui), [0.; 2]);
        layout.0[3].mute = true;
        a.apply_layout(&layout).unwrap();
        let count = allocations(|| {
            let ramp = render(&mut a);
            assert_eq!(ramp[255], 0.);
            assert!(render(&mut a).iter().all(|x| *x == 0.));
        });
        assert_eq!(count, 0);
    }
}
