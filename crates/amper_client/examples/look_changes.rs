//! Five still scenes that show changes to lamp shadows, mirrored objects, automatic exposure,
//! glow and colour encoding. Build the same file with and without a change to compare pictures.
//!
//! `cargo run -p amper_client --example look_changes -- --shot lamp --out lamp.png`
//!
//! The shots are `lamp`, `mirror`, `exposure`, `glow` and `encoding`. Each one is 1280x720 and
//! uses a fixed clock and no window. Native targets with a GPU adapter only.

#[cfg(target_arch = "wasm32")]
fn main() {}

#[cfg(not(target_arch = "wasm32"))]
fn main() {
    if let Err(error) = native::run() {
        eprintln!("{error}");
        std::process::exit(1);
    }
}

#[cfg(not(target_arch = "wasm32"))]
mod native {
    use amper_client::{
        Error,
        app::{AppConfig, Game, InitCx, PresentCx, SimCx, UiCx},
        assets::{
            Material, Model, Shading,
            terrain::{Manifest, Terrain},
        },
        glam::{Affine3A, Mat4, Quat, Vec3, camera::rh},
        headless::{Gpu, Headless, HeadlessConfig},
        render::{
            Lighting, Look, ModelId, PointLight, PostInput, Preset, RenderSetup, Scene,
            environment::Effects,
            primitives,
            terrain::{self, Landscape},
        },
    };
    use std::{f32::consts::PI, path::PathBuf};

    const USAGE: &str =
        "usage: look_changes --shot <lamp|mirror|exposure|glow|encoding> --out <file.png>";
    const SIZE: [u32; 2] = [1280, 720];

    const BLOCK: ModelId = ModelId(1);
    const BALL: ModelId = ModelId(2);
    const STYLIZED_BALL: ModelId = ModelId(3);
    const PANEL: ModelId = ModelId(4);
    const GROUND: ModelId = ModelId(100);

    /// One grey as an sRGB byte and as the same value in linear light.
    const GREY_BYTE: u8 = 128;
    const GREY: f32 = 0.2159;

    /// The arch: radius of the ring's middle line, height of its centre and number of stones.
    const ARCH_RADIUS: f32 = 1.4;
    const ARCH_BASE: f32 = 2.0;
    const ARCH_STONES: u8 = 9;

    #[derive(Clone, Copy, PartialEq)]
    enum Shot {
        Lamp,
        Mirror,
        Exposure,
        Glow,
        Encoding,
    }

    impl Shot {
        fn parse(name: &str) -> Option<Self> {
            Some(match name {
                "lamp" => Self::Lamp,
                "mirror" => Self::Mirror,
                "exposure" => Self::Exposure,
                "glow" => Self::Glow,
                "encoding" => Self::Encoding,
                _ => return None,
            })
        }

        fn preset(self) -> Preset {
            match self {
                Self::Exposure => Preset::High,
                Self::Glow => Preset::Mobile,
                Self::Lamp | Self::Mirror | Self::Encoding => Preset::Medium,
            }
        }

        /// Exposure needs time to settle. The others are still after the first few frames.
        fn frames(self) -> u32 {
            if self == Self::Exposure { 120 } else { 4 }
        }

        fn lighting(self) -> Lighting {
            let (toward_sun, sun_intensity, ambient) = match self {
                Self::Lamp => (Vec3::Y, 0.0, 0.02),
                Self::Mirror => (Vec3::new(-1.0, 0.9, 0.7), 2.5, 0.12),
                Self::Exposure => (Vec3::Y, 0.0, 0.01),
                Self::Glow => (Vec3::new(-0.5, 1.0, 0.6), 1.5, 0.05),
                // PBR divides by pi and the stylized ball shows its plain colour, so a sun of
                // pi gives all three about the same brightness where they face it.
                Self::Encoding => (Vec3::new(-0.2, 1.0, 0.8), PI, 0.02),
            };
            Lighting {
                sun_intensity,
                ambient: [ambient; 3],
                ..Lighting::default()
            }
            .sun_toward(toward_sun)
        }

        /// What shows where nothing is drawn.
        fn background(self) -> f64 {
            match self {
                Self::Lamp | Self::Exposure => 0.01,
                Self::Mirror | Self::Glow | Self::Encoding => 0.25,
            }
        }

        /// Position of the camera and the point it looks at.
        fn camera(self) -> [Vec3; 2] {
            match self {
                Self::Lamp => [Vec3::new(0.0, 7.0, -7.0), Vec3::new(0.0, 0.0, -1.0)],
                Self::Mirror => [Vec3::new(0.0, 2.6, 9.0), Vec3::new(0.0, 1.6, 0.0)],
                Self::Exposure => [Vec3::new(0.0, 1.6, 3.7), Vec3::new(0.0, 1.4, 0.0)],
                Self::Glow => [Vec3::new(0.0, 2.2, 5.0), Vec3::new(0.0, 0.7, 0.0)],
                Self::Encoding => [Vec3::new(16.0, 2.4, 21.0), Vec3::new(16.0, 0.7, 16.0)],
            }
        }
    }

    struct LookChanges {
        shot: Shot,
        ground: Option<Landscape>,
    }

    impl LookChanges {
        fn new(cx: &mut InitCx<'_>, shot: Shot) -> Result<Self, Error> {
            let setup = &mut *cx.render;
            setup.preset = shot.preset();
            setup.set_lighting(&shot.lighting());
            let level = shot.background();
            setup.set_clear_color([level, level, level, 1.0]);

            setup.register_model(BLOCK, painted(primitives::cuboid(), Shading::Pbr));
            setup.register_model(BALL, painted(primitives::sphere(48, 24), Shading::Pbr));
            setup.register_model(
                STYLIZED_BALL,
                painted(primitives::sphere(48, 24), Shading::Stylized),
            );
            let mut panel = painted(primitives::cuboid(), Shading::Pbr);
            panel.materials[0].emissive = [1.0; 3];
            panel.materials[0].emissive_strength = 8.0;
            setup.register_model(PANEL, panel);
            setup.set_emissive_material(PANEL);

            match shot {
                Shot::Exposure => setup.post.auto_exposure = Some(Default::default()),
                Shot::Glow => {
                    setup.post.input = PostInput::Linear;
                    glow().configure(setup);
                }
                Shot::Lamp | Shot::Mirror | Shot::Encoding => {}
            }
            let ground = if shot == Shot::Encoding {
                Some(grey_terrain(setup)?)
            } else {
                None
            };
            Ok(Self { shot, ground })
        }
    }

    impl Game for LookChanges {
        fn simulate(&mut self, _: &mut SimCx<'_>) {}

        fn present(&mut self, cx: &mut PresentCx<'_>) {
            let [eye, target] = self.shot.camera();
            let aspect = cx.size[0] as f32 / cx.size[1] as f32;
            let view = rh::view::look_at_mat4(eye, target, Vec3::Y);
            let projection = rh::proj::directx::perspective(PI / 3.0, aspect, 0.1, 100.0);
            cx.camera.set_matrices(view, projection);
            match self.shot {
                Shot::Lamp => lamp(cx.scene),
                Shot::Mirror => mirror(cx.scene),
                Shot::Exposure => exposure(cx.scene),
                Shot::Glow => {
                    floor(cx.scene);
                    ball(cx.scene, BALL, Vec3::ZERO);
                    glow().apply(cx.scene, [0.0; 3]);
                }
                Shot::Encoding => {
                    if let Some(ground) = &self.ground {
                        encoding(cx.scene, ground, projection * view, eye);
                    }
                }
            }
        }

        fn ui(&mut self, _: &mut UiCx<'_>) {}
    }

    /// A wall 6 m long with a lamp in front of its middle, seen from the dark side. The wall
    /// reaches 3 m past the lamp both ways, so nearly all the floor behind it belongs in shadow.
    fn lamp(scene: &mut Scene) {
        floor(scene);
        block(
            scene,
            BLOCK,
            Vec3::new(0.0, 0.9, 0.0),
            Vec3::new(6.0, 1.8, 0.1),
        );
        scene.shadowed_point_light(
            1,
            PointLight {
                position: Vec3::new(0.0, 0.8, 0.6),
                color: [1.0, 0.9, 0.75],
                intensity: 12.0,
                radius: 6.0,
            },
        );
    }

    /// An arch on the left and its mirrored copy on the right.
    fn mirror(scene: &mut Scene) {
        floor(scene);
        arch(scene, Affine3A::from_translation(Vec3::new(-2.6, 0.0, 0.0)));
        let copy = Affine3A::from_scale_rotation_translation(
            Vec3::new(-1.0, 1.0, 1.0),
            Quat::IDENTITY,
            Vec3::new(2.6, 0.0, 0.0),
        );
        arch(scene, copy);
    }

    fn arch(scene: &mut Scene, place: Affine3A) {
        let mut stone = |centre: Vec3, turn: Quat, size: Vec3| {
            scene.mesh(BLOCK, place * centred(centre, turn, size), &Look::default());
        };
        for x in [-ARCH_RADIUS, ARCH_RADIUS] {
            let centre = Vec3::new(x, ARCH_BASE * 0.5, 0.0);
            stone(centre, Quat::IDENTITY, Vec3::new(0.5, ARCH_BASE, 0.8));
        }
        // A step on one side tells the arch from its copy.
        let step = Vec3::new(-ARCH_RADIUS - 0.5, 0.4, 0.0);
        stone(step, Quat::IDENTITY, Vec3::new(0.6, 0.8, 0.8));
        let angle = PI / f32::from(ARCH_STONES);
        for i in 0..ARCH_STONES {
            let turn = Quat::from_rotation_z((f32::from(i) + 0.5) * angle);
            let centre = Vec3::Y * ARCH_BASE + turn * Vec3::X * ARCH_RADIUS;
            // A little longer than its part of the ring, so the stones meet on the outside.
            let length = ARCH_RADIUS * angle * 1.2;
            stone(centre, turn, Vec3::new(0.5, length, 0.8));
        }
    }

    /// A closed, dim room of which only the left 60 percent of the picture shows. The bright
    /// panel stands in the hidden part and must not change the exposure.
    fn exposure(scene: &mut Scene) {
        scene.viewport_clip = Some([0.0, 0.0, 0.6, 1.0]);
        let wall = 0.2;
        for (centre, size) in [
            (Vec3::new(0.0, -0.1, 0.0), Vec3::new(8.4, wall, 8.4)),
            (Vec3::new(0.0, 3.1, 0.0), Vec3::new(8.4, wall, 8.4)),
            (Vec3::new(-4.1, 1.5, 0.0), Vec3::new(wall, 3.0, 8.4)),
            (Vec3::new(4.1, 1.5, 0.0), Vec3::new(wall, 3.0, 8.4)),
            (Vec3::new(0.0, 1.5, -4.1), Vec3::new(8.0, 3.0, wall)),
            (Vec3::new(0.0, 1.5, 4.1), Vec3::new(8.0, 3.0, wall)),
        ] {
            block(scene, BLOCK, centre, size);
        }
        block(
            scene,
            PANEL,
            Vec3::new(3.0, 1.5, -3.8),
            Vec3::new(1.6, 2.0, 0.1),
        );
        ball(scene, BALL, Vec3::new(-1.6, 0.0, -1.2));
        scene.light(PointLight {
            position: Vec3::new(-0.8, 2.4, 0.4),
            color: [1.0; 3],
            intensity: 1.5,
            radius: 9.0,
        });
    }

    /// The same grey three times: a PBR ball, a stylized ball and PBR terrain below them.
    fn encoding(scene: &mut Scene, ground: &Landscape, view_projection: Mat4, eye: Vec3) {
        ground.draw(scene, view_projection, eye);
        ball(scene, BALL, Vec3::new(15.0, 0.0, 16.0));
        ball(scene, STYLIZED_BALL, Vec3::new(17.0, 0.0, 16.0));
    }

    fn glow() -> Effects {
        Effects {
            glow: 0.5,
            ..Effects::default()
        }
    }

    fn floor(scene: &mut Scene) {
        let size = Vec3::new(40.0, 0.2, 40.0);
        block(scene, BLOCK, Vec3::new(0.0, -0.1, 0.0), size);
    }

    /// A ball 1.4 m across that stands on `position`.
    fn ball(scene: &mut Scene, model: ModelId, position: Vec3) {
        let place =
            Affine3A::from_scale_rotation_translation(Vec3::splat(1.4), Quat::IDENTITY, position);
        scene.mesh(model, place, &Look::default());
    }

    fn block(scene: &mut Scene, model: ModelId, centre: Vec3, size: Vec3) {
        let place = centred(centre, Quat::IDENTITY, size);
        scene.mesh(model, place, &Look::default());
    }

    /// Places the unit box, which stands on its origin, by its centre.
    fn centred(centre: Vec3, turn: Quat, size: Vec3) -> Affine3A {
        let base = centre - turn * Vec3::Y * (size.y * 0.5);
        Affine3A::from_scale_rotation_translation(size, turn, base)
    }

    fn painted(mut model: Model, shading: Shading) -> Model {
        model.materials = vec![Material {
            shading,
            base_color: [GREY, GREY, GREY, 1.0],
            metallic: 0.0,
            ..Material::default()
        }];
        model.meshes[0].primitives[0].material = Some(0);
        model
    }

    /// Flat ground, 32 m along each side from the origin, with one plain grey layer.
    fn grey_terrain(setup: &mut RenderSetup) -> Result<Landscape, Error> {
        let field: Terrain = Manifest {
            heightmap: "height".into(),
            spacing: 1.0,
            elevation: [0.0, 0.0],
            splats: vec!["weights".into()],
            layers: vec!["grey".into()],
            tile_metres: 4.0,
            periods: Vec::new(),
            strokes: Vec::new(),
            detail: Vec::new(),
        }
        .load(|name| match name {
            "height" => png(33, png::ColorType::Grayscale, &[0]),
            "weights" => png(32, png::ColorType::Rgba, &[255, 0, 0, 0]),
            _ => {
                let pixel = [GREY_BYTE, GREY_BYTE, GREY_BYTE, 128];
                png(32, png::ColorType::Rgba, &pixel)
            }
        })?;
        Ok(Landscape::register(
            setup,
            &field,
            GROUND,
            terrain::Shading::Pbr,
            false,
        ))
    }

    /// A square PNG of one colour.
    fn png(side: u32, color: png::ColorType, pixel: &[u8]) -> Result<Vec<u8>, Error> {
        let mut bytes = Vec::new();
        let mut encoder = png::Encoder::new(&mut bytes, side, side);
        encoder.set_color(color);
        encoder.set_depth(png::BitDepth::Eight);
        let mut writer = encoder.write_header()?;
        writer.write_image_data(&pixel.repeat((side * side) as usize))?;
        writer.finish()?;
        Ok(bytes)
    }

    fn arguments() -> Option<(Shot, PathBuf)> {
        let (mut shot, mut out) = (None, None);
        let mut args = std::env::args_os().skip(1);
        while let Some(flag) = args.next() {
            let value = args.next()?;
            match flag.to_str()? {
                "--shot" => shot = Some(Shot::parse(value.to_str()?)?),
                "--out" => out = Some(PathBuf::from(value)),
                _ => return None,
            }
        }
        Some((shot?, out?))
    }

    pub fn run() -> Result<(), Error> {
        let (shot, out) = arguments().ok_or(USAGE)?;
        let config = HeadlessConfig {
            app: AppConfig {
                title: "Amper Look Changes",
                settings_key: "amper-look-changes",
                ..AppConfig::default()
            },
            gpu: Gpu::Any,
            size: SIZE,
            step_seconds: 1.0 / 60.0,
            ..HeadlessConfig::default()
        };
        let mut client = Headless::new(config, |cx| LookChanges::new(cx, shot))?;
        for _ in 0..shot.frames() {
            client.try_step()?;
        }
        client.try_screenshot()?.save_png(&out)?;
        println!("wrote {}", out.display());
        Ok(())
    }
}
