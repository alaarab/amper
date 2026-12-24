//! A shareable environment. Resolve a camera override before configuring its view.
use crate::{
    Ao, RenderSetup, Scene, Tonemapper,
    sky::{SkyAsset, Source},
};
use serde::{Deserialize, Serialize};
use std::sync::Arc;

/// Shareable sky and effects resource for a world or camera.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Environment {
    /// Sky asset used to build the background source.
    pub background: SkyAsset,
    /// Lighting and post-processing choices applied to this view.
    #[serde(default)]
    pub effects: Effects,
}

/// Default environment used by cameras without their own override.
#[derive(Clone, Debug)]
pub struct WorldEnvironment {
    /// Shared sky and effects for the world.
    pub environment: Arc<Environment>,
}
impl WorldEnvironment {
    /// Selects the camera override when supplied, otherwise borrowing the world default.
    pub fn resolve<'a>(&'a self, camera: Option<&'a Environment>) -> &'a Environment {
        camera.unwrap_or(&self.environment)
    }
}

/// Per-view lighting and image controls shared by setup and frame submission.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Effects {
    /// Ambient lighting multiplier from 0 to 4.
    pub ambient_energy: f32,
    /// Whether surfaces reflect the sky, including [`Reflections::sky`](crate::Reflections::sky).
    /// Local reflection probes and screen-space hits stay.
    pub reflected_light: bool,
    /// Curve used to map scene brightness into display colours.
    pub tonemapper: Tonemapper,
    /// Manual compensation from −12 to 12 stops. Each additional stop doubles exposure.
    pub exposure_ev: f32,
    /// Request automatic exposure metering during setup.
    pub auto_exposure: bool,
    /// Bloom intensity from 0 to 1, with zero disabling bloom during setup.
    pub glow: f32,
    /// Screen-space ambient occlusion algorithm requested during setup.
    pub ao: Ao,
    /// Enable screen-space reflection tracing on supported backends.
    pub ssr: bool,
    /// Request a short diffuse bounce when using GTAO.
    pub ssil: bool,
    /// Reserved for the probe and distance-field GI backends.
    pub gi: bool,
    /// Reserved request for signed distance field global illumination.
    pub sdfgi: bool,
    /// None inherits the scene medium. Zero disables aerial perspective.
    pub fog_density: Option<f32>,
    /// Requests volumetric integration for an existing fog medium. This flag alone does
    /// not create one.
    pub volumetric_fog: bool,
    /// Image brightness multiplier from 0 to 4.
    pub brightness: f32,
}
impl Default for Effects {
    fn default() -> Self {
        Self {
            ambient_energy: 1.,
            reflected_light: true,
            tonemapper: Tonemapper::Legacy,
            exposure_ev: 0.,
            auto_exposure: false,
            glow: 0.,
            ao: Ao::Off,
            ssr: false,
            ssil: false,
            gi: false,
            sdfgi: false,
            fog_density: None,
            volumetric_fog: true,
            brightness: 1.,
        }
    }
}
impl Effects {
    /// Validate authored values before allocating passes or submitting a frame.
    pub fn validate(self) -> Result<(), &'static str> {
        for (name, value, range) in [
            ("ambient energy", self.ambient_energy, 0.0..=4.0),
            ("exposure EV", self.exposure_ev, -12.0..=12.0),
            ("glow", self.glow, 0.0..=1.0),
            (
                "fog density",
                self.fog_density.unwrap_or_default(),
                0.0..=0.2,
            ),
            ("brightness", self.brightness, 0.0..=4.0),
        ] {
            if !range.contains(&value) {
                return Err(name);
            }
        }
        Ok(())
    }

    /// Apply allocation and pipeline choices before constructing the renderer.
    pub fn configure(self, setup: &mut RenderSetup) {
        let post = &mut setup.post;
        setup.volumetric_fog = self.volumetric_fog;
        post.tonemapper = self.tonemapper;
        post.exposure_ev = self.exposure_ev;
        post.auto_exposure = self.auto_exposure.then(Default::default);
        post.bloom = (self.glow > 0.).then(|| crate::BloomSettings {
            intensity: self.glow,
            ..Default::default()
        });
        post.ao = self.ao;
        post.ssao = (self.ao != Ao::Off).then(Default::default);
        post.ssgi = self.ssil && self.ao == Ao::Gtao;
        if self.ssr || setup.reflections.is_some() {
            setup.reflections.get_or_insert_default().screen_space = self.ssr;
        }
        if let Some(density) = self.fog_density {
            setup.fog.get_or_insert_default().density = density;
        }
    }
    /// Stores these effects on the scene and applies any fog density override with the supplied
    /// ambient colour.
    pub fn apply(self, scene: &mut Scene, ambient: crate::Rgb) {
        scene.environment = Some(self);
        if let Some(density) = self.fog_density {
            if density > 0. {
                scene.set_fog_medium(density, ambient);
            } else {
                scene.skip_fog();
            }
        }
    }
}
impl Environment {
    /// Use a cached source loaded from this resource's background.
    pub fn submit(
        &self,
        scene: &mut Scene,
        source: &Source,
        light: &mut crate::DirectionalLight,
        ambient: crate::Rgb,
    ) {
        scene.set_sky(source);
        self.background.apply_hour(light);
        self.effects.apply(scene, ambient);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn camera_override_is_local_and_round_trips() {
        let world = WorldEnvironment {
            environment: Arc::new(Environment {
                background: SkyAsset {
                    sky: Default::default(),
                    hour: Some(16),
                },
                effects: Effects::default(),
            }),
        };
        let mut camera = world.resolve(None).clone();
        camera.effects.ao = Ao::Gtao;
        camera.effects.ssil = true;
        camera.effects.ssr = true;
        camera.effects.glow = 0.2;
        let mut setup = RenderSetup::default();
        world.resolve(Some(&camera)).effects.configure(&mut setup);
        assert!(setup.post.ssgi && setup.reflections.unwrap().screen_space);
        assert_eq!(setup.post.bloom.unwrap().intensity, 0.2);
        assert_eq!(world.resolve(None).effects, Effects::default());
        let bytes = serde_json::to_vec_pretty(&camera).unwrap();
        assert_eq!(
            serde_json::from_slice::<Environment>(&bytes).unwrap(),
            camera
        );
    }
}
