//! Local lighting for recipe instances and code-driven effects.
use super::{EffectLightSettings, Mat4, PointLight, Priority, Vec3, Vfx, definition};
use serde::Deserialize;

/// A linear attack, plateau and decay with an independently expanding or shrinking radius.
#[derive(Clone, Copy, Debug, Deserialize)]
pub struct LightCurve {
    /// Linear RGB.
    pub color: [f32; 3],
    /// Maximum intensity before global scaling.
    pub peak: f32,
    /// Seconds to reach peak.
    pub rise: f32,
    /// Seconds at peak.
    pub hold: f32,
    /// Seconds to return to zero.
    pub falloff: f32,
    /// Start and end radii in world units.
    pub radius: [f32; 2],
    /// Vertical offset from the anchor.
    #[serde(default)]
    pub height: f32,
}

impl LightCurve {
    pub(super) fn valid(self) -> bool {
        self.height.is_finite()
            && self.duration().is_finite()
            && self.radius.into_iter().all(|x| x.is_finite() && x > 0.)
            && self
                .color
                .into_iter()
                .chain([self.peak, self.rise, self.hold, self.falloff])
                .all(|x| x.is_finite() && x >= 0.)
    }
    fn duration(self) -> f32 {
        self.rise + self.hold + self.falloff
    }

    /// Sample at age in seconds. Invalid and inactive samples emit no light.
    pub fn sample(self, anchor: Vec3, age: f32) -> Option<PointLight> {
        if !self.valid() || !anchor.is_finite() || !(0.0..self.duration()).contains(&age) {
            return None;
        }
        let amount = if age < self.rise {
            age / self.rise
        } else if age < self.rise + self.hold {
            1.
        } else {
            (self.duration() - age) / self.falloff
        };
        let t = age / self.duration();
        let position = anchor + Vec3::Y * self.height;
        let intensity = self.peak * amount.min(1.);
        (position.is_finite() && intensity > 0.).then_some(PointLight {
            position,
            color: self.color,
            intensity,
            radius: self.radius[0] * (1. - t) + self.radius[1] * t,
        })
    }
}

fn weight(priority: Priority) -> f32 {
    match priority {
        Priority::Ambient => 1.,
        Priority::Minor => 2.,
        Priority::Major => 4.,
        Priority::Critical => 8.,
    }
}

impl Vfx {
    /// Configure transient lights. Start from the active preset's effect light settings.
    pub fn set_effect_light_settings(&mut self, settings: EffectLightSettings) {
        self.effect_settings = settings;
    }

    /// Set the unjittered camera before update. The client does this automatically.
    pub fn set_effect_light_view(&mut self, view_projection: Mat4) {
        self.effect_view = view_projection;
    }

    /// Submit once before each update with a stable, unique event ID and age in seconds.
    pub fn effect_light(
        &mut self,
        id: u64,
        priority: Priority,
        anchor: Vec3,
        age: f32,
        curve: LightCurve,
    ) {
        if self.effect_settings.enabled
            && let Some(light) = curve.sample(anchor, age)
        {
            self.effect_lights
                .queue(u128::from(id), light, weight(priority));
        }
    }

    pub(super) fn advance_lights(&mut self) {
        if self.effect_settings.enabled {
            for &handle in &self.active {
                let instance = self.instances.get(handle).expect("active instance");
                let recipe = definition(&self.recipes, instance.recipe);
                if !recipe.disable_light
                    && let Some(curve) = recipe.light_curve
                    && let Some(at) = instance.resolved
                    && let Some(mut light) = curve.sample(at.position, instance.age)
                {
                    if let Some(elapsed) = instance.released {
                        light.intensity *= (1.
                            - elapsed / recipe.release_seconds().max(f32::EPSILON))
                        .clamp(0., 1.);
                    }
                    let id = (1u128 << 64)
                        | (u128::from(handle.generation()) << 32)
                        | u128::from(handle.slot());
                    self.effect_lights
                        .queue(id, light, weight(instance.priority));
                }
            }
        }
        self.effect_lights
            .advance(self.effect_view, self.effect_settings);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    const CURVE: LightCurve = LightCurve {
        color: [1., 0.5, 0.],
        peak: 8.,
        rise: 1.,
        hold: 2.,
        falloff: 1.,
        radius: [1., 5.],
        height: -1.,
    };

    #[test]
    fn attack_hold_decay_and_height() {
        for (age, expected) in [(0.5, 4.), (1., 8.), (2., 8.), (3.5, 4.)] {
            let light = CURVE.sample(Vec3::Y, age).unwrap();
            assert_eq!(light.position, Vec3::ZERO);
            assert_eq!(light.intensity, expected);
            assert_eq!(light.radius, 1. + age);
        }
        assert!(CURVE.sample(Vec3::ZERO, 4.).is_none());
        let instant = LightCurve {
            rise: 0.,
            falloff: 0.,
            ..CURVE
        };
        assert_eq!(instant.sample(Vec3::ZERO, 0.).unwrap().intensity, 8.);
        assert!(instant.sample(Vec3::ZERO, 2.).is_none());
    }
    #[test]
    fn invalid_curves_are_rejected() {
        for bad in [
            LightCurve { rise: -1., ..CURVE },
            LightCurve {
                falloff: -1.,
                ..CURVE
            },
            LightCurve {
                radius: [1., 0.],
                ..CURVE
            },
            LightCurve {
                height: f32::NAN,
                ..CURVE
            },
        ] {
            assert!(!bad.valid());
        }
    }
}

#[cfg(test)]
#[test]
fn recipe_lights_follow_the_anchor_and_respect_opt_out() {
    use crate::{Anchor, DataPath, FrameTime, RigId, SocketId, Sockets, SpawnParams, Timelines};
    struct NoRig;
    impl Sockets for NoRig {
        fn root(&self, _: RigId) -> Option<glam::Affine3A> {
            None
        }
        fn socket(&self, _: RigId, _: SocketId) -> Option<glam::Affine3A> {
            None
        }
    }
    let recipe = r#"{"recipe":"pulse","anchor":"point","clock":"world","life":1,"priority":"major","layers":[],"disable_light":false,"light_curve":{"color":[1,0,0],"peak":8,"rise":0,"hold":0.2,"falloff":0.5,"radius":[1,2],"height":0.5}}"#;
    let data = |text: String| DataPath::from_bytes("pulse.json", text.into_bytes(), 0);
    for disabled in [false, true] {
        let mut vfx = Vfx::with_capacity(1);
        assert!(
            vfx.load_recipes(&data(recipe.replace("[1,2]", "[1,0]")))
                .is_err()
        );
        vfx.load_recipes(&data(recipe.replace("false", &disabled.to_string())))
            .unwrap();
        let id = vfx.recipe("pulse").unwrap();
        vfx.spawn(id, Anchor::Point(Vec3::ZERO), &SpawnParams::default());
        vfx.update(FrameTime::default(), &Timelines::default(), &NoRig);
        assert_eq!(vfx.effect_lights.lights().count(), 0);
        vfx.set_effect_light_settings(EffectLightSettings {
            enabled: true,
            intensity_scale: 0.5,
            ..Default::default()
        });
        vfx.update(FrameTime::default(), &Timelines::default(), &NoRig);
        let light = vfx.effect_lights.lights().next();
        assert_eq!(light.is_none(), disabled);
        if let Some(light) = light {
            assert_eq!(light.position.y, 0.5);
            assert_eq!(light.intensity, 1.);
        }
    }
}
