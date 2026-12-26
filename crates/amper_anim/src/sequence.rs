//! Cinematic clips in integer ticks. Bind the returned frame to scene and mixer IDs.
use amper_assets::tracks::{Target, ValueTrack};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

/// Children inherit the root tick rate. Intervals are half open.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Sequence {
    /// Nonzero number of ticks per second, shared with all nested sequences.
    pub fps: u16,
    /// Length in ticks. The final visible tick is one less than this value.
    pub duration: u32,
    /// Rows of clips whose starts and ends both increase strictly. Only compatible
    /// neighbours may crossfade, with at most two clips overlapping per row.
    pub tracks: Vec<Vec<Clip>>,
}
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
/// One half-open interval on a sequence track, optionally trimmed at its source.
pub struct Clip {
    /// First visible tick on the containing timeline.
    pub start: u32,
    /// Nonzero number of ticks visible on the containing timeline.
    pub length: u32,
    #[serde(default)]
    /// Number of source ticks skipped before playback begins.
    pub offset: u32,
    /// Content sampled over the interval, or an event or signal fired once at the start.
    pub content: Content,
}
/// Camera samples are orbit target xyz, distance, yaw and pitch (radians).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub enum Content {
    /// Interpolates the orbit camera over the source interval.
    Camera {
        /// Starting target, positive distance and angles in radians.
        from: [f32; 6],
        /// Ending target, positive distance and angles in radians.
        to: [f32; 6],
        /// Nonzero tick count from the first pose to the last.
        span: u32,
    },
    /// Samples a named animation on an entity.
    Animation {
        /// Entity whose rig receives the pose.
        entity: String,
        /// Name of the animation on the rig's model.
        clip: String,
    },
    /// Samples a property at the local clip time.
    Property(
        /// Target and keyed values for its channels.
        ValueTrack,
    ),
    /// Plays a sound for the visible part of the clip.
    Audio(
        /// Sound asset identifier.
        String,
    ),
    /// Emits an event at the clip start tick. Seeking skips the event.
    Event(
        /// Event name delivered through [`Frame::cues`].
        String,
    ),
    /// Dispatches a signal at the clip start tick. Seeking skips the signal.
    Signal(
        /// Signal name delivered through [`Frame::cues`].
        String,
    ),
    /// Shows the caption when this clip and each enclosing clip have a weight of at least 0.5.
    Subtitle(
        /// Caption text.
        String,
    ),
    /// Overrides the entity’s active state when this clip and each enclosing clip have a weight of
    /// at least 0.5. The last qualifying override for the entity wins.
    Activation(
        /// Target entity identifier.
        String,
        /// Whether to activate the entity.
        bool,
    ),
    /// Evaluates a trimmed child timeline at the parent's tick rate.
    Nested(
        /// Child sequence covering the full source interval.
        Sequence,
    ),
}
#[derive(Default, Debug)]
/// State sampled at one tick, plus any triggers collected by [`Player::advance`].
pub struct Frame<'a> {
    /// Orbit pose at this tick, if a camera clip is active.
    pub camera: Option<[f32; 6]>,
    /// Sampled channel values keyed by property target.
    pub properties: BTreeMap<&'a Target, Vec<f64>>,
    /// Activation overrides keyed by entity name.
    pub active: BTreeMap<&'a str, bool>,
    /// Caption text visible at the sampled tick.
    pub subtitles: Vec<&'a str>,
    /// Active media with local times and blend weights.
    pub media: Vec<Media<'a>>,
    /// Audio starts crossed since the previous advance, including short sounds.
    pub sounds: Vec<SoundStart<'a>>,
    /// Events and signals paired with their trigger ticks on the root timeline.
    pub cues: Vec<(u32, &'a Content)>,
}
#[derive(Debug)]
/// An audio clip to start during playback or resume after a seek.
pub struct SoundStart<'a> {
    /// Root tick for starting or resuming the sound, even at zero fade weight.
    pub tick: u32,
    /// Audio segment that supplies the sound asset.
    pub clip: &'a Clip,
    /// Source tick at the first visible instant, including enclosing trims.
    pub offset: u32,
    /// Playback ticks remaining before the clip or an enclosing clip ends.
    pub duration: u32,
    /// Visible overlap on the sound's own row. Use dissolves for playback.
    pub fade_in: u32,
    /// Visible ticks of overlap with the next clip after trimming or seeking. Use `dissolves` for playback.
    pub fade_out: u32,
    /// All contributing overlaps, including the sound's own row.
    pub dissolves: Vec<Dissolve>,
}
/// An enclosing dissolve that fades a nested sound in or out.
#[derive(Debug)]
pub struct Dissolve {
    /// Signed ticks relative to the visible sound start.
    pub start: i64,
    /// Dissolve length in ticks.
    pub length: u32,
    /// True when the sound's clip fades in, false when it fades out.
    pub incoming: bool,
}
#[derive(Debug)]
/// A media clip sampled at its local time with its share of the blend.
pub struct Media<'a> {
    /// Original animation or audio content.
    pub content: &'a Content,
    /// Source tick including the trim offset.
    pub tick: u32,
    /// Contribution to the sample, from zero to one.
    pub weight: f32,
}
impl Media<'_> {
    /// Bind an animation to a resolved rig layer. The sequence owns its clock.
    pub fn pose(
        &self,
        rig: &mut crate::RigMut<'_>,
        layer: crate::LayerId,
        id: crate::ClipId,
        fps: u16,
    ) {
        if matches!(self.content, Content::Animation { .. }) && fps > 0 {
            rig.play(
                layer,
                id,
                &crate::Play {
                    start: self.tick as f32 / f32::from(fps),
                    speed: 0.,
                    align: None,
                    blend: 0.,
                    looped: false,
                },
            );
        }
    }
}
impl Clip {
    /// Rebase a trimmed shot to its visible interval before editing one end.
    pub fn set_endpoint(&mut self, first: bool, view: [f32; 6]) {
        if let Content::Camera { from, to, span } = &mut self.content {
            let at = |t: u32| blend(*from, *to, (t as f32 / (*span).max(1) as f32).min(1.));
            let (a, b) = (
                at(self.offset),
                at(self.offset.saturating_add(self.length.saturating_sub(1))),
            );
            *from = if first || self.length == 1 { view } else { a };
            *to = if first { b } else { view };
            *span = self.length.saturating_sub(1).max(1);
            self.offset = 0;
        }
    }
    /// Exclusive end tick, saturating at `u32::MAX` on overflow.
    pub fn end(&self) -> u32 {
        self.start.saturating_add(self.length)
    }
}
impl Content {
    fn compatible(&self, other: &Self) -> bool {
        match (self, other) {
            (Self::Property(a), Self::Property(b)) => {
                a.target == b.target
                    && a.keys.first().map(|k| k.values.len())
                        == b.keys.first().map(|k| k.values.len())
            }
            (Self::Animation { entity: a, .. }, Self::Animation { entity: b, .. })
            | (Self::Activation(a, _), Self::Activation(b, _)) => a == b,
            _ => std::mem::discriminant(self) == std::mem::discriminant(other),
        }
    }
}
fn blend(a: [f32; 6], b: [f32; 6], w: f32) -> [f32; 6] {
    std::array::from_fn(|i| {
        let mut d = b[i] - a[i];
        if i >= 4 && d.abs() > std::f32::consts::PI {
            d = (d + std::f32::consts::PI).rem_euclid(std::f32::consts::TAU) - std::f32::consts::PI
        }
        a[i] + d * w
    })
}
impl<'a> Frame<'a> {
    fn child(&mut self, child: Self, w: f32) {
        if w <= 0. {
            // An incoming sound is already playing at the silent edge of a dissolve.
            // Keep its clock running without applying any of the child's poses.
            self.media
                .extend(child.media.into_iter().filter_map(|mut m| {
                    if matches!(m.content, Content::Audio(_)) {
                        m.weight = 0.;
                        Some(m)
                    } else {
                        None
                    }
                }));
            return;
        }
        if let Some(p) = child.camera {
            self.camera = Some(self.camera.map_or(p, |old| blend(old, p, w)))
        }
        for (target, values) in child.properties {
            if let Some(old) = self.properties.get_mut(target) {
                for (a, b) in old.iter_mut().zip(values) {
                    *a += (b - *a) * f64::from(w)
                }
            } else {
                self.properties.insert(target, values);
            }
        }
        if w >= 0.5 {
            self.active.extend(child.active);
            self.subtitles.extend(child.subtitles)
        }
        self.media.extend(child.media.into_iter().map(|mut m| {
            m.weight *= w;
            m
        }));
    }
}
impl Sequence {
    /// Checks this timeline and its children before playback.
    ///
    /// # Errors
    /// Rejects invalid timing, incompatible overlaps, mismatched child rates or invalid camera or key data.
    pub fn validate(&self) -> Result<(), &'static str> {
        if self.fps == 0 || self.duration == 0 {
            return Err("Empty sequence");
        }
        for row in &self.tracks {
            if row.windows(2).any(|pair| pair[0].start >= pair[1].start) {
                return Err("Order clips by increasing start time");
            }
            if row
                .windows(2)
                .any(|p| p[0].end() > p[1].start && !p[0].content.compatible(&p[1].content))
            {
                return Err("Incompatible overlap");
            }
            let mut ends = [0, 0];
            for c in row {
                if c.length == 0
                    || c.end() > self.duration
                    || c.start.checked_add(c.length).is_none()
                    || c.offset.checked_add(c.length).is_none()
                {
                    return Err("Clip outside timeline");
                }
                if c.start < ends[0] || c.end() <= ends[1] {
                    return Err("Use ordered pairwise crossfades");
                }
                ends = [ends[1], c.end()];
                match &c.content {
                    Content::Nested(s) => {
                        s.validate()?;
                        if s.fps != self.fps {
                            return Err("Child frame rate differs");
                        }
                        if c.offset + c.length > s.duration {
                            return Err("Child too short");
                        }
                    }
                    Content::Property(t) => {
                        let n = t.keys.first().ok_or("No keys")?.values.len();
                        if !(1..=4).contains(&n)
                            || t.keys.windows(2).any(|w| w[0].frame >= w[1].frame)
                            || t.keys.iter().any(|k| {
                                k.values.len() != n
                                    || !k.frame.is_finite()
                                    || k.frame < 0.
                                    || !(0.01..=100.).contains(&k.ease.abs())
                                    || (!k.handles.is_empty() && k.handles.len() != n)
                                    || k.handles
                                        .iter()
                                        .flatten()
                                        .any(|[x, y]| !(0.0..=1.0).contains(x) || !y.is_finite())
                                    || k.values.iter().any(|v| !v.is_finite())
                            })
                        {
                            return Err("Invalid property channels");
                        }
                    }
                    Content::Camera { span, from, to }
                        if !from.iter().chain(to).all(|v| v.is_finite())
                            || *span == 0
                            || from[3] <= 0.
                            || to[3] <= 0. =>
                    {
                        return Err("Invalid shot");
                    }
                    _ => {}
                }
            }
        }
        Ok(())
    }
    /// Stateless seek never fires one-shot cues.
    pub fn sample(&self, tick: u32) -> Frame<'_> {
        let mut f = Frame::default();
        self.pose(tick, &mut f);
        f
    }
    fn pose<'a>(&'a self, t: u32, f: &mut Frame<'a>) {
        for row in &self.tracks {
            let i = row.partition_point(|c| c.start <= t);
            for j in i.saturating_sub(2)..i {
                let c = &row[j];
                if t >= c.end() {
                    continue;
                }
                let local = c.offset.saturating_add(t - c.start);
                let fade = |a: &Clip, b: &Clip| (t - b.start) as f32 / (a.end() - b.start) as f32;
                let w = if j + 1 < i {
                    1. - fade(c, &row[j + 1])
                } else if j > 0 && row[j - 1].end() > t {
                    fade(&row[j - 1], c)
                } else {
                    1.
                };
                match &c.content {
                    Content::Camera { from, to, span } => {
                        let u = local as f32 / (*span).max(1) as f32;
                        let shot = blend(*from, *to, u.min(1.));
                        f.camera = Some(f.camera.map_or(shot, |old| blend(old, shot, w)));
                    }
                    Content::Property(track) => {
                        let Some(key) = track.keys.first() else {
                            continue;
                        };
                        let values = f.properties.entry(&track.target).or_default();
                        for k in 0..key.values.len() {
                            if let Some(v) = track.sample(local as f32, k) {
                                if let Some(old) = values.get_mut(k) {
                                    *old += (v - *old) * f64::from(w)
                                } else {
                                    values.push(v)
                                }
                            }
                        }
                    }
                    Content::Activation(id, on) if w >= 0.5 => {
                        f.active.insert(id, *on);
                    }
                    Content::Subtitle(s) if w >= 0.5 => f.subtitles.push(s),
                    Content::Animation { .. } | Content::Audio(_) => f.media.push(Media {
                        content: &c.content,
                        tick: local,
                        weight: w,
                    }),
                    Content::Nested(s) => f.child(s.sample(local), w),
                    _ => {}
                }
            }
        }
    }
    /// Resume sounds already present at a seek position without replaying events.
    pub fn sounds_at(&self, tick: u32) -> Vec<SoundStart<'_>> {
        let mut frame = Frame::default();
        if tick < self.duration {
            self.collect(tick, tick + 1, tick..self.duration, 0, &mut frame);
        }
        frame.sounds
    }

    fn collect<'a>(
        &'a self,
        lo: u32,
        hi: u32,
        visible: std::ops::Range<u32>,
        origin: i64,
        f: &mut Frame<'a>,
    ) {
        for row in &self.tracks {
            let first = row.partition_point(|c| c.end() <= lo);
            let end = row.partition_point(|c| c.start < hi);
            for i in first..end {
                let c = &row[i];
                let a = lo.max(c.start);
                let b = hi.min(c.end());
                if a >= b {
                    continue;
                }
                let start = visible.start.max(c.start);
                let end = visible.end.min(c.end());
                let local = |tick| c.offset + (tick - c.start);
                let before = f.sounds.len();
                match &c.content {
                    Content::Nested(s) => s.collect(
                        local(a),
                        local(b),
                        local(start)..local(end),
                        origin + i64::from(c.start) - i64::from(c.offset),
                        f,
                    ),
                    Content::Audio(_) if a == start => f.sounds.push(SoundStart {
                        tick: (origin + i64::from(a)) as u32,
                        clip: c,
                        offset: local(a),
                        duration: end - a,
                        fade_in: if i == 0 {
                            0
                        } else {
                            row[i - 1].end().min(end).saturating_sub(start)
                        },
                        fade_out: row
                            .get(i + 1)
                            .map_or(0, |next| end.saturating_sub(next.start.max(start))),
                        dissolves: Vec::new(),
                    }),
                    Content::Signal(_) | Content::Event(_) if a == c.start => {
                        f.cues.push(((origin + i64::from(a)) as u32, &c.content))
                    }
                    _ => {}
                }
                // Keep the original slope even when only part of a dissolve is audible.
                for sound in &mut f.sounds[before..] {
                    let mut add = |from: u32, to: u32, incoming| {
                        let start = origin + i64::from(from) - i64::from(sound.tick);
                        let length = to.saturating_sub(from);
                        if length > 0
                            && start < i64::from(sound.duration)
                            && start + i64::from(length) > 0
                        {
                            sound.dissolves.push(Dissolve {
                                start,
                                length,
                                incoming,
                            });
                        }
                    };
                    if i > 0 {
                        add(c.start, row[i - 1].end(), true);
                    }
                    if let Some(next) = row.get(i + 1) {
                        add(next.start, c.end(), false);
                    }
                }
            }
        }
    }
}
#[derive(Default)]
/// Playback clock that starts paused at tick zero.
pub struct Player {
    tick: u32,
    playing: bool,
    first: bool,
}
impl Player {
    /// Current timeline position in ticks, which reaches the exclusive end at completion.
    pub fn tick(&self) -> u32 {
        self.tick
    }
    /// Whether [`Self::advance`] moves the clock and collects triggers.
    pub fn playing(&self) -> bool {
        self.playing
    }
    /// Starts or resumes playback at the current tick.
    pub fn play(&mut self) {
        self.playing = true
    }
    /// Freezes the clock without changing its position.
    pub fn pause(&mut self) {
        self.playing = false
    }
    /// Moves to an unclamped tick without firing cues at or before the destination.
    pub fn seek(&mut self, t: u32) {
        self.tick = t;
        self.first = true
    }
    /// Skip holds the last visible pose and suppresses intervening cues.
    pub fn skip<'a>(&mut self, s: &'a Sequence) -> Frame<'a> {
        self.pause();
        self.seek(s.duration);
        s.sample(s.duration.saturating_sub(1))
    }
    /// Samples the current frame, advancing by `ticks` and collecting crossed triggers only while playing.
    /// Playback pauses at the end and holds the last visible frame.
    pub fn advance<'a>(&mut self, s: &'a Sequence, ticks: u32) -> Frame<'a> {
        let lo = self.tick.saturating_add(u32::from(self.first));
        if self.playing {
            self.tick = self.tick.saturating_add(ticks).min(s.duration)
        }
        let mut f = s.sample(self.tick.min(s.duration.saturating_sub(1)));
        if self.playing {
            if lo < self.tick.saturating_add(1) {
                s.collect(lo, self.tick.saturating_add(1), 0..s.duration, 0, &mut f);
            }
            f.sounds.sort_by_key(|c| c.tick);
            f.cues.sort_by_key(|c| c.0);
            self.first = true;
            if self.tick >= s.duration {
                self.pause()
            }
        }
        f
    }
}

/// Reusable local-space mixer for one animated entity. Apply in a pose hook
/// so arbitrary seeks do not inherit a state machine's transitions.
#[derive(Default)]
pub struct SequencePose {
    pair: Option<(crate::Pose, crate::Pose)>,
    ready: bool,
}
impl SequencePose {
    /// Mixes non-looping clips given as `(name, seconds, weight)` with positive finite weights.
    /// Yields false if the model is missing or no known clip has usable time and weight.
    pub fn sample<'a>(
        &mut self,
        anim: &crate::Anim,
        model: amper_assets::ModelId,
        clips: impl IntoIterator<Item = (&'a str, f32, f32)>,
    ) -> bool {
        self.ready = false;
        let Some(entry) = anim.models.get(&model) else {
            return false;
        };
        let skeleton = &entry.data.skeleton;
        if self
            .pair
            .as_ref()
            .is_none_or(|(p, _)| p.translations.len() != skeleton.bone_count())
        {
            self.pair = Some((crate::Pose::rest(skeleton), crate::Pose::rest(skeleton)));
        }
        let Some((pose, temp)) = &mut self.pair else {
            return false;
        };
        let mut sum = 0.;
        for (name, seconds, weight) in clips {
            if weight <= 0. || !weight.is_finite() || !seconds.is_finite() {
                continue;
            }
            let Some(take) = entry.data.clip(name).and_then(|id| entry.data.take(id)) else {
                continue;
            };
            sum += weight;
            skeleton.sample(&take.clip, seconds, false, temp);
            if self.ready {
                pose.mix(temp, weight / sum, &[])
            } else {
                pose.copy_from(temp);
                self.ready = true
            }
        }
        self.ready
    }
    /// Copies sampled local translations and rotations into the pose hook if the last sample
    /// succeeded and the bone counts match.
    pub fn apply(&self, edit: &mut crate::PoseEdit<'_>) {
        if self.ready
            && let Some((pose, _)) = &self.pair
            && pose.translations.len() == edit.skeleton.bone_count()
        {
            edit.translations_mut().copy_from_slice(&pose.translations);
            edit.rotations_mut().copy_from_slice(&pose.rotations);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn clip(start: u32, length: u32, content: Content) -> Clip {
        Clip {
            start,
            length,
            offset: 0,
            content,
        }
    }
    #[test]
    fn nested_blend_and_crossed_sound() {
        let mut a = scene();
        a.tracks[0].truncate(1);
        a.tracks[0][0].length = 12;
        let b = scene();
        let s = Sequence {
            fps: 30,
            duration: 20,
            tracks: vec![
                vec![
                    clip(0, 12, Content::Nested(a)),
                    clip(4, 16, Content::Nested(b)),
                ],
                vec![clip(1, 1, Content::Audio("hit".into()))],
            ],
        };
        assert!(s.validate().is_ok());
        let mut p = Player::default();
        p.play();
        let f = p.advance(&s, 10);
        assert_eq!(f.sounds[0].tick, 1);
        assert_eq!(f.camera.map(|a| a[0]), Some(2.));
        assert!(p.advance(&s, 1).sounds.is_empty());
        assert_eq!(s.sample(11).camera.map(|a| a[0]), Some(2.875));
    }
    #[test]
    fn trimmed_endpoint() {
        let mut shot = clip(
            0,
            4,
            Content::Camera {
                from: [1.; 6],
                to: [2.; 6],
                span: 10,
            },
        );
        shot.offset = 3;
        shot.set_endpoint(false, [3.; 6]);
        let s = Sequence {
            fps: 30,
            duration: 4,
            tracks: vec![vec![shot]],
        };
        assert_eq!(s.sample(0).camera, Some([1.3; 6]));
        assert_eq!(s.sample(3).camera, Some([3.; 6]));
    }
    #[test]
    fn regression_sound_windows_are_independent_of_step_size() {
        let mut sound = clip(2, 60, Content::Audio("a".into()));
        sound.offset = 7;
        let child = Sequence {
            fps: 30,
            duration: 62,
            tracks: vec![vec![sound]],
        };
        let mut nested = clip(4, 20, Content::Nested(child.clone()));
        nested.offset = 1;
        let parent = Sequence {
            fps: 30,
            duration: 62,
            tracks: vec![vec![nested]],
        };
        let mut trimmed = parent.clone();
        trimmed.tracks[0][0].offset = 6;
        trimmed.tracks[0][0].start = 10;
        trimmed.tracks[0][0].length = 3;
        for (sequence, expected) in [
            (&child, (2, 7, 60)),
            (&parent, (5, 7, 19)),
            (&trimmed, (10, 11, 3)),
        ] {
            sequence.validate().unwrap();
            for steps in [vec![1; 62], vec![62], vec![3, 7, 52], vec![9, 5, 48]] {
                let mut player = Player::default();
                player.play();
                let mut starts = Vec::new();
                for step in steps {
                    for sound in player.advance(sequence, step).sounds {
                        starts.push((sound.tick, sound.offset, sound.duration));
                    }
                }
                assert_eq!(starts, [expected]);
            }
        }
    }
    #[test]
    fn nested_trim_limits_crossfade_to_visible_overlap() {
        let child = Sequence {
            fps: 30,
            duration: 15,
            tracks: vec![vec![
                clip(0, 10, Content::Audio("a".into())),
                clip(6, 9, Content::Audio("b".into())),
            ]],
        };
        for end in [5, 8] {
            let scene = Sequence {
                fps: 30,
                duration: end,
                tracks: vec![vec![clip(0, end, Content::Nested(child.clone()))]],
            };
            scene.validate().unwrap();
            let mut player = Player::default();
            player.play();
            let frame = player.advance(&scene, end);
            assert_eq!(frame.sounds[0].fade_out, end.saturating_sub(6));
            if end == 8 {
                assert_eq!(frame.sounds[1].fade_in, 2);
            }
        }
    }
    #[test]
    fn trimmed_cue_still_fires_and_short_sound_has_envelope() {
        let mut s = scene();
        s.tracks[1][0].offset = 3;
        s.tracks.push(vec![
            clip(2, 4, Content::Audio("a".into())),
            clip(4, 5, Content::Audio("b".into())),
        ]);
        let mut p = Player::default();
        p.play();
        let f = p.advance(&s, 12);
        assert_eq!(f.cues.len(), 1);
        assert_eq!(f.sounds[0].duration, 4);
        assert_eq!(f.sounds[0].fade_out, 2);
        assert_eq!(f.sounds[1].fade_in, 2);
    }
    #[test]
    fn invalid_start_order() {
        let mut s = scene();
        s.tracks[0][0].start = 7;
        s.tracks[0][0].length = 3;
        assert!(s.validate().is_err());
    }
    fn scene() -> Sequence {
        let shot = |x| Content::Camera {
            from: [x, x, x, x, 0., 0.],
            to: [x, x, x, x, 0., 0.],
            span: 10,
        };
        Sequence {
            fps: 30,
            duration: 16,
            tracks: vec![
                vec![clip(0, 10, shot(2.)), clip(6, 10, shot(6.))],
                vec![clip(3, 1, Content::Signal("go".into()))],
            ],
        }
    }
    #[test]
    fn crossfade() {
        let s = scene();
        for (t, x) in [(0, 2.), (6, 2.), (8, 4.), (10, 6.)] {
            assert_eq!(s.sample(t).camera, Some([x, x, x, x, 0., 0.]))
        }
        assert_eq!(s.sample(16).camera, None)
    }
    #[test]
    fn nested_crossings() {
        let mut c = clip(4, 12, Content::Nested(scene()));
        c.offset = 2;
        let s = Sequence {
            fps: 30,
            duration: 20,
            tracks: vec![vec![c]],
        };
        assert!(s.validate().is_ok());
        let mut p = Player::default();
        p.play();
        assert_eq!(p.advance(&s, 8).cues[0].0, 5);
        p.pause();
        assert!(p.advance(&s, 7).cues.is_empty());
        assert_eq!(p.tick(), 8);
        p.play();
        assert_eq!(p.advance(&s, 2).camera, Some([4., 4., 4., 4., 0., 0.]));
    }
    #[test]
    fn skip() {
        let s = scene();
        let mut p = Player::default();
        p.play();
        let f = p.skip(&s);
        assert!(f.cues.is_empty());
        assert_eq!(f.camera, Some([6., 6., 6., 6., 0., 0.]));
        assert!(!p.playing())
    }
    #[test]
    fn stable() -> serde_json::Result<()> {
        let json = serde_json::to_string_pretty(&scene())?;
        let s: Sequence = serde_json::from_str(&json)?;
        assert_eq!(json, serde_json::to_string_pretty(&s)?);
        Ok(())
    }
}

#[test]
fn sequence_property_and_media_weights() -> Result<(), Box<dyn std::error::Error>> {
    let json = r#"{"fps":30,"duration":12,"tracks":[
[{"start":0,"length":8,"content":{"Property":{"node":"lamp","component":"Light","property":"power","mode":"Linear","keys":[{"frame":0,"values":[0],"ease":1},{"frame":6,"values":[2],"ease":1}]}}},
{"start":4,"length":8,"content":{"Property":{"node":"lamp","component":"Light","property":"power","mode":"Linear","keys":[{"frame":0,"values":[8],"ease":1}]}}}],
[{"start":0,"length":8,"content":{"Audio":"a"}},{"start":4,"length":8,"content":{"Audio":"b"}}],
[{"start":0,"length":1,"content":{"Event":"start"}}]]}"#;
    let s: Sequence = serde_json::from_str(json)?;
    s.validate()?;
    let mut player = Player::default();
    player.play();
    let f = player.advance(&s, 6);
    assert_eq!(f.properties.values().next(), Some(&vec![5.]));
    assert_eq!(f.cues.len(), 1);
    assert!(player.advance(&s, 0).cues.is_empty());
    assert_eq!(f.media[0].weight, 0.5);
    assert_eq!(f.media[1].tick, 2);
    Ok(())
}
