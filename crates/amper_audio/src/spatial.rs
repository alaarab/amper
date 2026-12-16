//! Listener-relative gain, stereo placement and world-space bus routing.

use amper_client_core::{Sockets, glam::Vec3};
use serde::Deserialize;

use crate::Emit;

/// Linear distance from the listener, shaped by a positive falloff exponent.
#[derive(Clone, Copy, Debug, Deserialize, PartialEq)]
#[serde(default)]
pub struct Attenuation {
    /// Full-gain radius in metres, at least zero.
    pub near: f32,
    /// Silence distance in metres when distance attenuation is enabled. Must exceed the near radius.
    pub far: f32,
    /// Positive power applied to remaining linear gain. One gives a straight falloff.
    pub exponent: f32,
}

impl Default for Attenuation {
    fn default() -> Self {
        Self {
            near: 2.0,
            far: 40.0,
            exponent: 1.0,
        }
    }
}

impl Attenuation {
    pub(crate) fn valid(self) -> bool {
        self.near.is_finite()
            && self.near >= 0.0
            && self.far.is_finite()
            && self.far > self.near
            && self.exponent.is_finite()
            && self.exponent > 0.0
    }

    pub(crate) fn gain(self, distance: f32) -> f32 {
        let ratio = ((distance - self.near) / (self.far - self.near)).clamp(0.0, 1.0);
        (1.0 - ratio).powf(self.exponent)
    }
}

/// The camera focus and its world-space direction pointing toward screen right.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Listener {
    /// World position in metres used as the origin for distance and pan.
    pub position: Vec3,
    /// Unit vector pointing to screen right in world space.
    pub right: Vec3,
}

impl From<Vec3> for Listener {
    fn from(position: Vec3) -> Self {
        Self {
            position,
            right: Vec3::X,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
/// Stereo placement of a voice before bus processing.
pub struct Mix {
    /// Linear source level after spatial attenuation.
    pub gain: f32,
    /// -1 is left, 0 is centered, and 1 is right. The backend uses equal-power pan.
    pub pan: f32,
}

pub(crate) fn level(
    at: Emit,
    resolved: &mut Option<Vec3>,
    listener: Listener,
    sockets: Option<&dyn Sockets>,
    gain: f32,
    curve: Attenuation,
    model: DistanceModel,
) -> Mix {
    let position = match at {
        Emit::Ui => return Mix { gain, pan: 0.0 },
        Emit::World(position) => Some(position),
        Emit::Rig(rig) => {
            if let Some(sockets) = sockets {
                *resolved = sockets.root(rig).map(|root| root.translation.into());
            }
            *resolved
        }
    };
    let Some(offset) = position
        .map(|position| position - listener.position)
        .filter(|p| p.is_finite())
    else {
        return Mix {
            gain: 0.0,
            pan: 0.0,
        };
    };
    let pan = (offset.normalize_or_zero().dot(listener.right)).clamp(-1.0, 1.0);
    Mix {
        gain: gain * model.gain(curve, offset.length()),
        pan,
    }
}

use crate::{Audio, BusId, Error, VoiceHandle};

#[derive(Clone, Copy, Default, Debug, PartialEq)]
/// How a spatial voice loses level with distance.
pub enum DistanceModel {
    #[default]
    /// Raise the remaining fraction between near and far to the attenuation exponent.
    Linear,
    /// Use full gain through the near radius (at least 0.001 m), then divide that radius by
    /// distance. Gain drops to zero at the far distance.
    Inverse,
    /// Square the gain of [`Self::Inverse`], including its 0.001 m minimum radius and far cutoff.
    InverseSquare,
    /// Preserve source gain at every distance while retaining pan.
    Disabled,
}
impl DistanceModel {
    fn gain(self, curve: Attenuation, d: f32) -> f32 {
        if self == Self::Disabled {
            return 1.;
        }
        if d >= curve.far {
            return 0.;
        }
        let r = curve.near.max(0.001);
        let inverse = r / d.max(r);
        match self {
            Self::Linear => curve.gain(d),
            Self::Inverse => inverse,
            Self::InverseSquare => inverse * inverse,
            Self::Disabled => 1.,
        }
    }
}
/// World-space box. Highest priority wins, with later entries winning ties.
#[derive(Clone, Copy, Debug)]
pub struct AudioArea {
    /// Inclusive lower corner in world metres.
    pub min: Vec3,
    /// Inclusive upper corner in world metres.
    pub max: Vec3,
    /// Higher values take precedence where source areas overlap.
    pub priority: i32,
    /// Layout bus receiving the routed fraction of the signal.
    pub bus: BusId,
    /// Fraction routed to the area bus. One completely replaces the source bus.
    pub amount: f32,
}
#[derive(Clone, Copy, PartialEq, Debug)]
pub(crate) struct Route(pub usize, pub f32);
#[derive(Default)]
pub(crate) struct Space {
    pub model: DistanceModel,
    pub doppler: bool,
    pub areas: Vec<AudioArea>,
}
impl Space {
    /// Finds listener distance in metres and the winning area send. Unplaced sources have neither.
    pub fn resolve(
        &self,
        at: Emit,
        resolved: Option<Vec3>,
        listener: Listener,
    ) -> (Option<f32>, Option<Route>) {
        let point = match at {
            Emit::World(p) => Some(p),
            Emit::Rig(_) => resolved,
            Emit::Ui => None,
        };
        let Some(p) = point.filter(|p| p.is_finite()) else {
            return (None, None);
        };
        let area = self
            .areas
            .iter()
            .filter(|a| p.cmpge(a.min).all() && p.cmple(a.max).all())
            .max_by_key(|a| a.priority);
        (
            Some(p.distance(listener.position)),
            area.map(|a| Route(a.bus.index(), a.amount)),
        )
    }
    /// Converts radial motion over seconds to a 0.5–2 rate multiplier, using 1 without usable history.
    pub fn pitch(doppler: bool, prev: Option<f32>, now: Option<f32>, dt: f32) -> f32 {
        if doppler
            && dt > 0.
            && let Some((a, b)) = prev.zip(now)
        {
            let speed = (b - a) / dt;
            if speed.is_finite() {
                return (343. / (343. + speed.clamp(-171.5, 343.))).clamp(0.5, 2.);
            }
        }
        1.
    }
}
impl Audio {
    /// Defaults apply to newly started voices. World units are metres.
    pub fn spatial_defaults(&mut self, model: DistanceModel, doppler: bool) {
        self.space.model = model;
        self.space.doppler = doppler;
    }
    /// Toggles Doppler shift and clears distance history for a live voice. Stale handles are ignored.
    pub fn set_voice_doppler(&mut self, h: VoiceHandle, enabled: bool) {
        if let Some(v) = self.voices.get_mut(h) {
            v.doppler = enabled;
            v.previous = None;
        }
    }
    /// Changes distance falloff for a live voice, ignoring stale handles.
    pub fn set_voice_distance(&mut self, h: VoiceHandle, model: DistanceModel) {
        if let Some(v) = self.voices.get_mut(h) {
            v.model = model;
        }
    }
    /// Moves a world source in metres, ignoring nonfinite positions and stale or non-world voices.
    pub fn move_source(&mut self, h: VoiceHandle, p: Vec3) {
        if p.is_finite()
            && let Some(v) = self.voices.get_mut(h)
            && matches!(v.at, Emit::World(_))
        {
            v.at = Emit::World(p);
        }
    }
    /// Replaces all spatial sends together. An empty list clears them.
    ///
    /// # Errors
    /// Rejects invalid bounds, amounts outside 0–1 or buses absent from the installed layout.
    pub fn set_audio_areas(&mut self, areas: Vec<AudioArea>) -> Result<(), Error> {
        if areas.iter().any(|a| {
            !a.min.is_finite()
                || !a.max.is_finite()
                || !a.min.cmple(a.max).all()
                || !(0.0..=1.).contains(&a.amount)
                || self
                    .layout
                    .as_ref()
                    .is_none_or(|l| a.bus.index() >= l.0.len())
        }) {
            return Err("Invalid audio area or missing bus layout".into());
        }
        self.space.areas = areas;
        Ok(())
    }
}
#[cfg(test)]
mod area_tests {
    use super::*;
    use crate::{Bus, FrameTime, PlayParams, SoundId};
    #[test]
    fn moving_source() {
        let mut a = Audio::default();
        a.apply_layout(&Default::default()).unwrap();
        a.spatial_defaults(DistanceModel::InverseSquare, true);
        a.set_audio_areas(vec![AudioArea {
            min: Vec3::splat(-5.),
            max: Vec3::splat(5.),
            priority: 0,
            bus: Bus::Music.into(),
            amount: 0.7,
        }])
        .unwrap();
        let h = a
            .play_loop(
                SoundId(0),
                Emit::World(Vec3::X * 8.),
                &PlayParams::default(),
            )
            .unwrap();
        assert_eq!(a.voice_mix(h).unwrap().gain, 0.0625);
        a.spatial_defaults(DistanceModel::Linear, false);
        a.move_source(h, Vec3::X * 4.);
        a.update(
            FrameTime {
                real_dt: 0.1,
                dt: 0.1,
                ..Default::default()
            },
            Vec3::ZERO,
            &[],
        );
        assert_eq!(a.voice_mix(h).unwrap().gain, 0.25);
        assert!(a.voice_pitch(h).unwrap() > 1.);
        assert_eq!(a.voices.get(h).unwrap().route, Some(Route(1, 0.7)));
        a.move_source(h, Vec3::X * 9.);
        a.update(
            FrameTime {
                real_dt: 0.1,
                dt: 0.1,
                ..Default::default()
            },
            Vec3::ZERO,
            &[],
        );
        assert!(a.voice_pitch(h).unwrap() < 1.);
        assert_eq!(a.voices.get(h).unwrap().route, None);
    }
}
