//! Screen-space admission for transient local lights.
use crate::{PointLight, Preset, RenderQuality};
use glam::{Mat4, Vec2, Vec3};

/// Controls effect lights independently of permanent lamps.
#[derive(Clone, Copy, Debug)]
pub struct EffectLightSettings {
    /// Disabled by default.
    pub enabled: bool,
    /// Maximum new and continuing winners, excluding short retirement fades.
    pub budget: usize,
    /// Maximum sum of covered tile fractions in each of 4 × 4 screen tiles.
    pub area_per_tile: f32,
    /// Linear multiplier applied to all effect intensities.
    pub intensity_scale: f32,
}

impl Default for EffectLightSettings {
    fn default() -> Self {
        Preset::default().effect_lights()
    }
}

impl Preset {
    /// Reserves half the preset's local light slots for lamps and fades.
    pub const fn effect_lights(self) -> EffectLightSettings {
        EffectLightSettings {
            enabled: false,
            budget: self.point_light_budget() / 2,
            area_per_tile: match self {
                Self::High => 4.,
                Self::Medium => 2.,
                Self::Mobile => 1.,
            },
            intensity_scale: 1.,
        }
    }
}

impl RenderQuality {
    /// Effect budget limited by the host's point light override.
    pub fn effect_lights(self, preset: Preset) -> EffectLightSettings {
        let mut settings = preset.effect_lights();
        settings.budget = settings.budget.min(self.point_lights / 2);
        settings
    }
}

#[derive(Clone, Copy)]
struct Candidate {
    id: u128,
    light: PointLight,
    score: f32,
    bonus: f32,
    lo: Vec2,
    hi: Vec2,
}

struct Track {
    id: u128,
    light: PointLight,
    gain: u8,
    missed: bool,
    bonus: f32,
}

/// Effect-light admission before the renderer applies its shared lamp limit.
#[derive(Clone, Copy, Debug, Default)]
pub struct EffectLightStats {
    /// Visible candidates that won a slot this frame.
    pub winners: usize,
    /// Candidates denied by tile coverage while slots remained, including merges.
    pub tile_rejections: usize,
    /// Overflow events folded into a nearby winner.
    pub merged: usize,
    /// Previous winners still submitted during grace or fade-out.
    pub retiring: usize,
}

/// Reuse one per main camera. Queue samples before advancing the frame.
#[derive(Default)]
pub struct EffectLights {
    stats: EffectLightStats,
    pending: Vec<Candidate>,
    winners: Vec<Candidate>,
    tracks: Vec<Track>,
}

impl EffectLights {
    /// Heap storage retained across frames.
    pub fn reserved_bytes(&self) -> usize {
        (self.pending.capacity() + self.winners.capacity()) * size_of::<Candidate>()
            + self.tracks.capacity() * size_of::<Track>()
    }

    /// Queue a unique, stable event ID and its priority multiplier.
    pub fn queue(&mut self, id: u128, light: PointLight, weight: f32) {
        if light.position.is_finite()
            && Vec3::from(light.color).is_finite()
            && light.radius.is_finite()
            && light.radius > 0.
            && light.intensity.is_finite()
            && light.intensity > 0.
            && weight.is_finite()
            && weight > 0.
        {
            self.pending.push(Candidate {
                id,
                light,
                score: weight,
                bonus: 0.,
                lo: Vec2::ZERO,
                hi: Vec2::ZERO,
            });
        }
    }

    /// Resolve the queued samples once per frame using the unjittered camera.
    pub fn advance(&mut self, vp: Mat4, settings: EffectLightSettings) {
        self.stats = EffectLightStats::default();
        self.winners.clear();
        let scale = settings.intensity_scale;
        self.pending.retain_mut(|c| {
            if !settings.enabled || !scale.is_finite() || scale <= 0. {
                return false;
            }
            let l = &mut c.light;
            l.intensity *= scale;
            let clip = vp * l.position.extend(1.);
            let depth_radius = vp.row(3).truncate().length() * l.radius;
            if !l.intensity.is_finite() || !clip.is_finite() || clip.w + depth_radius <= 0. {
                return false;
            }
            let near = vp.row(2).truncate().length() * l.radius;
            let far = (vp.row(3) - vp.row(2)).truncate().length() * l.radius;
            if clip.z < -near || clip.z > clip.w + far {
                return false;
            }
            // A sphere crossing the eye plane can fill the entire viewport.
            if clip.w <= depth_radius {
                c.lo = Vec2::ZERO;
                c.hi = Vec2::splat(4.);
            } else {
                let center = clip.truncate().truncate() / clip.w;
                let extent =
                    Vec2::new(vp.row(0).truncate().length(), vp.row(1).truncate().length())
                        * l.radius
                        / clip.w;
                c.lo = ((center - extent + Vec2::ONE) * 2.).max(Vec2::ZERO);
                c.hi = ((center + extent + Vec2::ONE) * 2.).min(Vec2::splat(4.));
            }
            let size = c.hi - c.lo;
            c.score *= l.intensity * size.x * size.y;
            if self.tracks.iter().any(|t| t.id == c.id && t.gain == 4) {
                c.score *= 1.05;
            }
            size.min_element() > 0.
        });
        self.pending
            .sort_unstable_by(|a, b| b.score.total_cmp(&a.score).then(a.id.cmp(&b.id)));
        let mut used = [0.; 16];
        let budget = settings.budget.min(Preset::High.point_light_budget());
        for c in self.pending.drain(..) {
            let mut next = used;
            let fits = self.winners.len() < budget
                && next.iter_mut().enumerate().all(|(i, area)| {
                    let tile = Vec2::new((i % 4) as f32, (i / 4) as f32);
                    let overlap = (c.hi.min(tile + Vec2::ONE) - c.lo.max(tile)).max(Vec2::ZERO);
                    *area += overlap.x * overlap.y;
                    *area <= settings.area_per_tile
                });
            if !fits && self.winners.len() < budget {
                self.stats.tile_rejections += 1;
            }
            if fits {
                used = next;
                self.winners.push(c);
            } else if let Some(w) = self.winners.iter_mut().find(|w| {
                let a = w.light;
                let b = c.light;
                a.position.distance(b.position) < 0.35 * a.radius.min(b.radius)
                    && Vec3::from(a.color)
                        .normalize_or_zero()
                        .dot(Vec3::from(b.color).normalize_or_zero())
                        > 0.95
            }) {
                // Keep the winner's footprint and hue. Bound the energy of a dense pile.
                self.stats.merged += 1;
                w.bonus = (w.bonus + c.light.intensity * 0.25).min(w.light.intensity);
            }
        }
        self.stats.winners = self.winners.len();
        self.tracks.retain_mut(|t| {
            if let Some(w) = self.winners.iter().find(|w| w.id == t.id) {
                t.missed = false;
                t.gain = (t.gain + 1).min(4);
                t.light = w.light;
                let step = w.light.intensity * 0.25;
                t.bonus += (w.bonus - t.bonus).clamp(-step, step);
                t.bonus = t.bonus.min(w.light.intensity);
            } else {
                // Ignore isolated budget dips before retiring a steady light.
                if t.missed || t.gain < 4 {
                    t.gain -= 1;
                }
                t.missed = true;
            }
            if t.missed && t.gain > 0 {
                self.stats.retiring += 1;
            }
            t.gain > 0
        });
        for w in &self.winners {
            if self.tracks.len() >= Preset::High.point_light_budget() {
                break;
            }
            if !self.tracks.iter().any(|t| t.id == w.id) {
                self.tracks.push(Track {
                    id: w.id,
                    light: w.light,
                    gain: 1,
                    missed: false,
                    bonus: 0.,
                });
            }
        }
    }

    /// Submit samples and their admission counters together.
    pub fn submit(&self, scene: &mut crate::Scene) {
        let stats = &mut scene.effect_light_stats;
        stats.winners += self.stats.winners;
        stats.tile_rejections += self.stats.tile_rejections;
        stats.merged += self.stats.merged;
        stats.retiring += self.stats.retiring;
        for light in self.lights() {
            scene.light(light);
        }
    }

    /// Current lights, including retiring events.
    pub fn lights(&self) -> impl Iterator<Item = PointLight> + '_ {
        self.tracks.iter().map(|t| PointLight {
            intensity: (t.light.intensity + t.bonus) * f32::from(t.gain) * 0.25,
            ..t.light
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn lamp(x: f32) -> PointLight {
        PointLight {
            position: Vec3::new(x, 0., 0.5),
            radius: 0.2,
            intensity: 4.,
            color: [1., 0., 0.],
        }
    }
    fn settings(budget: usize) -> EffectLightSettings {
        EffectLightSettings {
            enabled: true,
            budget,
            ..Default::default()
        }
    }

    #[test]
    fn crowd_is_order_independent_and_merges_only_similar_neighbours() {
        let run = |reverse: bool| {
            let mut pool = EffectLights::default();
            for _ in 0..4 {
                for i in 0..100 {
                    let id = if reverse { 99 - i } else { i };
                    let mut l = lamp(if id == 99 { 0.02 } else { 0. });
                    if id < 98 {
                        l.color = [0., 0., 1.];
                    }
                    pool.queue(id, l, if id == 99 { 8. } else { 1. });
                }
                pool.advance(Mat4::IDENTITY, settings(1));
            }
            pool.lights().collect::<Vec<_>>()
        };
        let result = run(false);
        assert_eq!(result, run(true));
        assert_eq!(
            result,
            vec![PointLight {
                intensity: 5.,
                ..lamp(0.02)
            }]
        );
    }

    #[test]
    fn tile_limit_leaves_other_regions_free() {
        let mut pool = EffectLights::default();
        for (id, x) in [(1, -0.8), (2, -0.7), (3, 0.75)] {
            pool.queue(id, lamp(x), 1.);
        }
        pool.advance(
            Mat4::IDENTITY,
            EffectLightSettings {
                area_per_tile: 0.4,
                ..settings(4)
            },
        );
        assert_eq!(pool.lights().count(), 2);
        assert_eq!(pool.stats.winners, 2);
        assert_eq!(pool.stats.tile_rejections, 1);
    }

    #[test]
    fn budget_reversal_continues_from_current_gain() {
        let mut pool = EffectLights::default();
        let mut values = Vec::new();
        for count in [1, 1, 1, 1, 0, 1, 0, 0, 0, 1, 0, 0, 0] {
            pool.queue(1, lamp(0.), 1.);
            pool.advance(Mat4::IDENTITY, settings(count));
            values.push(pool.lights().map(|l| l.intensity).sum::<f32>());
        }
        assert_eq!(values, [1., 2., 3., 4., 4., 4., 4., 3., 2., 3., 2., 1., 0.]);
    }
}
