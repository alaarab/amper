//! Data-driven feedback for impacts submitted during presentation.
use crate::{
    Error,
    audio::{Audio, Emit, PlayParams, SoundId},
    camera::Camera,
    core::{HitStop, PresentationLayer, RigId, TimelineId, Timelines},
    glam::Vec3,
    settings::{AccessibilitySettings, ScreenShake},
    vfx::{Anchor, RecipeId, SpawnParams, Vfx},
};
use serde::Deserialize;
use std::collections::BTreeMap;

#[derive(Deserialize)]
struct PresetFile {
    #[serde(default)]
    budget: Budget,
    #[serde(flatten)]
    entries: BTreeMap<String, Entry>,
}

#[derive(Deserialize)]
#[serde(default, deny_unknown_fields)]
struct Budget {
    limit: usize,
    window: f64,
    radius: f32,
    reserve_at: f32,
}

impl Default for Budget {
    fn default() -> Self {
        Self {
            limit: 4,
            window: 0.15,
            radius: 0.5,
            reserve_at: 0.,
        }
    }
}

struct Recent {
    time: f64,
    at: Vec3,
    weight: f32,
}

/// A world-space hit. Weight is normalized to (0, 1].
#[derive(Clone, Copy, Debug)]
pub struct Impact<'a> {
    /// Impact strength and priority, greater than zero and at most one.
    pub weight: f32,
    /// Finite world position used to suppress nearby impacts.
    pub at: Vec3,
    /// Attacking rig for source feedback, when available.
    pub source: Option<RigId>,
    /// Rig receiving the hit, if any.
    pub target: Option<RigId>,
    /// Name in the loaded JSON object.
    pub kind: &'a str,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Deserialize)]
#[serde(rename_all = "lowercase")]
enum Scope {
    #[default]
    Rigs,
    Layer,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Entry {
    #[serde(default)]
    scope: Scope,
    stop_ms: f32,
    kick: f32,
    size: f32,
    volume: f32,
    effect: String,
    soft_effect: String,
    cue: String,
}

#[derive(Clone, Copy, Debug, PartialEq)]
struct Preset {
    scope: Scope,
    stop: f32,
    kick: f32,
    size: f32,
    volume: f32,
    effect: RecipeId,
    soft_effect: RecipeId,
    cue: SoundId,
}

#[derive(Clone, Copy, Debug, PartialEq)]
struct Hit {
    weight: f32,
    at: Vec3,
    source: Option<RigId>,
    target: Option<RigId>,
    preset: Preset,
}

/// One budget per client. The shell drains it after each presentation pass.
#[derive(Default)]
pub struct Feel {
    presets: BTreeMap<String, Preset>,
    pending: Vec<Hit>,
    budget: Budget,
    recent: Vec<Recent>,
    now: f64,
    frame_start: f64,
    // None denotes the animation layer. Each rig has its own deadline.
    stop_until: Vec<(Option<RigId>, f64)>,
    stops: Vec<(Option<RigId>, f32)>,
    #[cfg(all(debug_assertions, feature = "dev", not(target_arch = "wasm32")))]
    pub(crate) watched: Option<std::path::PathBuf>,
}

impl Feel {
    pub(crate) fn contains(&self, name: &str) -> bool {
        self.presets.contains_key(name)
    }
    pub(crate) fn load(
        &mut self,
        bytes: &[u8],
        vfx: &Vfx,
        audio: &Audio,
        cues: &crate::cues::Cues,
    ) -> Result<(), Error> {
        let PresetFile { budget, entries } = serde_json::from_slice(bytes)?;
        if budget.limit == 0
            || !budget.window.is_finite()
            || budget.window <= 0.
            || !budget.radius.is_finite()
            || budget.radius < 0.
            || !(0.0..=1.0).contains(&budget.reserve_at)
        {
            return Err("invalid impact budget".into());
        }
        if entries.is_empty() {
            return Err("expected at least one impact preset".into());
        }
        let mut presets = BTreeMap::new();
        let recipe = |name: &str| {
            vfx.recipe(name)
                .ok_or_else(|| format!("unknown effect {name}"))
        };
        for (name, e) in entries {
            if name.is_empty()
                || !(0.0..=120.).contains(&e.stop_ms)
                || !(0.0..=1.).contains(&e.kick)
                || !(0.0..=1.).contains(&e.volume)
                || !e.size.is_finite()
                || e.size <= 0.
            {
                return Err(format!("invalid impact preset {name:?}").into());
            }
            presets.insert(
                name,
                Preset {
                    scope: e.scope,
                    stop: e.stop_ms / 1000.,
                    kick: e.kick,
                    size: e.size,
                    volume: e.volume,
                    effect: recipe(&e.effect)?,
                    soft_effect: recipe(&e.soft_effect)?,
                    cue: audio
                        .sound(&e.cue)
                        .ok_or_else(|| format!("unknown cue {}", e.cue))?,
                },
            );
        }
        for name in cues.impacts() {
            if !presets.contains_key(name) {
                return Err(format!("impact preset {name:?} is still used by a cue").into());
            }
        }
        self.pending.try_reserve(budget.limit)?;
        self.recent.try_reserve(budget.limit)?;
        self.stops.try_reserve(2 * budget.limit)?;
        self.stop_until.try_reserve(2 * budget.limit)?;
        self.presets = presets;
        self.budget = budget;
        Ok(())
    }

    /// Queue a candidate. Returns false for invalid, unknown or already filtered hits.
    /// A heavier hit later in this frame can displace an earlier candidate.
    pub fn impact(&mut self, impact: Impact<'_>) -> bool {
        let Impact {
            weight,
            at,
            source,
            target,
            kind,
        } = impact;
        let Some(&preset) = self.presets.get(kind) else {
            return false;
        };
        let near = |p: Vec3| at.distance_squared(p) <= self.budget.radius * self.budget.radius;
        if !(weight > 0. && weight <= 1.)
            || !at.is_finite()
            || self.recent.iter().any(|h| near(h.at))
            || self
                .pending
                .iter()
                .any(|h| h.weight >= weight && near(h.at))
        {
            return false;
        }
        self.pending.retain(|h| !near(h.at));
        let pos = self.pending.partition_point(|h| h.weight >= weight);
        // A heavy hit in either list already occupies the reserved slot.
        let reserve = weight < self.budget.reserve_at
            && !self
                .recent
                .iter()
                .any(|h| h.weight >= self.budget.reserve_at)
            && self
                .pending
                .first()
                .is_none_or(|h| h.weight < self.budget.reserve_at);
        let available = self
            .budget
            .limit
            .saturating_sub(self.recent.len() + usize::from(reserve));
        if pos >= available {
            return false;
        }
        if self.pending.len() == available {
            self.pending.pop();
        }
        self.pending.insert(
            pos,
            Hit {
                weight,
                at,
                source,
                target,
                preset,
            },
        );
        true
    }

    pub(crate) fn begin(&mut self, now: f64) {
        self.frame_start = self.now;
        self.now = now;
        self.recent
            .retain(|h| self.now - h.time < self.budget.window);
    }

    pub(crate) fn play(
        &mut self,
        settings: &AccessibilitySettings,
        timelines: &mut Timelines,
        camera: &mut Camera,
        vfx: &mut Vfx,
        audio: &mut Audio,
    ) {
        self.feedback(settings, camera, vfx, audio, self.frame_start);
        for (rig, seconds) in self.stops.drain(..) {
            let hold = HitStop { seconds, scale: 0. };
            let accepted = match rig {
                Some(id) => timelines.hold(TimelineId::Rig(id), hold),
                None => timelines.hold_layer(PresentationLayer::Animation, hold),
            };
            if accepted {
                self.stop_until
                    .push((rig, self.frame_start + f64::from(seconds)));
            }
        }
    }

    /// Queue holds from the evaluated pose for the next animation interval.
    pub(crate) fn after_pose(
        &mut self,
        settings: &AccessibilitySettings,
        camera: &mut Camera,
        vfx: &mut Vfx,
        audio: &mut Audio,
    ) {
        if !self.pending.is_empty() {
            self.feedback(settings, camera, vfx, audio, self.now);
        }
    }

    fn feedback(
        &mut self,
        settings: &AccessibilitySettings,
        camera: &mut Camera,
        vfx: &mut Vfx,
        audio: &mut Audio,
        start: f64,
    ) {
        let reduced = settings.reduce_motion;
        let shake = if reduced {
            ScreenShake::Off
        } else {
            settings.screen_shake
        };
        let mut kick = 0_f32;
        self.stop_until.retain(|&(_, end)| end > start);
        let mut request = |rig, seconds: f32| {
            if seconds <= 0. || self.stop_until.iter().any(|&(id, _)| id == rig) {
                return;
            }
            if let Some((_, longest)) = self.stops.iter_mut().find(|(id, _)| *id == rig) {
                *longest = longest.max(seconds);
            } else {
                self.stops.push((rig, seconds));
            }
        };
        for Hit {
            weight,
            at,
            source,
            target,
            preset: p,
        } in self.pending.drain(..)
        {
            self.recent.push(Recent {
                time: self.now,
                at,
                weight,
            });
            kick = kick.max(p.kick * weight);
            let seconds = p.stop * weight * if reduced { 0.25 } else { 1. };
            match p.scope {
                Scope::Rigs => {
                    for rig in source.into_iter().chain(target) {
                        request(Some(rig), seconds);
                    }
                }
                Scope::Layer => request(None, seconds),
            }
            let soft = reduced || settings.flash_intensity < 1.;
            vfx.spawn(
                if soft { p.soft_effect } else { p.effect },
                Anchor::Point(at),
                &SpawnParams {
                    source,
                    size: p.size * weight,
                    ..Default::default()
                },
            );
            audio.play_one_shot(
                p.cue,
                Emit::World(at),
                &PlayParams {
                    volume: p.volume * weight,
                    ..Default::default()
                },
            );
        }
        camera.impact_shake(kick, shake);
    }
}
