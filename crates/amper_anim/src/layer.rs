use crate::{
    AnimProfiler, RootMotion,
    root_motion::{MotionState, Span},
};
use amper_client_core::AnimEvent;

use crate::{
    ClipId, LayerId, OverlaySample, Play, Pose, PoseHooks, RigId,
    graph::{BlendClip, BlendNode, Fallback, Layer, Source, State, Sync, blend_span},
    inertia::{Inertializer, POSE_BLEND_FLOOR, blend_duration},
    model::{Model, Take, contains},
};

#[derive(Clone, Copy)]
pub(crate) enum Command {
    Play(ClipId, Play),
    Stop(f32),
    Preview(usize),
    Travel(usize),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Selection {
    pub clip: ClipId,
    pub mirrored: bool,
}

pub(crate) struct LayerState {
    pub motion: MotionState,
    pub state: usize,
    pub elapsed: f32,
    pub playback: Option<Selection>,
    pub at: f32,
    // Keep sub-sample precision when advancing a single clip.
    clock: f64,
    pub events: Vec<AnimEvent>,
    pub entry_at: f32,
    pub phase: f32,
    pub active_state: Option<usize>,
    pub duration: Option<f32>,
    pub cadence: f32,
    pub blend_weights: Vec<(ClipId, f32)>,
    pub previous: Option<usize>,
    pub transition_age: f32,
    prior_span: Option<(f32, f32, bool)>,
    blend_clip: Option<BlendClip>,
    cycle: f64,
    pub contacts: [bool; 2],
    pub floor: [f32; 2],
    /// The clip whose floor was last asked for, and its answer before mirroring.
    clip_floor: Option<(ClipId, [f32; 2])>,
    pub strike: bool,
    pub pose_speed: f32,
    pub playing: bool,
    pub pose: Pose,
    reference: Pose,
    procedural: Option<Fallback>,
    pub weight: f32,
    from_weight: f32,
    goal_weight: f32,
    fade_age: f32,
    fade_duration: f32,
    last: Pose,
    before: Pose,
    scratch: Pose,
    blend_scratch: Vec<BlendPose>,
    inertia: Inertializer,
    last_dt: f32,
    started: bool,
    variant: usize,
    options: Option<Play>,
    fidget: Option<Selection>,
    fidget_at: f32,
    next_fidget: f32,
    fidget_index: usize,
    /// Seconds into the clip to sample on the next step, set by a tool or screenshot.
    seek: Option<f32>,
    /// The states left to enter on the way to a destination, the next one last.
    route: Vec<usize>,
    /// The states one chain of immediate transitions has been in.
    chain: Vec<usize>,
}

struct BlendPose {
    pose: Pose,
    reference: Pose,
}

pub(crate) struct LayerStep<'a> {
    pub model: &'a Model,
    pub layer: &'a Layer,
    pub params: &'a [f32],
    pub speed: f32,
    pub feet: Option<&'a crate::feet::Feet>,
    pub place_feet: bool,
    pub dt: f32,
    pub now: f64,
    pub planted: usize,
    pub idle: bool,
    pub command: Option<Command>,
    pub rig: RigId,
    pub index: LayerId,
}

impl LayerState {
    pub(crate) fn heap_bytes(&self) -> usize {
        use amper_client_core::vec_bytes;

        [
            &self.pose,
            &self.reference,
            &self.last,
            &self.before,
            &self.scratch,
        ]
        .into_iter()
        .map(Pose::heap_bytes)
        .sum::<usize>()
            + vec_bytes(&self.events)
            + vec_bytes(&self.blend_weights)
            + vec_bytes(&self.blend_scratch)
            + vec_bytes(&self.route)
            + vec_bytes(&self.chain)
            + self
                .blend_scratch
                .iter()
                .map(|blend| blend.pose.heap_bytes() + blend.reference.heap_bytes())
                .sum::<usize>()
            + self.inertia.heap_bytes()
    }

    pub(crate) fn new(model: &Model, layer: &Layer) -> Self {
        let rest = &model.skeleton.rest;
        // A driven layer waits for a play; a layer that starts in an empty state shows nothing.
        let weight = match layer.states.get(layer.initial) {
            Some(state) if !state.is_empty() => 1.0,
            _ => 0.0,
        };
        Self {
            motion: MotionState::default(),
            state: layer.initial,
            elapsed: 0.0,
            playback: None,
            at: 0.0,
            clock: 0.0,
            events: Vec::with_capacity(8),
            entry_at: 0.0,
            phase: 0.0,
            active_state: None,
            duration: None,
            cadence: 0.0,
            blend_weights: Vec::with_capacity(
                layer
                    .states
                    .iter()
                    .filter_map(|state| match &state.source {
                        Source::Blend(tree) => Some(tree.leaves()),
                        _ => None,
                    })
                    .max()
                    .unwrap_or(0),
            ),
            previous: None,
            transition_age: 0.0,
            prior_span: None,
            blend_clip: None,
            cycle: 0.0,
            contacts: [false; 2],
            floor: [0.0; 2],
            clip_floor: None,
            strike: false,
            pose_speed: 0.0,
            playing: weight > 0.0,
            pose: rest.clone(),
            reference: rest.clone(),
            procedural: None,
            weight,
            from_weight: weight,
            goal_weight: weight,
            fade_age: 0.0,
            fade_duration: 0.0,
            last: rest.clone(),
            before: rest.clone(),
            scratch: rest.clone(),
            blend_scratch: (0..layer
                .states
                .iter()
                .filter_map(|state| match &state.source {
                    Source::Blend(tree) => Some(tree.depth()),
                    _ => None,
                })
                .max()
                .unwrap_or(0))
                .map(|_| BlendPose {
                    pose: rest.clone(),
                    reference: rest.clone(),
                })
                .collect(),
            inertia: Inertializer::new(model.skeleton.bone_count()),
            last_dt: 0.0,
            started: false,
            variant: 0,
            options: None,
            fidget: None,
            fidget_at: 0.0,
            next_fidget: 6.0,
            fidget_index: 0,
            seek: None,
            route: Vec::with_capacity(layer.states.len()),
            chain: Vec::with_capacity(layer.states.len()),
        }
    }

    /// The state the layer is on its way to.
    pub(crate) fn destination(&self) -> Option<usize> {
        self.route.first().copied()
    }

    /// Samples the clip at `seconds` on the next step instead of advancing the clock.
    pub(crate) fn seek(&mut self, seconds: f32) {
        self.seek = Some(seconds);
    }

    pub(crate) fn is_idle(&self, layer: &Layer) -> bool {
        // A hold keeps its pose without advancing, so it counts as idle for the
        // blend floors even though the layer stays playing.
        !self.playing
            || self.holds()
            || (self.options.is_none() && layer.states.get(self.state).is_some_and(|s| s.idle))
    }

    /// Whether the active command holds its clip at `start` instead of playing it.
    fn holds(&self) -> bool {
        self.options.is_some_and(|play| play.speed == 0.0)
    }

    pub(crate) fn settled(&self) -> bool {
        self.previous.is_none()
            && self.weight == self.goal_weight
            && (self.from_weight == self.goal_weight || self.fade_age >= self.fade_duration)
    }

    fn fade(&mut self, to: f32, duration: f32) {
        self.from_weight = self.weight;
        self.goal_weight = to;
        self.fade_age = 0.0;
        self.fade_duration = duration;
        if duration == 0.0 {
            self.weight = to;
        }
    }

    pub(crate) fn step(
        &mut self,
        step: LayerStep<'_>,
        events: &mut Vec<AnimEvent>,
        overlay: Option<(&mut dyn PoseHooks, &mut [Option<f32>])>,
        profiler: &mut AnimProfiler,
    ) {
        let LayerStep {
            model,
            layer,
            params,
            speed,
            feet,
            place_feet,
            dt,
            now,
            planted,
            idle,
            command,
            rig,
            index,
        } = step;
        let floor = |blend| blend_duration(blend, layer.additive && layer.flinch, idle);
        let command = match command {
            Some(Command::Travel(to)) => {
                if let Some(route) = layer.route(self.state, to) {
                    self.route.clear();
                    self.route.extend(route);
                }
                None
            }
            Some(_) => {
                self.route.clear();
                command
            }
            None => None,
        };
        let mut delta = Span::default();
        let seeking = self.seek.is_some();
        let mut changed = None;
        let mut sync = None;
        let mut start = None;
        let old_take = self.playback.and_then(|take| model.take(take.clip));
        let old_weight = self.weight;
        let old_active_state = self.active_state;
        let outgoing = self.playback;

        self.duration = None;
        self.cadence = 0.0;
        self.blend_weights.clear();

        match command {
            Some(Command::Play(id, mut play)) => {
                if let Some(take) = model.take(id) {
                    // A zero speed holds the clip at its start sample: the layer
                    // keeps sampling that pose and never advances or finishes.
                    // Negative and non-finite speeds play at 1x.
                    let hold = play.speed == 0.0;
                    play.speed = if hold || (play.speed.is_finite() && play.speed > 0.0) {
                        play.speed
                    } else {
                        1.0
                    };
                    play.start = play.start.max(0.0).min(take.clip.duration);
                    if !hold
                        && let Some((marker, time)) = play.align
                        && let Some(marker) = take.marker(marker)
                    {
                        let remaining = (time - now).max(0.0) as f32;
                        let rate = ((marker - play.start) / remaining.max(0.0001)).clamp(0.7, 1.5);
                        play.speed = rate;
                        play.start = (marker - rate * remaining).clamp(0.0, take.clip.duration);
                    }
                    let duration = floor(play.blend);
                    changed = Some(duration);
                    self.fade(1.0, duration);
                    self.playing = true;
                    self.playback = Some(Selection {
                        clip: id,
                        mirrored: false,
                    });
                    self.options = Some(play);
                    self.fidget = None;
                    self.elapsed = 0.0;
                    start = Some(play.start);
                }
            }
            Some(Command::Stop(seconds)) => {
                let duration = floor(seconds);
                if layer.states.is_empty() {
                    // A game may ask every frame: a fade to nothing goes on unless this one ends sooner.
                    let left = self.fade_duration - self.fade_age;
                    if self.goal_weight != 0.0 || duration < left {
                        self.fade(0.0, duration);
                    }
                } else {
                    self.fade(entered_weight(layer, layer.initial), duration);
                    self.options = None;
                    self.playing = true;
                    self.state = layer.initial;
                    self.variant = layer.states[self.state].lead(params, planted);
                    self.elapsed = 0.0;
                    changed = Some(duration);
                }
            }
            Some(Command::Preview(_) | Command::Travel(_)) | None => {}
        }

        if command.is_none()
            && !layer.states.is_empty()
            && !self.holds()
            && let Some(play) = self.options
            && !play.looped
            && old_take.is_some_and(|take| self.at >= take.clip.duration)
        {
            let duration = floor(play.blend);
            self.options = None;
            self.elapsed = 0.0;
            self.fidget = None;
            self.next_fidget = 6.0;
            self.fade(entered_weight(layer, self.state), duration);
            changed = Some(duration);
        }

        if dt > 0.0
            && matches!(command, None | Some(Command::Preview(_)))
            && self.options.is_none()
            && changed.is_none()
            && let Some(state) = layer.states.get(self.state)
        {
            // Wildcard interrupts take priority, including during a recovery.
            let applies =
                |tr: &&crate::graph::Transition| tr.to != self.state && tr.when.test(params);
            let transition = layer
                .transitions
                .iter()
                .filter(|tr| tr.from.is_none())
                .find(applies)
                .map(|tr| (tr.to, tr.blend, None))
                .or_else(|| {
                    if self.elapsed < state.min_seconds {
                        return None;
                    }
                    layer
                        .transitions
                        .iter()
                        .filter(|tr| tr.from == Some(self.state))
                        .find(applies)
                        .map(|tr| (tr.to, tr.blend, None))
                        .or_else(|| {
                            state.exits.iter().find_map(|exit| {
                                if !exit.when.as_ref().is_none_or(|when| when.test(params)) {
                                    return None;
                                }
                                let authored = old_take.filter(|_| self.procedural.is_none());
                                let ready = authored.map_or_else(
                                    || {
                                        let duration = match self.procedural {
                                            Some(Fallback::ProceduralStart) => 0.28,
                                            _ => 0.12,
                                        };
                                        (exit.legacy || !exit.uses_marker)
                                            && self.elapsed >= duration
                                    },
                                    |take| {
                                        if exit.uses_marker {
                                            let Some(marker) =
                                                exit.marker.and_then(|id| take.marker(id))
                                            else {
                                                return false;
                                            };
                                            if exit.legacy {
                                                return if state.reverse {
                                                    self.at <= marker
                                                } else {
                                                    self.at + 1e-6 >= marker
                                                };
                                            }
                                            return self.crossed(marker, take.clip.duration);
                                        }
                                        let boundary = if state.reverse {
                                            0.0
                                        } else {
                                            take.clip.duration
                                        };
                                        if self.prior_span.is_some_and(|(_, _, looped)| looped) {
                                            return !exit.legacy
                                                && self.crossed(boundary, take.clip.duration);
                                        }
                                        if state.reverse {
                                            self.at <= boundary
                                        } else {
                                            self.at + 1e-6 >= boundary
                                        }
                                    },
                                );
                                ready.then_some((
                                    exit.to,
                                    POSE_BLEND_FLOOR,
                                    exit.sync.map(|sync| (sync, exit.marker)),
                                ))
                            })
                        })
                });
            // Travel bypasses predicates only for a real outgoing edge. Holding
            // the current state between hops prevents automatic interruptions.
            let hop = match command {
                Some(Command::Preview(to)) => Some(to),
                _ => self.route.last().copied(),
            };
            let transition = if command.is_none()
                && hop.is_some()
                && !(self.settled() && self.elapsed >= state.min_seconds)
            {
                None
            } else if let Some(to) = hop {
                layer
                    .transitions
                    .iter()
                    .find(|tr| {
                        tr.to == to
                            && to != self.state
                            && tr.from.is_none_or(|from| from == self.state)
                    })
                    .map(|tr| (to, tr.blend, None))
                    .or_else(|| {
                        state
                            .exits
                            .iter()
                            .find(|e| e.to == to && to != self.state)
                            .map(|e| (to, POSE_BLEND_FLOOR, e.sync.map(|sync| (sync, e.marker))))
                    })
            } else {
                transition
            };
            if let Some((mut to, blend, destination_sync)) = transition {
                if hop.is_some() {
                    self.route.pop();
                } else if blend == 0.0 {
                    // Entering each state at most once per update bounds the chain.
                    self.chain.clear();
                    self.chain.push(self.state);
                    loop {
                        self.chain.push(to);
                        let applies = |tr: &&crate::graph::Transition| {
                            !self.chain.contains(&tr.to) && tr.when.test(params)
                        };
                        let edges = || layer.transitions.iter();
                        let Some(next) = edges()
                            .filter(|tr| tr.from.is_none())
                            .find(applies)
                            .or_else(|| {
                                edges()
                                    .filter(|tr| {
                                        tr.from == Some(to) && layer.states[to].min_seconds == 0.0
                                    })
                                    .find(applies)
                            })
                        else {
                            break;
                        };
                        // A blend needs the pose of the state we just cut to.
                        if next.blend != 0.0 {
                            break;
                        }
                        to = next.to;
                    }
                }
                let duration = if blend == 0.0 { 0.0 } else { floor(blend) };
                changed = Some(duration);
                if layer.states[to].is_empty() {
                    self.fade(0.0, duration);
                } else if self.goal_weight == 0.0 || duration == 0.0 {
                    self.fade(1.0, duration);
                    self.playing = true;
                }
                sync = destination_sync;
                self.state = to;
                self.variant = layer.states[self.state].lead(params, planted);
                self.elapsed = 0.0;
                self.next_fidget = 6.0;
                self.fidget = None;
            }
        }

        // An empty state stays current while its layer fades out and after: the layer keeps
        // the last pose it showed and its state clock, for `min_seconds`.
        let empty = self.options.is_none()
            && layer
                .states
                .get(self.state)
                .is_some_and(|state| state.is_empty());
        if self.goal_weight == 0.0 && self.fade_age >= self.fade_duration && !empty {
            self.playing = false;
            self.strike = false;
            self.playback = None;
            self.options = None;
            self.active_state = None;
            self.weight = 0.0;
            self.at = 0.0;
            self.phase = 0.0;
            self.duration = None;
            self.cadence = 0.0;
            self.pose_speed = 0.0;
            self.blend_weights.clear();
            self.previous = None;
            self.transition_age = 0.0;
            self.inertia.clear();
            return;
        }
        if self.fade_duration > 0.0 {
            let t = (self.fade_age / self.fade_duration).min(1.0);
            let t = t * t * t * (10.0 + t * (-15.0 + 6.0 * t));
            self.weight = self.from_weight + (self.goal_weight - self.from_weight) * t;
            self.fade_age += dt;
        }
        if empty {
            self.playing = false;
        }

        let state = if self.options.is_none() {
            layer.states.get(self.state)
        } else {
            None
        };
        self.active_state = state.map(|_| self.state);
        let mut blend = None;
        self.procedural = None;
        if let Some(state) = state {
            if !self.started {
                self.variant = state.lead(params, planted);
            }
            let (selection, tree) = state.select(self.variant, params);
            self.playback = selection;
            blend = tree;
            if self.playback.is_none() {
                self.procedural = state.fallback;
                self.playback = state.fallback_clip.map(|clip| Selection {
                    clip,
                    mirrored: false,
                });
            }
            if !state.fidgets.is_empty() {
                if self.fidget.is_none() && self.elapsed >= self.next_fidget {
                    let clip = state.fidgets[self.fidget_index % state.fidgets.len()];
                    self.fidget = Some(Selection {
                        clip,
                        mirrored: false,
                    });
                    self.fidget_index += 1;
                    self.fidget_at = self.elapsed;
                    changed = Some(floor(POSE_BLEND_FLOOR));
                } else if let Some(fidget) = self.fidget
                    && self.elapsed - self.fidget_at
                        >= model.take(fidget.clip).expect("bound fidget").clip.duration
                {
                    self.fidget = None;
                    self.next_fidget = self.elapsed + 6.0;
                    changed = Some(floor(POSE_BLEND_FLOOR));
                }
            }
            if let Some(fidget) = self.fidget {
                self.playback = Some(fidget);
                blend = None;
            }
        }

        let same_clip = self.playback == outgoing && self.blend_clip == blend.map(|(_, clip)| clip);
        self.blend_clip = blend.map(|(_, clip)| clip);
        let event_leaf = blend.and_then(|(tree, _)| {
            collect_blend_weights(tree, params, 1.0, &mut self.blend_weights)
        });
        self.prior_span = None;
        self.contacts = [false; 2];
        self.strike = false;
        self.pose_speed = 0.0;
        if let Some(selection) = self.playback {
            let take = model.take(selection.clip).expect("bound clip");
            let duration = take.clip.duration;
            let looped = self
                .options
                .map(|p| p.looped)
                .or_else(|| state.and_then(|s| s.looped))
                .unwrap_or(take.looped)
                && self.fidget.is_none()
                && duration > 0.0;
            let reverse = state.is_some_and(|s| s.reverse);
            let warp = state.is_some_and(|s| s.speed_warp) && take.speed > 0.05;
            let rate = self.options.map_or_else(
                || {
                    if warp {
                        let lateral = state
                            .and_then(|state| state.orient_warp)
                            .map_or(0.0, |(param, _)| params[param].to_radians().sin());
                        // Shorter lateral steps leave reach for planting across the body.
                        let stride = 1.0 - 0.25 * lateral * lateral;
                        (speed / (take.speed * stride)).clamp(0.8, 1.25)
                    } else {
                        state.map_or(1.0, |state| state.rate)
                    }
                },
                |p| p.speed,
            );
            let rate = if looped && let Some(hz) = state.and_then(|state| state.max_cycle_hz) {
                let scale = blend.map_or(1.0, |(_, clip)| clip.scale);
                rate.min(hz * duration / scale)
            } else {
                rate
            };
            let scale = blend.map_or(1.0, |(_, clip)| clip.scale);
            self.pose_speed = take.speed * rate;
            let direction = if reverse { -1.0 } else { 1.0 };
            let old = self.at;
            let end = if reverse { duration } else { 0.0 };
            let entered = changed.is_some() || !self.started;
            // Direction changes can reuse the same locomotion cycle. Preserve
            // its displayed phase across the graph transition, including a
            // change between a blend tree and a single clip.
            let continue_cycle = entered
                && old_active_state != self.active_state
                && sync.is_none()
                && looped
                && warp
                && self.playback == outgoing
                && old_active_state
                    .and_then(|index| layer.states.get(index))
                    .is_some_and(|state| state.speed_warp && state.looped.unwrap_or(take.looped));
            // Overflow holds time, but selection and sampling still finish.
            let mut advance = dt * rate * direction;
            if !advance.is_finite() || !(advance * scale).is_finite() {
                advance = 0.0;
            }
            let destination = if continue_cycle {
                let next = old + advance * scale;
                if next.is_finite() { next } else { old }
            } else if self.procedural == Some(Fallback::ProceduralStart) {
                matching_phase(take, feet, planted) * duration
            } else {
                match sync {
                    Some((Sync::Phase, _)) => {
                        let phase = old_take
                            .and_then(|take| take.phase)
                            .map(|phase| {
                                if outgoing.is_some_and(|s| s.mirrored) {
                                    (phase + 0.5).fract()
                                } else {
                                    phase
                                }
                            })
                            .unwrap_or_else(|| matching_phase(take, feet, planted));
                        phase * duration
                    }
                    Some((Sync::Marker, marker)) => {
                        marker.and_then(|id| take.marker(id)).unwrap_or(end)
                    }
                    None => end,
                }
            };
            if entered {
                self.entry_at = start.unwrap_or(destination);
            }
            self.duration = if blend.is_none() && !looped && rate > 0.0 {
                let distance = if direction < 0.0 {
                    self.entry_at
                } else {
                    duration - self.entry_at
                };
                Some(distance.max(0.0) / rate)
            } else {
                None
            };
            let extract = state.is_some_and(|s| s.root_motion);
            let mut previous_cycle = self.cycle;
            let mut span = None;
            let delta_seconds = if advance == 0.0 {
                0.0
            } else {
                step_seconds(dt) * f64::from(rate) * f64::from(direction)
            };
            let seek_clock = self.seek.take().map(|seconds| {
                let at = crate::pose::sample_time(seconds, duration, looped);
                if looped && seconds >= duration {
                    // Match the original command before f32 wrapping loses bits.
                    for &(time, _) in &take.events {
                        let lap = ((f64::from(seconds) - time) / take.seconds).round();
                        if (lap * take.seconds + time) as f32 == seconds {
                            return time.rem_euclid(take.seconds);
                        }
                    }
                }
                take.precise_time(at)
            });
            let mut raw_phase = None;
            let at = if let Some((tree, clip)) = blend {
                if entered {
                    self.cycle = if duration > 0.0 && (sync.is_some() || reverse || continue_cycle)
                    {
                        (take.precise_time(destination) / take.seconds - f64::from(clip.offset))
                            / f64::from(clip.scale)
                    } else {
                        0.0
                    };
                } else if duration > 0.0 {
                    let cycles = advance / duration;
                    if !cycles.is_finite()
                        || (same_clip && looped && !(old + advance * scale).is_finite())
                    {
                        advance = 0.0;
                    } else {
                        self.cycle += delta_seconds / take.seconds;
                    }
                }
                if duration > 0.0 {
                    if let Some(clock) = seek_clock {
                        self.cycle =
                            (clock / take.seconds - f64::from(clip.offset)) / f64::from(clip.scale);
                    }
                    if entered {
                        // The outgoing tree's clock may have a different scale and offset.
                        previous_cycle = self.cycle;
                        if continue_cycle {
                            previous_cycle -= delta_seconds / take.seconds;
                        }
                    }
                }
                advance *= clip.scale;
                self.pose_speed *= clip.scale;
                raw_phase = Some(if entered && duration > 0.0 {
                    f64::from(destination / duration)
                } else {
                    self.cycle * f64::from(clip.scale) + f64::from(clip.offset)
                });
                let phase = BlendSample::phase(self.cycle, clip, looped);
                let sample = BlendSample {
                    model,
                    params,
                    cycle: self.cycle,
                    extract_from: extract.then_some(previous_cycle),
                    looped: state.and_then(|s| s.looped),
                    additive: layer.additive,
                    mask: &layer.mask,
                };
                delta = sample.apply(
                    tree,
                    &mut self.pose,
                    &mut self.reference,
                    &mut self.blend_scratch,
                    profiler,
                );
                if !entered && same_clip && looped {
                    old + advance
                } else {
                    phase * duration
                }
            } else if let Some(start) = start {
                start
            } else if entered && !continue_cycle {
                destination
            } else {
                let from = if continue_cycle {
                    f64::from(old)
                } else if same_clip {
                    self.clock
                } else {
                    f64::from(previous_phase(old_take, old) * duration)
                };
                let next = if (from as f32 + advance).is_finite() {
                    from + delta_seconds
                } else {
                    from
                };
                span = Some((from, next));
                next as f32
            };
            self.prior_span = (!entered && same_clip).then_some((old, at, looped));
            // Seek repositions the clock without crossing intervening markers.
            let first_event = events.len();
            if let Some(clock) = seek_clock {
                self.prior_span = None;
                self.at = clock as f32;
                self.clock = clock;
            } else if let Some((_, clip)) = blend {
                self.at = BlendSample::phase(self.cycle, clip, looped) * duration;
                if let Some(leaf) = event_leaf
                    && let Some(source) = model.take(leaf.clip)
                    && !source.events.is_empty()
                {
                    // Both endpoints use the current leaf's clock, even on a
                    // change of dominance. Do not replay its low-weight span.
                    let wraps = state.and_then(|s| s.looped).unwrap_or(source.looped)
                        && source.seconds > 0.0;
                    let position = |cycle: f64| {
                        let phase = cycle * f64::from(leaf.scale) + f64::from(leaf.offset);
                        if source.seconds == 0.0 {
                            return 0.0;
                        }
                        let lap = if wraps { phase.floor() } else { 0.0 };
                        let local = phase - lap;
                        // The authored phase is f32. Match it against marker phases
                        // before converting to seconds, without changing pose time.
                        let index = source.events.partition_point(|(time, _)| {
                            ((time / source.seconds) as f32) < local as f32
                        });
                        if let Some(&(time, _)) = source.events.get(index)
                            && (time / source.seconds) as f32 == local as f32
                        {
                            return lap * source.seconds + time;
                        }
                        phase * source.seconds
                    };
                    if entered && !continue_cycle {
                        let at = sample_clock(position(self.cycle), source.seconds, wraps) as f32;
                        emit_entry(events, rig, index, source, at);
                    } else {
                        emit_events(
                            events,
                            rig,
                            index,
                            source,
                            position(previous_cycle),
                            position(self.cycle),
                            wraps,
                        );
                    }
                }
            } else if let Some((from, to)) = span {
                self.clock = sample_clock(to, take.seconds, looped);
                self.at = self.clock as f32;
                emit_events(events, rig, index, take, from, to, looped);
            } else {
                self.at = crate::pose::sample_time(at, duration, looped);
                self.clock = take.precise_time(self.at);
                emit_entry(events, rig, index, take, self.at);
            }
            self.events.extend_from_slice(&events[first_event..]);
            self.phase = previous_phase(Some(take), self.at);
            let at_end = if direction < 0.0 {
                self.at <= 0.0
            } else {
                self.at >= duration
            };
            let playable = raw_phase.is_none_or(|phase| (0.0..=1.0).contains(&phase));
            self.cadence = if duration > 0.0 && (looped || (playable && !at_end)) {
                rate * scale * direction / duration
            } else {
                0.0
            };
            if !looped
                && at_end
                && !entered
                && !self.holds()
                && self.goal_weight == 1.0
                && self.procedural.is_none()
                && (layer.states.is_empty()
                    || state.is_some_and(|s| {
                        s.exits.is_empty()
                            && !s.hold_last
                            && !s.idle
                            && !layer.transitions.iter().any(|tr| {
                                tr.to != self.state && tr.from.is_none_or(|from| from == self.state)
                            })
                    }))
            {
                self.fade(0.0, floor(self.options.map_or(0.1, |p| p.blend)));
            }

            if blend.is_none() {
                let mut overridden = false;
                let mut times: &[Option<f32>] = &[];
                if let Some((hooks, reserved)) = overlay {
                    amper_client_core::heap_scope!(
                        Game,
                        hooks.sample_overlay(&mut OverlaySample {
                            rig,
                            layer: index,
                            clip: selection.clip,
                            seconds: self.at,
                            looped,
                            mirrored: selection.mirrored,
                            model,
                            take,
                            times: &mut *reserved,
                            cleared: false,
                            overridden: &mut overridden,
                        })
                    );
                    if overridden {
                        times = reserved;
                    }
                }
                let unwrapped = at;
                let at = self.at.clamp(0.0, duration);
                let start = profiler.start();
                if selection.mirrored {
                    if overridden {
                        model.sample_mirrored_at_times(
                            take,
                            at,
                            times,
                            &mut self.scratch,
                            &mut self.pose,
                        );
                    } else {
                        model
                            .skeleton
                            .sample(&take.clip, at, false, &mut self.scratch);
                        model.reflect(&self.scratch, &mut self.pose);
                    }
                } else {
                    // `times` is empty unless a hook gave some.
                    model.skeleton.sample_at_times(
                        &take.clip,
                        at,
                        times,
                        &layer.mask,
                        &mut self.pose,
                    );
                }
                if layer.additive {
                    if selection.mirrored {
                        model.reflect(&take.reference, &mut self.reference);
                    } else {
                        self.reference.copy_from(&take.reference);
                    }
                }
                if extract {
                    if !entered || continue_cycle {
                        delta = Span::extract(
                            take,
                            model.skeleton.rest.rotations[0],
                            old,
                            unwrapped,
                            looped,
                        );
                    }
                    if selection.mirrored {
                        for d in [&mut delta.raw, &mut delta.local] {
                            d.translation.x *= -1.;
                            d.yaw *= -1.;
                        }
                    }
                    RootMotion::strip(&mut self.pose, &model.skeleton.rest);
                    if layer.additive {
                        RootMotion::strip(&mut self.reference, &model.skeleton.rest);
                    }
                }
                AnimProfiler::record(&mut profiler.stats.sample_ms, start);
            }
            self.floor = match self.clip_floor {
                Some((clip, floor)) if clip == take.id => floor,
                _ => {
                    let floor = take.floor(&model.skeleton, feet);
                    self.clip_floor = Some((take.id, floor));
                    floor
                }
            };
            if state.is_none_or(|s| s.contacts) {
                self.contacts = [0, 1].map(|side| contains(take.contacts(feet, side), self.at));
            }
            if selection.mirrored {
                self.contacts.swap(0, 1);
                self.floor.swap(0, 1);
            }
            self.strike = take
                .strike
                .is_some_and(|[begin, end]| (begin..=end).contains(&self.at));
        } else {
            self.at = 0.0;
            self.phase = 0.0;
            // An empty state holds the last pose the layer showed while it fades out.
            if !empty {
                self.pose.copy_from(&model.skeleton.rest);
            }
        }
        self.motion.update(delta, changed, dt, seeking);
        if self.procedural == Some(Fallback::ProceduralDash)
            && let Some(feet) = feet
        {
            feet.dash_pose(&mut self.pose, self.variant);
            self.contacts = [false; 2];
        }
        let blending = profiler.start();
        if layer.additive && !empty {
            if self.playback.is_some() {
                self.pose.relative_to(&self.reference, &layer.mask);
            } else {
                self.pose.translations.fill(glam::Vec3::ZERO);
                self.pose.rotations.fill(glam::Quat::IDENTITY);
            }
        }
        // Entering an empty state fades the layer instead; its held pose needs no correction.
        let began = changed.is_some() && self.started && old_weight > 0.0 && !empty;
        if empty {
            self.inertia.clear();
        }
        if began {
            let duration = changed.expect("changed blend duration");
            self.inertia
                .begin(&self.before, &self.last, &self.pose, self.last_dt, duration);
            self.previous = (old_active_state != self.active_state)
                .then_some(old_active_state)
                .flatten();
            self.transition_age = 0.0;
        } else if old_active_state != self.active_state {
            self.previous = None;
            self.transition_age = 0.0;
        }
        let inertia_age = self.inertia.age();
        let inertia_settling = self.inertia.settling();
        self.inertia.apply(&mut self.pose, dt);
        if place_feet && self.previous.is_some() && inertia_settling && dt > 0.0 {
            // Fast clip transitions can add inertial correction and incoming
            // joint motion in the same direction. Limit the combined angular
            // velocity while the locomotion blend settles.
            let limit = 22.0 * dt;
            for (rotation, &previous) in self.pose.rotations.iter_mut().zip(&self.last.rotations) {
                let delta = crate::pose::rotation_delta(previous, *rotation);
                if delta.length_squared() > limit * limit {
                    *rotation = (glam::Quat::from_scaled_axis(delta.clamp_length_max(limit))
                        * previous)
                        .normalize();
                }
            }
        }
        if self.previous.is_some() {
            if inertia_settling {
                self.transition_age = inertia_age;
            } else {
                self.previous = None;
                self.transition_age = 0.0;
            }
        }
        AnimProfiler::record(&mut profiler.stats.blend_ms, blending);
        if dt > 0.0 || !self.started {
            std::mem::swap(&mut self.before, &mut self.last);
            self.last.copy_from(&self.pose);
            self.last_dt = dt;
        }
        self.elapsed += dt;
        self.started = true;
    }

    fn crossed(&self, marker: f32, duration: f32) -> bool {
        let Some((from, to, looped)) = self.prior_span else {
            return (self.at - marker).abs() < 1e-6;
        };
        if !looped {
            return (from < marker && marker <= to) || (to <= marker && marker < from);
        }
        let distance = (to - from).abs();
        let offset = ((marker - from) * (to - from).signum()).rem_euclid(duration);
        if offset == 0.0 {
            distance >= duration
        } else {
            distance >= offset
        }
    }

    pub(crate) fn fallback(&self) -> Option<Fallback> {
        self.procedural
    }
}

fn collect_blend_weights(
    node: &BlendNode,
    params: &[f32],
    weight: f32,
    out: &mut Vec<(ClipId, f32)>,
) -> Option<BlendClip> {
    if weight <= 0.0 {
        return None;
    }
    match node {
        BlendNode::Clip(clip) => {
            out.push((clip.clip, weight));
            (weight >= 0.5).then_some(*clip)
        }
        BlendNode::Blend { param, points } => {
            let (left, right, mix) = blend_span(points, params[*param]);
            let first = collect_blend_weights(left, params, weight * (1.0 - mix), out);
            // At an exact tie choose the right leaf, as pose dominance does.
            collect_blend_weights(right, params, weight * mix, out).or(first)
        }
    }
}

impl Layer {
    /// The fewest transitions and exits from one state to another, the first state to enter
    /// last. Edges found first in the graph win a tie.
    pub(crate) fn route(&self, from: usize, to: usize) -> Option<Vec<usize>> {
        let mut parent = vec![None; self.states.len()];
        *parent.get_mut(from)? = Some(from);
        let mut queue = std::collections::VecDeque::from([from]);
        while let Some(at) = queue.pop_front() {
            if at == to {
                let mut route = Vec::new();
                let mut state = to;
                while state != from {
                    route.push(state);
                    state = parent[state]?;
                }
                return Some(route);
            }
            let edges = self
                .transitions
                .iter()
                .filter(|tr| tr.from.is_none_or(|from| from == at))
                .map(|tr| tr.to)
                .chain(self.states[at].exits.iter().map(|exit| exit.to));
            for next in edges {
                if parent[next].is_none() {
                    parent[next] = Some(at);
                    queue.push_back(next);
                }
            }
        }
        None
    }
}

/// The weight a layer fades to when it enters `state`: none for an empty state.
fn entered_weight(layer: &Layer, state: usize) -> f32 {
    if layer.states[state].is_empty() {
        0.0
    } else {
        1.0
    }
}

impl State {
    /// An empty state plays nothing; its layer fades out while it is current.
    pub(crate) fn is_empty(&self) -> bool {
        matches!(self.source, Source::Empty)
    }

    fn lead(&self, params: &[f32], planted: usize) -> usize {
        self.pick_param
            .map_or(planted, |param| usize::from(params[param] != 0.0))
    }

    fn select(
        &self,
        side: usize,
        params: &[f32],
    ) -> (Option<Selection>, Option<(&BlendNode, BlendClip)>) {
        let (clip, mirrored, blend) = match &self.source {
            Source::Single(clip) => (*clip, false, None),
            Source::Variants(variants) => match variants[side] {
                Some(clip) => (Some(clip), false, None),
                None => (variants[1 - side], true, None),
            },
            Source::Blend(tree) => {
                let clip = tree.dominant(params);
                (Some(clip.clip), false, Some((tree, clip)))
            }
            Source::Empty => (None, false, None),
        };
        (clip.map(|clip| Selection { clip, mirrored }), blend)
    }
}

struct BlendSample<'a> {
    model: &'a Model,
    params: &'a [f32],
    cycle: f64,
    extract_from: Option<f64>,
    looped: Option<bool>,
    additive: bool,
    mask: &'a [f32],
}

impl BlendSample<'_> {
    fn phase(cycle: f64, clip: BlendClip, looped: bool) -> f32 {
        let phase = cycle * f64::from(clip.scale) + f64::from(clip.offset);
        if looped {
            phase.rem_euclid(1.0) as f32
        } else {
            phase.clamp(0.0, 1.0) as f32
        }
    }

    fn apply(
        &self,
        tree: &BlendNode,
        pose: &mut Pose,
        reference: &mut Pose,
        scratch: &mut [BlendPose],
        profiler: &mut AnimProfiler,
    ) -> Span {
        match tree {
            BlendNode::Clip(clip) => {
                let take = self.model.take(clip.clip).expect("bound blend clip");
                let phase = Self::phase(self.cycle, *clip, self.looped.unwrap_or(take.looped));
                let start = profiler.start();
                self.model.skeleton.sample_at_times(
                    &take.clip,
                    crate::pose::sample_time(phase * take.clip.duration, take.clip.duration, false),
                    &[],
                    self.mask,
                    pose,
                );
                if self.additive {
                    reference.copy_from(&take.reference);
                }
                AnimProfiler::record(&mut profiler.stats.sample_ms, start);
                if let Some(from) = self.extract_from {
                    let rest = &self.model.skeleton.rest;
                    RootMotion::strip(pose, rest);
                    if self.additive {
                        RootMotion::strip(reference, rest);
                    }
                    let loops = self.looped.unwrap_or(take.looped);
                    let start = Self::phase(from, *clip, loops) * take.clip.duration;
                    let end = if loops {
                        start
                            + ((self.cycle - from) * f64::from(clip.scale)) as f32
                                * take.clip.duration
                    } else {
                        phase * take.clip.duration
                    };
                    Span::extract(take, rest.rotations[0], start, end, loops)
                } else {
                    Span::default()
                }
            }
            BlendNode::Blend { param, points } => {
                let (left, right, mix) = blend_span(points, self.params[*param]);
                let (branch, tail) = scratch.split_first_mut().expect("allocated blend depth");
                let mut motion = self.apply(left, pose, reference, tail, profiler);
                if mix > 0.0 {
                    let other = self.apply(
                        right,
                        &mut branch.pose,
                        &mut branch.reference,
                        tail,
                        profiler,
                    );
                    let start = profiler.start();
                    motion = motion.mix(other, mix);
                    pose.mix(&branch.pose, mix, self.mask);
                    if self.additive {
                        reference.mix(&branch.reference, mix, self.mask);
                    }
                    AnimProfiler::record(&mut profiler.stats.blend_ms, start);
                }
                motion
            }
        }
    }
}

fn previous_phase(take: Option<&Take>, at: f32) -> f32 {
    take.filter(|t| t.clip.duration > 0.0)
        .map_or(0.0, |t| at / t.clip.duration)
}

fn matching_phase(take: &Take, feet: Option<&crate::feet::Feet>, side: usize) -> f32 {
    take.contacts(feet, side)
        .first()
        .filter(|_| take.clip.duration > 0.0)
        .map_or(0.0, |&[first, last]| {
            (first * 0.75 + last * 0.25) / take.clip.duration
        })
}

// Recover a fixed tick interval before accumulation, including rates such as 60 Hz
// whose reciprocal rounds up in f32.
fn step_seconds(dt: f32) -> f64 {
    let hz = dt.recip().round();
    if hz.is_finite() && hz.recip() == dt {
        f64::from(hz).recip()
    } else {
        f64::from(dt)
    }
}

fn sample_clock(seconds: f64, duration: f64, looped: bool) -> f64 {
    if looped {
        let at = seconds.rem_euclid(duration);
        if at.min(duration - at) <= duration * 1e-12 {
            0.0
        } else {
            at
        }
    } else {
        seconds.clamp(0.0, duration)
    }
}

fn emit_entry(events: &mut Vec<AnimEvent>, rig: RigId, layer: LayerId, take: &Take, at: f32) {
    for &(time, name) in &take.events {
        if time as f32 == at {
            events.push(AnimEvent::Marker { rig, layer, name });
        }
    }
}

fn emit_events(
    events: &mut Vec<AnimEvent>,
    rig: RigId,
    layer: LayerId,
    take: &Take,
    from: f64,
    to: f64,
    looped: bool,
) {
    if take.events.is_empty() || from == to || !from.is_finite() || !to.is_finite() {
        return;
    }
    let duration = take.seconds;
    let backwards = to < from;
    // Count cycles with integers. Repeatedly adding a rounded duration drifts.
    let cycle = |t: f64| {
        if looped {
            (t / duration).floor() as i64
        } else {
            0
        }
    };
    let low = cycle(from.min(to)).saturating_sub(i64::from(looped));
    let high = cycle(from.max(to)).saturating_add(i64::from(looped));
    let Some(count) = high.checked_sub(low).and_then(|n| u32::try_from(n).ok()) else {
        return;
    };
    for n in 0..=count {
        let lap = if backwards {
            high - i64::from(n)
        } else {
            low + i64::from(n)
        };
        for i in 0..take.events.len() {
            let index = if backwards {
                take.events.len() - 1 - i
            } else {
                i
            };
            let (time, name) = take.events[index];
            let time = time + lap as f64 * duration;
            let reached = |at: f64| {
                let tolerance = 1e-12 * time.abs().max(at.abs()).max(duration.min(1.0));
                if backwards {
                    at <= time + tolerance
                } else {
                    at >= time - tolerance
                }
            };
            if !reached(from) && reached(to) {
                events.push(AnimEvent::Marker { rig, layer, name });
            }
        }
    }
}
