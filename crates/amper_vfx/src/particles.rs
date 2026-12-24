//! Particle recipes built in code, for a game that ships no recipe files.

use amper_client_core::Error;
use glam::Vec3;

use crate::recipe::{
    Blend, Clock, Color, Common, Count, Layer, Order, Priority, QuadLayer, Recipe, Scalar,
};
use crate::{MAX_LAYERS, layers::VOLUME_PARTICLES};

/// The most particles one burst or stream layer draws.
pub const LAYER_PARTICLES: u32 = 64;

/// The built-in shape a particle is drawn with when it has no texture.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum ParticleShape {
    /// A soft dot with a bright core.
    Glow,
    /// A thin circle.
    Ring,
    /// A streak, each one turned by a random angle.
    Spark,
    /// A soft mottled puff.
    #[default]
    Dust,
    /// A hard diamond, each one turned by a random angle.
    Shard,
}

/// How particles are composited over the scene.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum ParticleBlend {
    /// Their light is added to the scene: sparks, embers, glints.
    #[default]
    Additive,
    /// They cover the scene by their alpha: dust, smoke, snow against a bright ground.
    Alpha,
}

/// What a particle layer looks like.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct ParticleStyle {
    /// Procedural sprite silhouette used when no texture is specified.
    pub shape: ParticleShape,
    /// A texture registered with [`Vfx::register_texture`](crate::Vfx::register_texture),
    /// drawn instead of `shape`.
    pub texture: Option<String>,
    /// How sprite colors combine with the background.
    pub blend: ParticleBlend,
    /// Linear RGBA. `None` takes the spawn's colour ([`SpawnParams::color`](crate::SpawnParams),
    /// or white without one), so one recipe serves every tint.
    pub color: Option<[f32; 4]>,
    /// Linear RGBA of every second particle.
    pub secondary: Option<[f32; 4]>,
    /// Scene queue of the layer's quads. `None` is [`BASE_QUEUE`](crate::BASE_QUEUE).
    pub queue: Option<i32>,
}

/// Particles thrown from the anchor. They fan out level around the anchor's forward axis
/// (-Z), each lifted by up to half its speed, then follow `gravity` and `drag`.
#[derive(Clone, Debug, PartialEq)]
pub struct Particles {
    /// Shared shading, palette and ordering for these particles.
    pub style: ParticleStyle,
    /// Fewest and most particles; the spawn's seed picks. At most [`LAYER_PARTICLES`].
    pub count: [u32; 2],
    /// Shortest and longest life of a particle, in seconds.
    pub life: [f32; 2],
    /// Slowest and fastest launch speed, in metres per second.
    pub speed: [f32; 2],
    /// Width of the fan in degrees: 360 throws all round.
    pub cone: f32,
    /// Vertical acceleration in metres per second squared: negative falls, positive rises.
    pub gravity: f32,
    /// Linear drag per second. Zero keeps the launch speed.
    pub drag: f32,
    /// Width in metres at the start and the end of a particle's life.
    pub size: [f32; 2],
    /// Seconds after the spawn before the layer starts.
    pub delay: f32,
}

impl Default for Particles {
    fn default() -> Self {
        Self {
            style: ParticleStyle::default(),
            count: [8, 8],
            life: [0.4, 0.7],
            speed: [0.5, 2.0],
            cone: 360.0,
            gravity: 0.0,
            drag: 0.0,
            size: [0.15, 0.0],
            delay: 0.0,
        }
    }
}

/// Particles filling a box around the anchor: falling snow, fog motes, drifting ash. Each
/// one drifts at `velocity` and wraps to the opposite face when it leaves, fading near the
/// faces. Nothing is simulated: a particle's place follows from the seed and the age, so the
/// box is full on its first frame and a paused timeline holds it still.
#[derive(Clone, Debug, PartialEq)]
pub struct VolumeParticles {
    /// Shading and draw order for particles distributed through the box.
    pub style: ParticleStyle,
    /// Half the box's width, height and depth in metres, in the anchor's frame. A zero
    /// makes a sheet on that axis.
    pub half_extents: Vec3,
    /// Particles in the box, at most 1024.
    pub count: u32,
    /// Drift in metres per second.
    pub velocity: Vec3,
    /// Each particle scales `velocity` by a factor between these.
    pub pace: [f32; 2],
    /// Sideways sway in metres, and its cycles per second.
    pub sway: [f32; 2],
    /// Smallest and largest particle width, in metres.
    pub size: [f32; 2],
}

impl Default for VolumeParticles {
    fn default() -> Self {
        Self {
            style: ParticleStyle::default(),
            half_extents: Vec3::ONE,
            count: 64,
            velocity: Vec3::ZERO,
            pace: [0.75, 1.25],
            sway: [0.0, 0.0],
            size: [0.05, 0.1],
        }
    }
}

/// One layer of a [`RecipeDesc`].
#[derive(Clone, Debug, PartialEq)]
pub enum ParticleLayer {
    /// Every particle at once, when the layer starts.
    Burst(
        /// Motion, count and appearance for the simultaneous emission.
        Particles,
    ),
    /// Particles leaving the anchor for as long as the instance lives, each starting over
    /// when its life ends.
    Stream(
        /// Particle settings reused on each emission cycle.
        Particles,
    ),
    /// Particles looping through a box around the anchor.
    Volume(
        /// Box dimensions, drift and appearance for the looping volume.
        VolumeParticles,
    ),
}

/// A recipe built in code and registered with [`Vfx::define_recipe`](crate::Vfx::define_recipe).
/// It spawns, tints and stops like a recipe loaded from a file.
#[derive(Clone, Debug, PartialEq)]
pub struct RecipeDesc {
    /// Seconds a spawned instance lives. A looping recipe ignores it.
    pub life: f32,
    /// The instance lives until [`Vfx::stop`](crate::Vfx::stop), or fades out over `release`
    /// seconds after [`Vfx::release`](crate::Vfx::release): ambient weather, a brazier.
    pub looping: bool,
    /// Seconds a released instance takes to fade out.
    pub release: f32,
    /// Layers in each instance of this recipe. Bursts and streams start after their own delays.
    pub layers: Vec<ParticleLayer>,
}

impl Default for RecipeDesc {
    fn default() -> Self {
        Self {
            life: 1.0,
            looping: false,
            release: 0.09,
            layers: Vec::new(),
        }
    }
}

impl RecipeDesc {
    /// A one-shot of `life` seconds with one burst.
    pub fn burst(life: f32, particles: Particles) -> Self {
        Self {
            life,
            layers: vec![ParticleLayer::Burst(particles)],
            ..Self::default()
        }
    }

    /// A looping recipe that fills a box around its anchor.
    pub fn ambient(particles: VolumeParticles) -> Self {
        Self {
            looping: true,
            layers: vec![ParticleLayer::Volume(particles)],
            ..Self::default()
        }
    }

    pub(crate) fn build(self, name: &str) -> Result<Recipe, Error> {
        let invalid = |what: &str| -> Error { format!("VFX recipe {name}: {what}").into() };
        if name.is_empty() {
            return Err("a VFX recipe needs a name".into());
        }
        if self.layers.is_empty() || self.layers.len() > MAX_LAYERS {
            return Err(invalid("needs between 1 and 32 layers"));
        }
        if !(self.looping || self.life.is_finite() && self.life > 0.0) {
            return Err(invalid("a one-shot needs a positive life"));
        }
        if !(self.release.is_finite() && self.release >= 0.0) {
            return Err(invalid("release must not be negative"));
        }
        let mut layers = Vec::with_capacity(self.layers.len());
        for layer in self.layers {
            layers.push(layer.build().map_err(invalid)?);
        }
        Ok(Recipe {
            light_curve: None,
            disable_light: false,
            tip_socket: None,
            decal_limit: None,
            recipe: name.into(),
            anchor: "point".into(),
            clock: Clock::World,
            // A looping recipe has no end to measure progress against.
            life: if self.looping { 1.0 } else { self.life },
            priority: if self.looping {
                Priority::Ambient
            } else {
                Priority::Minor
            },
            layers,
            draw_order: Order::Default,
            release: Some(self.release),
            state_bound: false,
            looping: self.looping,
        })
    }
}

impl ParticleStyle {
    fn build(self) -> Result<QuadLayer, &'static str> {
        let colors = [self.color, self.secondary];
        if colors
            .iter()
            .flatten()
            .any(|rgba| rgba.iter().any(|channel| !channel.is_finite()))
        {
            return Err("colours must be finite");
        }
        Ok(QuadLayer {
            gpu: None,
            common: Common {
                color: self.color.map_or(Color::Cue, Color::Linear),
                queue: self.queue,
                ..Common::default()
            },
            primitive: Some(
                match self.shape {
                    ParticleShape::Glow => "glow",
                    ParticleShape::Ring => "ring",
                    ParticleShape::Spark => "spark",
                    ParticleShape::Dust => "dust",
                    ParticleShape::Shard => "shard",
                }
                .into(),
            ),
            texture: self.texture,
            secondary: self.secondary.map(Color::Linear),
            blend: match self.blend {
                ParticleBlend::Additive => Blend::Additive,
                ParticleBlend::Alpha => Blend::Alpha,
            },
            ..QuadLayer::default()
        })
    }
}

fn ordered(range: [f32; 2], least: f32) -> bool {
    range[0].is_finite() && range[1].is_finite() && range[0] >= least && range[1] >= range[0]
}

impl ParticleLayer {
    fn build(self) -> Result<Layer, &'static str> {
        match self {
            Self::Burst(particles) => particles.build().map(Layer::Burst),
            Self::Stream(particles) => particles.build().map(Layer::Emitter),
            Self::Volume(particles) => particles.build().map(Layer::Emitter),
        }
    }
}

impl Particles {
    fn build(self) -> Result<QuadLayer, &'static str> {
        if self.count[0] > self.count[1] || self.count[1] > LAYER_PARTICLES {
            return Err("a layer throws at most 64 particles, fewest first");
        }
        if !ordered(self.life, f32::MIN_POSITIVE) {
            return Err("particle life must be positive, shortest first");
        }
        if !ordered(self.speed, 0.0) {
            return Err("particle speed must not be negative, slowest first");
        }
        let scalars = [self.cone, self.gravity, self.drag, self.delay];
        if scalars.iter().any(|value| !value.is_finite())
            || self.drag < 0.0
            || self.delay < 0.0
            || !self
                .size
                .iter()
                .all(|size| size.is_finite() && *size >= 0.0)
        {
            return Err(
                "cone, gravity, drag, delay and size must be finite, and none but gravity negative",
            );
        }
        let mut layer = self.style.build()?;
        layer.common.delay = self.delay;
        layer.count = Some(Count::Range(self.count));
        layer.life = Some(self.life);
        layer.speed = Some(self.speed);
        layer.cone = Some(self.cone);
        layer.gravity = Some(self.gravity);
        layer.drag = Some(self.drag);
        layer.size = Some(Scalar::Curve(vec![
            [0.0, self.size[0]],
            [1.0, self.size[1]],
        ]));
        Ok(layer)
    }
}

impl VolumeParticles {
    fn build(self) -> Result<QuadLayer, &'static str> {
        if self.count > VOLUME_PARTICLES {
            return Err("a volume holds at most 1024 particles");
        }
        if !(self.half_extents.is_finite() && self.half_extents.min_element() >= 0.0) {
            return Err("a volume's half extents must not be negative");
        }
        if !self.velocity.is_finite()
            || !ordered(self.pace, 0.0)
            || !ordered(self.size, 0.0)
            || !self.sway.iter().all(|value| value.is_finite())
        {
            return Err("velocity, pace, sway and size must be finite, smallest first");
        }
        let mut layer = self.style.build()?;
        layer.count = Some(Count::Fixed(self.count));
        layer.volume = Some(self.half_extents.to_array());
        layer.velocity = Some(self.velocity.to_array());
        layer.speed = Some(self.pace);
        layer.sway = Some(self.sway);
        layer.size = Some(Scalar::Curve(vec![
            [0.0, self.size[0]],
            [1.0, self.size[1]],
        ]));
        Ok(layer)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{Anchor, SpawnParams, Vfx, batch::View};
    use amper_client_core::{FrameTime, RigId, SocketId, Sockets, Timelines};
    use amper_render::Preset;
    use glam::{Affine3A, Mat4};

    struct NoRigs;

    impl Sockets for NoRigs {
        fn root(&self, _: RigId) -> Option<Affine3A> {
            None
        }

        fn socket(&self, _: RigId, _: SocketId) -> Option<Affine3A> {
            None
        }
    }

    /// Advances `frames` sixtieths of a second, then places the quads a camera looking
    /// down -Z would draw: origin, tint and whether each adds its light.
    fn run(fx: &mut Vfx, from: u64, frames: u64) -> Vec<(Vec3, [f32; 4], bool)> {
        let mut timelines = Timelines::new(1);
        for index in from..from + frames {
            let frame = FrameTime {
                index,
                now: index as f64 / 60.0,
                dt: 1.0 / 60.0,
                real_dt: 1.0 / 60.0,
                ..Default::default()
            };
            timelines.begin(frame);
            fx.update(frame, &timelines, &NoRigs);
            timelines.end_frame();
        }
        fx.build_quads(&View::new(Mat4::IDENTITY, None), Preset::High);
        fx.batch.placed().collect()
    }

    #[test]
    fn cpu_scatter_uses_the_world_space_birth_pose() {
        let mut fx = Vfx::with_capacity(1);
        let recipe = br#"{
            "recipe":"wake","life":2,"anchor":"point","clock":"world","priority":"minor",
            "layers":[{"burst":{"forward":1,"speed":[0,0],"gpu":{"world_space":true}}},
                      {"emitter":{"count":8,"speed":[0,0],"gpu":{"world_space":true}}}]
        }"#;
        fx.load_recipes(&crate::DataPath::from_bytes(
            "wake.json",
            recipe.as_slice(),
            0,
        ))
        .unwrap();
        let handle = fx.spawn(
            fx.recipe("wake").unwrap(),
            Anchor::Point(Vec3::ZERO),
            &SpawnParams::default(),
        );
        run(&mut fx, 0, 1);
        fx.keep(
            handle,
            Anchor::Velocity {
                pos: Vec3::X * 100.,
                vel: Vec3::X,
            },
            &Default::default(),
        );
        let quads = run(&mut fx, 1, 1);
        assert_eq!(quads.len(), 9);
        assert_eq!(quads[0].0, Vec3::NEG_Z);
        assert!(quads[1..].iter().all(|q| q.0 == Vec3::ZERO));
    }

    #[test]
    fn a_burst_defined_in_code_spreads_from_its_anchor_and_ends_with_its_life() {
        let mut fx = Vfx::with_capacity(4);
        let sparks = Particles {
            style: ParticleStyle {
                shape: ParticleShape::Spark,
                color: Some([1.0, 0.5, 0.1, 1.0]),
                ..Default::default()
            },
            count: [12, 12],
            life: [0.5, 0.5],
            speed: [2.0, 4.0],
            gravity: -9.0,
            ..Default::default()
        };
        let id = fx
            .define_recipe("sparks", RecipeDesc::burst(0.5, sparks))
            .unwrap();
        assert_eq!(fx.recipe("sparks"), Some(id));
        let at = Vec3::new(3.0, 1.0, -2.0);
        fx.spawn(id, Anchor::Point(at), &SpawnParams::default());

        let quads = run(&mut fx, 0, 7);
        assert_eq!(quads.len(), 12);
        for (origin, tint, additive) in &quads {
            let travelled = origin.distance(at);
            assert!((0.1..0.6).contains(&travelled), "{travelled} m in 0.1 s");
            assert_eq!(tint[..3], [1.0, 0.5, 0.1]);
            assert!(additive);
        }
        // Thrown all round, not in a line.
        let spread = quads
            .iter()
            .map(|(origin, ..)| origin.x)
            .fold((f32::INFINITY, f32::NEG_INFINITY), |(low, high), x| {
                (low.min(x), high.max(x))
            });
        assert!(spread.0 < at.x - 0.1 && spread.1 > at.x + 0.1, "{spread:?}");

        assert!(run(&mut fx, 7, 30).is_empty());
        assert_eq!(fx.active_count(), 0);
    }

    #[test]
    fn a_volume_stays_full_inside_its_box_until_it_is_stopped() {
        let mut fx = Vfx::with_capacity(4);
        let half = Vec3::new(4.0, 3.0, 2.0);
        let snow = VolumeParticles {
            style: ParticleStyle {
                blend: ParticleBlend::Alpha,
                ..Default::default()
            },
            half_extents: half,
            count: 300,
            velocity: Vec3::new(0.2, -1.5, 0.0),
            sway: [0.1, 0.5],
            ..Default::default()
        };
        let id = fx.define_recipe("snow", RecipeDesc::ambient(snow)).unwrap();
        let centre = Vec3::new(10.0, 3.0, 0.0);
        let handle = fx.spawn(
            id,
            Anchor::Point(centre),
            &SpawnParams {
                color: Some([0.8, 0.9, 1.0]),
                seed: 7,
                ..Default::default()
            },
        );

        let first = run(&mut fx, 0, 1);
        // Long past the recipe's nominal life, after every flake has wrapped more than once.
        let later = run(&mut fx, 1, 600);
        for quads in [&first, &later] {
            // A flake faded right out at a face is not drawn.
            assert!((270..=300).contains(&quads.len()), "{}", quads.len());
            for (origin, tint, additive) in quads {
                let local = (*origin - centre).abs();
                assert!(local.cmple(half + 0.11).all(), "{local} outside {half}");
                assert_eq!(tint[..3], [0.8, 0.9, 1.0]);
                assert!(!additive);
            }
        }
        // The box is full top to bottom on the first frame, and still is ten seconds on.
        for quads in [&first, &later] {
            let above = quads.iter().filter(|(origin, ..)| origin.y > centre.y);
            assert!((100..=200).contains(&above.count()));
        }
        assert_ne!(first[0].0, later[0].0);

        fx.stop(handle);
        assert!(run(&mut fx, 601, 1).is_empty());
    }

    #[test]
    fn a_recipe_that_cannot_be_drawn_is_refused_by_name() {
        let mut fx = Vfx::with_capacity(1);
        let too_many = Particles {
            count: [1, LAYER_PARTICLES + 1],
            ..Default::default()
        };
        for (desc, why) in [
            (RecipeDesc::default(), "layers"),
            (RecipeDesc::burst(0.0, Particles::default()), "life"),
            (RecipeDesc::burst(1.0, too_many), "64"),
            (
                RecipeDesc::ambient(VolumeParticles {
                    count: 5000,
                    ..Default::default()
                }),
                "1024",
            ),
        ] {
            let error = fx.define_recipe("puff", desc).unwrap_err().to_string();
            assert!(error.contains("puff") && error.contains(why), "{error}");
        }
        assert_eq!(fx.recipe("puff"), None);
    }
}
