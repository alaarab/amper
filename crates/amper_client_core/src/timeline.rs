//! Frame intervals and rate control for presentation clocks.
use crate::{HoldCall, Observer, RigId};

/// The presentation clock for one frame: a monotonic index, seconds since start, the scaled
/// delta used for motion and the unscaled real delta. A fixed-step capture sets `fixed`.
#[derive(Debug, Default, Clone, Copy, PartialEq)]
pub struct FrameTime {
    /// Zero-based frame number, advancing even for zero-length intervals.
    pub index: u64,
    /// Clock position in seconds at the end of this interval.
    pub now: f64,
    /// Seconds of simulation or presentation time for this update.
    pub dt: f32,
    /// Unscaled frame interval in seconds.
    pub real_dt: f32,
    /// Whether intervals come from a predetermined schedule.
    pub fixed: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
/// Selects the clock affected by a playback hold.
pub enum TimelineId {
    /// Shared clock for world presentation.
    World,
    /// Clock for effects that select the UI timeline. UI tree animations use frame time even when
    /// this clock is paused.
    Ui,
    /// Clock for built-in camera shake and any camera motion the game ties to it.
    Camera,
    /// Independent playback clock for one animated rig.
    Rig(
        /// Rig whose playback is affected.
        RigId,
    ),
}

#[derive(Debug, Clone, Copy, PartialEq)]
/// Request to slow or freeze a presentation timeline for a finite interval.
pub struct HitStop {
    /// Positive finite duration in unscaled seconds.
    pub seconds: f32,
    /// Playback multiplier from zero (freeze) to one (unchanged).
    pub scale: f32,
}

#[derive(Debug, Clone, Copy, serde::Serialize, serde::Deserialize)]
/// Limits total time under slowdown per timeline in any sliding window. Overlapping intervals count
/// only once.
pub struct HitStopLimits {
    /// Positive finite window duration in seconds.
    pub window: f32,
    /// Allowed seconds under slowdown, from zero through the window length.
    pub max_held: f32,
}

impl Default for HitStopLimits {
    fn default() -> Self {
        Self {
            window: 0.155,
            max_held: 0.120,
        }
    }
}

#[derive(Clone, Copy, Default)]
struct Hold {
    start: f64,
    end: f64,
    scale: f32,
}

const MAX_HOLDS: usize = 32;

#[derive(Default)]
struct Timeline {
    holds: [Hold; MAX_HOLDS],
    len: usize,
    elapsed: f64,
}

impl Timeline {
    fn prune(&mut self, cutoff: f64) {
        let mut out = 0;
        for i in 0..self.len {
            let hold = self.holds[i];
            if hold.end > cutoff {
                self.holds[out] = hold;
                out += 1;
            }
        }
        self.len = out;
    }

    fn active(&self) -> &[Hold] {
        &self.holds[..self.len]
    }

    fn union_in_window(&self, start: f64, end: f64) -> f64 {
        // Holds are appended in chronological order. Adding them together would count overlap twice.
        let mut covered_to = start;
        let mut held = 0.0;
        for hold in self.active() {
            let left = hold.start.max(covered_to);
            let right = hold.end.min(end);
            if left < right {
                held += right - left;
                covered_to = right;
            }
        }
        held
    }

    fn request(&mut self, start: f64, h: HitStop, limits: HitStopLimits) -> bool {
        if self.len == MAX_HOLDS {
            return false;
        }
        let window = f64::from(limits.window);
        let maximum = f64::from(limits.max_held);
        self.holds[self.len] = Hold {
            start,
            end: start + f64::from(h.seconds),
            scale: h.scale,
        };
        self.len += 1;
        // The held duration is piecewise linear as a window slides. Its maxima occur
        // at a hold endpoint or when the window's left edge reaches a hold start.
        let within_limit = self.active().iter().all(|hold| {
            [hold.end, hold.start + window]
                .into_iter()
                .all(|end| self.union_in_window(end - window, end) <= maximum + 1e-9)
        });
        if !within_limit {
            self.len -= 1;
        }
        within_limit
    }

    fn scale_at(&self, at: f64) -> f32 {
        self.active()
            .iter()
            .filter(|hold| hold.start <= at && at < hold.end)
            .fold(1.0_f32, |scale, hold| scale.min(hold.scale))
    }

    fn scaled_dt(&self, start: f64, end: f64) -> f64 {
        self.combined_dt(start, end, None)
    }

    fn combined_dt(&self, start: f64, end: f64, other: Option<&Self>) -> f64 {
        let mut cursor = start;
        let mut elapsed = 0.0;
        while cursor < end {
            let boundary = self
                .active()
                .iter()
                .chain(other.into_iter().flat_map(Self::active))
                .flat_map(|h| [h.start, h.end])
                .filter(|t| *t > cursor)
                .fold(end, f64::min);
            elapsed += (boundary - cursor)
                * f64::from(
                    self.scale_at(cursor)
                        .min(other.map_or(1., |t| t.scale_at(cursor))),
                );
            cursor = boundary;
        }
        elapsed
    }
}

/// Independent presentation clocks. Simulation means displayed motion only.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PresentationLayer {
    /// Skeletal animation playback.
    Animation,
    /// Visual effect playback.
    Vfx,
    /// Displayed simulation motion, independent of authoritative ticks.
    Simulation,
}

/// Rate-scaled world, UI, camera and per-rig clocks. Hit-stop pauses the rigs a caller
/// selects without pausing the world clock, and advances the display timeline smoothly.
pub struct Timelines {
    fixed: [Timeline; 6],
    rigs: Vec<(RigId, Timeline)>,
    limits: HitStopLimits,
    start: f64,
    end: f64,
    started: bool,
    /// Receives targeted hold requests and their acceptance results.
    pub observer: Observer<HoldCall>,
}

impl Timelines {
    /// Reserve space for the given number of rig clocks alongside the shared clocks.
    pub fn new(rigs: usize) -> Self {
        crate::heap_scope!(Anim);
        Self {
            fixed: std::array::from_fn(|_| Timeline::default()),
            rigs: Vec::with_capacity(rigs),
            start: 0.0,
            end: 0.0,
            started: false,
            limits: HitStopLimits::default(),
            observer: Observer::default(),
        }
    }

    /// Replace the sliding budget, leaving it unchanged and reporting false for invalid limits.
    pub fn set_hit_stop_limits(&mut self, limits: HitStopLimits) -> bool {
        if !limits.window.is_finite()
            || limits.window <= 0.0
            || !(0.0..=limits.window).contains(&limits.max_held)
        {
            return false;
        }
        self.limits = limits;
        true
    }

    fn for_each_timeline(&mut self, mut f: impl FnMut(&mut Timeline)) {
        for timeline in &mut self.fixed {
            f(timeline);
        }
        for (_, timeline) in &mut self.rigs {
            f(timeline);
        }
    }

    /// Open the frame interval using the supplied delta and prune expired history.
    pub fn begin(&mut self, t: FrameTime) {
        self.start = self.end;
        self.end += f64::from(t.dt);
        self.started = true;
        self.prune();
    }

    /// Begin the interval ending at the display clock's absolute sample.
    pub fn begin_at(&mut self, now: f64) {
        if !self.started {
            self.end = now;
            self.for_each_timeline(|timeline| timeline.elapsed = now);
            self.started = true;
        }
        self.start = self.end;
        self.end = now.max(self.start);
        self.prune();
    }

    fn prune(&mut self) {
        let cutoff = self.start - f64::from(self.limits.window);
        self.for_each_timeline(|timeline| timeline.prune(cutoff));
    }

    /// Call once after presentation to add the scaled frame intervals to accumulated time. Calling
    /// again adds them again.
    pub fn end_frame(&mut self) {
        let (start, end) = (self.start, self.end);
        self.for_each_timeline(|timeline| timeline.elapsed += timeline.scaled_dt(start, end));
    }

    fn rig_slot(&self, rig: RigId) -> Result<usize, usize> {
        self.rigs.binary_search_by_key(&rig, |&(id, _)| id)
    }

    /// Releases history for a rig that is no longer alive.
    pub fn remove_rig(&mut self, rig: RigId) {
        if let Ok(i) = self.rig_slot(rig) {
            self.rigs.remove(i);
        }
    }

    /// Discard clock history for rigs rejected by the predicate.
    pub fn retain_rigs(&mut self, mut retain: impl FnMut(RigId) -> bool) {
        self.rigs.retain(|(rig, _)| retain(*rig));
    }

    fn index(t: TimelineId) -> Option<usize> {
        match t {
            TimelineId::World => Some(0),
            TimelineId::Ui => Some(1),
            TimelineId::Camera => Some(2),
            TimelineId::Rig(_) => None,
        }
    }

    fn get(&self, t: TimelineId) -> Option<&Timeline> {
        if let Some(index) = Self::index(t) {
            return self.fixed.get(index);
        }
        if let TimelineId::Rig(rig) = t {
            return Some(&self.rigs[self.rig_slot(rig).ok()?].1);
        }
        None
    }

    /// Request one bounded slow-down at the start of this display interval.
    pub fn hold_layer(&mut self, layer: PresentationLayer, h: HitStop) -> bool {
        h.seconds.is_finite()
            && h.seconds > 0.
            && (0.0..=1.0).contains(&h.scale)
            && (h.scale == 1. || self.fixed[3 + layer as usize].request(self.start, h, self.limits))
    }

    /// Integrate the slower of the layer and local clock across each hold boundary.
    pub fn layer_dt(&self, layer: PresentationLayer, local: TimelineId) -> f32 {
        let clock = &self.fixed[3 + layer as usize];
        if clock.len == 0 {
            return self.dt(local);
        }
        clock.combined_dt(self.start, self.end, self.get(local)) as f32
    }

    /// Seconds advanced this frame, integrating rate changes within the interval.
    pub fn dt(&self, t: TimelineId) -> f32 {
        self.get(t).map_or(self.end - self.start, |timeline| {
            timeline.scaled_dt(self.start, self.end)
        }) as f32
    }

    /// Playback multiplier at frame start, defaulting to one for untracked rigs.
    pub fn scale(&self, t: TimelineId) -> f32 {
        self.get(t)
            .map_or(1.0, |timeline| timeline.scale_at(self.start))
    }

    /// Accumulated scaled seconds through the last committed frame, or the current frame’s unscaled
    /// start time for an untracked rig.
    pub fn elapsed(&self, t: TimelineId) -> f64 {
        self.get(t).map_or(self.start, |timeline| timeline.elapsed)
    }

    /// Request a slowdown from frame start. Invalid requests, exhausted capacity and budget
    /// overruns yield false, while scale one succeeds without a hold.
    pub fn hold(&mut self, t: TimelineId, h: HitStop) -> bool {
        let accepted = h.seconds.is_finite()
            && h.seconds > 0.0
            && (0.0..=1.0).contains(&h.scale)
            && (h.scale == 1.0 || self.request(t, h));
        self.observer.emit(HoldCall {
            timeline: t,
            hit_stop: h,
            accepted,
        });
        accepted
    }

    fn request(&mut self, t: TimelineId, h: HitStop) -> bool {
        if let Some(i) = Self::index(t) {
            return self.fixed[i].request(self.start, h, self.limits);
        }
        let TimelineId::Rig(rig) = t else {
            return false;
        };
        if rig == RigId(u32::MAX) {
            return false;
        }
        let slot = match self.rig_slot(rig) {
            Ok(i) => return self.rigs[i].1.request(self.start, h, self.limits),
            Err(i) => i,
        };
        if self.rigs.len() == self.rigs.capacity() {
            return false;
        }
        let mut timeline = Timeline {
            elapsed: self.start,
            ..Default::default()
        };
        if !timeline.request(self.start, h, self.limits) {
            return false;
        }
        self.rigs.insert(slot, (rig, timeline));
        true
    }
}

impl Default for Timelines {
    fn default() -> Self {
        Self::new(crate::Capacities::default().rigs)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rig_clocks_stay_sorted_and_independent_after_removal() {
        let mut clocks = Timelines::new(400);
        let frame = FrameTime {
            dt: 1.0 / 32.0,
            ..Default::default()
        };
        let hold = |scale| HitStop {
            seconds: 2.0 * frame.dt,
            scale,
        };
        let rate = |id: u32| id as f32 / 512.0;
        clocks.begin(frame);
        for i in 0..400 {
            let id = (i * 137) % 400;
            assert!(clocks.hold(TimelineId::Rig(RigId(id)), hold(rate(id))));
        }
        assert!(clocks.rigs.is_sorted_by_key(|&(id, _)| id));
        assert!(clocks.hold(TimelineId::Rig(RigId(201)), hold(0.0)));
        assert!(clocks.hold(TimelineId::World, hold(0.5)));
        clocks.end_frame();
        clocks.remove_rig(RigId(101));
        clocks.retain_rigs(|id| !id.0.is_multiple_of(4));
        assert!(clocks.rigs.is_sorted_by_key(|&(id, _)| id));

        clocks.begin(frame);
        let check = |clock, scale| {
            assert_eq!(clocks.scale(clock), scale);
            assert_eq!(clocks.dt(clock), frame.dt * scale);
            assert_eq!(clocks.elapsed(clock), f64::from(frame.dt * scale));
        };
        check(TimelineId::World, 0.5);
        for id in 0_u32..400 {
            let scale = match id {
                101 => 1.0,
                201 => 0.0,
                _ if id.is_multiple_of(4) => 1.0,
                _ => rate(id),
            };
            check(TimelineId::Rig(RigId(id)), scale);
        }
    }

    #[test]
    fn elapsed_uses_the_display_origin_and_does_not_sum_rounded_deltas() {
        let mut clocks = Timelines::new(0);
        let origin = 24_000.0;
        let world = TimelineId::World;
        clocks.begin_at(origin);
        assert_eq!(clocks.elapsed(world), origin);
        assert_eq!(clocks.dt(world), 0.0);
        clocks.end_frame();
        for frame in 1..=600 {
            clocks.begin_at(origin + f64::from(frame) / 60.0);
            clocks.end_frame();
        }
        assert_eq!(clocks.elapsed(world), origin + 10.0);
    }

    #[test]
    fn overlapping_holds_observe_the_rolling_cap() {
        let mut clocks = Timelines::new(1);
        let rig = TimelineId::Rig(RigId(0));
        let frame = FrameTime {
            dt: 0.030,
            ..Default::default()
        };
        let stop = HitStop {
            seconds: 0.080,
            scale: 0.0,
        };
        clocks.begin(frame);
        assert!(clocks.hold(rig, stop));
        assert_eq!(clocks.dt(rig), 0.0);
        assert_eq!(clocks.dt(TimelineId::World), frame.dt);
        clocks.end_frame();

        clocks.begin(frame);
        assert!(clocks.hold(rig, stop), "overlap counts once");
        clocks.end_frame();
        clocks.begin(frame);
        clocks.end_frame();
        clocks.begin(frame);
        let extension = HitStop {
            seconds: 0.050,
            scale: 0.0,
        };
        assert!(
            !clocks.hold(rig, extension),
            "the extension would exceed 120 ms"
        );
        assert!((clocks.dt(rig) - 0.010).abs() < 1e-6);
        clocks.end_frame();

        for _ in 0..3 {
            clocks.begin(frame);
            clocks.end_frame();
        }
        clocks.begin(frame);
        assert!(
            clocks.hold(rig, extension),
            "old holds age out of the rolling limit"
        );
    }
}

#[test]
fn layer_holds_integrate_overlapping_actor_and_layer_boundaries() {
    let mut t = Timelines::new(1);
    t.begin(FrameTime {
        dt: 0.1,
        ..Default::default()
    });
    let actor = TimelineId::Rig(RigId(0));
    assert!(t.hold(
        actor,
        HitStop {
            seconds: 0.04,
            scale: 0.
        }
    ));
    assert_eq!(t.layer_dt(PresentationLayer::Animation, actor), t.dt(actor));
    assert!(t.hold_layer(
        PresentationLayer::Animation,
        HitStop {
            seconds: 0.08,
            scale: 0.5
        }
    ));
    assert!((t.layer_dt(PresentationLayer::Animation, actor) - 0.04).abs() < 1e-6);
    assert_eq!(t.layer_dt(PresentationLayer::Vfx, actor), t.dt(actor));
    assert_eq!(t.dt(TimelineId::World), 0.1);
}
