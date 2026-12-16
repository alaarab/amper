//! Bus stealing policies, occlusion and snapshot transitions.

use super::*;

/// Replacement policy at a cue or bus quota.
#[derive(Clone, Copy, Deserialize, Debug)]
#[serde(rename_all = "snake_case")]
pub enum Steal {
    /// Displace the earliest eligible voice.
    Oldest,
    /// Displace the eligible voice contributing the least level.
    Quietest,
}

/// A snapshot entry. Gain multiplies the user's slider. 24 kHz bypasses the filter.
#[derive(Clone, Copy, Debug)]
pub struct BusMix {
    /// Bus affected by this snapshot entry.
    pub bus: BusId,
    /// Linear gain clamped to 0–1. A nonfinite gain or cutoff skips the entire entry.
    pub gain: f32,
    /// Low-pass cutoff clamped to 20–24,000 Hz for accepted entries.
    pub low_pass_hz: f32,
}

/// Returns linear transmission from the listener to a resolved sound source.
pub type Occlusion = dyn Fn(Vec3, Vec3) -> f32;

pub(super) fn occlude(
    mix: &mut Mix,
    hook: &Option<Box<Occlusion>>,
    listener: Listener,
    at: Emit,
    resolved: Option<Vec3>,
) {
    let Some(hook) = hook else { return };
    let source = match at {
        Emit::Ui => None,
        Emit::World(p) => Some(p),
        Emit::Rig(_) => resolved,
    };
    if let Some(p) = source.filter(|p| p.is_finite()) {
        mix.gain *= slider(hook(listener.position, p));
    }
}

#[derive(Clone, Copy)]
pub(super) struct Setting {
    pub gain: f32,
    pub hz: f32,
}
const FLAT: Setting = Setting {
    gain: 1.,
    hz: 24000.,
};
pub(super) struct Transition {
    from: [Setting; MAX_BUSES],
    to: [Setting; MAX_BUSES],
    start: f64,
    duration: f32,
}
impl Transition {
    pub(super) fn install(&mut self, i: usize, cutoff: Option<f32>) {
        let setting = Setting {
            hz: cutoff.unwrap_or(FLAT.hz),
            ..FLAT
        };
        self.from[i] = setting;
        self.to[i] = setting;
    }

    /// Interpolates gain and cutoff at mixer time in seconds.
    ///
    /// # Panics
    /// The index must fit the snapshot tables.
    pub fn sample(&self, i: usize, now: f64) -> Setting {
        let t = progress(now - self.start, self.duration);
        let (a, b) = (self.from[i], self.to[i]);
        if t >= 1. {
            return b;
        }
        Setting {
            gain: lerp(a.gain, b.gain, t),
            hz: lerp(a.hz, b.hz, t),
        }
    }
}

impl Audio {
    /// Use None to restore priority, then quietest, then oldest.
    pub fn set_bus_steal(&mut self, bus: impl Into<BusId>, policy: Option<Steal>) {
        self.stealing[bus.into().index()] = policy;
    }
    /// Applied at admission and each spatial update. UI sounds bypass occlusion.
    pub fn set_occlusion(&mut self, hook: Option<Box<Occlusion>>) {
        self.occlusion = hook;
    }
    /// Ease from the current mix to these targets over unscaled seconds.
    /// Omitted buses return to a gain of 1 and their configured cutoff. Last entry wins.
    pub fn snapshot(&mut self, entries: &[BusMix], fade: f32) {
        let mut to = [FLAT; MAX_BUSES];
        for (setting, bus) in to.iter_mut().zip(&self.buses.0) {
            setting.hz = bus.spec.low_pass_hz.unwrap_or(FLAT.hz);
        }
        let from = std::array::from_fn(|i| {
            self.transition
                .as_ref()
                .map_or(to[i], |s| s.sample(i, self.now))
        });
        for e in entries {
            if e.bus.index() < self.buses.0.len() && e.low_pass_hz.is_finite() && e.gain.is_finite()
            {
                to[e.bus.index()] = Setting {
                    gain: slider(e.gain),
                    hz: e.low_pass_hz.clamp(20., 24000.),
                };
            }
        }
        self.transition = Some(Box::new(Transition {
            from,
            to,
            start: self.now,
            duration: seconds(fade),
        }));
        self.apply_volumes();
    }
    /// Current local filter cutoff, before parent filters.
    pub fn low_pass_hz(&self, bus: impl Into<BusId>) -> f32 {
        let i = bus.into().index();
        self.transition.as_ref().map_or_else(
            || {
                self.buses
                    .0
                    .get(i)
                    .and_then(|b| b.spec.low_pass_hz)
                    .unwrap_or(FLAT.hz)
            },
            |s| s.sample(i, self.now).hz,
        )
    }
}
