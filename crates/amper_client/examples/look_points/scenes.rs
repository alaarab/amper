use amper_assets::{Material, Shading};
use amper_client::{
    Error,
    app::{Game, InitCx, PresentCx, SimCx, UiCx},
    glam::{Affine3A, Quat, Vec3, camera::rh},
    render::{
        Ao, BloomSettings, DirectionalLight, FogSettings, FrameInputs, LightingFrame, Look,
        MaterialModule, ModelId, PointLight, PostInput, Preset, Reflections, Scene, ShadowSettings,
        SsaoNormals, SsaoSettings, Tonemapper, primitives, sky,
    },
    settings::QualityPreset,
};

#[path = "../reference/models.rs"]
#[allow(dead_code)]
mod models;
use amper_client::render as amper_render;

const FLOOR: u32 = 1;
const BOX: u32 = 2;
const ROUND: u32 = 3;
const BALL: u32 = 4;
const LAMP: u32 = 5;
const BRICK: u32 = 6;
const INKED: u32 = 7;
const HAIR: u32 = 0x201;
const LINEN: u32 = 0x202;
const DENIM: u32 = 0x203;
const WOOL: u32 = 0x204;
const LEAF: u32 = 8;
const GLOSS: u32 = 10;

/// What a scene is there to judge.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Point {
    Occlusion,
    Edges,
    Shadows,
    Room,
    Gloss,
    Mist,
    Glow,
    Gradient,
    Texture,
    Outline,
    Foliage,
    Hair,
    Cloth,
    Drawn,
}

impl Point {
    pub const ALL: [Self; 14] = [
        Self::Occlusion,
        Self::Edges,
        Self::Shadows,
        Self::Room,
        Self::Gloss,
        Self::Mist,
        Self::Glow,
        Self::Gradient,
        Self::Texture,
        Self::Outline,
        Self::Foliage,
        Self::Hair,
        Self::Cloth,
        Self::Drawn,
    ];
    pub fn name(self) -> &'static str {
        match self {
            Self::Occlusion => "occlusion",
            Self::Edges => "edges",
            Self::Shadows => "shadows",
            Self::Room => "room",
            Self::Gloss => "gloss",
            Self::Mist => "mist",
            Self::Glow => "glow",
            Self::Gradient => "gradient",
            Self::Texture => "texture",
            Self::Outline => "outline",
            Self::Foliage => "foliage",
            Self::Hair => "hair",
            Self::Cloth => "cloth",
            Self::Drawn => "drawn",
        }
    }
    pub fn named(name: &str) -> Result<Self, Error> {
        Self::ALL
            .into_iter()
            .find(|p| p.name() == name)
            .ok_or_else(|| format!("unknown point {name}").into())
    }
}

/// Options that a run can compare with the plain scene.
pub const SWITCHES: [&str; 14] = [
    "ssao",
    "gtao",
    "taa",
    "contact",
    "round-shadows",
    "sun-size",
    "soft-cutouts",
    "weave",
    "stylised",
    "ink",
    "upscale",
    "smooth-ao",
    "smooth-edges",
    "dither",
];

#[derive(Clone, Copy, Default)]
pub struct Switches([bool; SWITCHES.len()]);

impl Switches {
    pub fn parse(list: &str) -> Result<Self, Error> {
        let mut on = Self::default();
        for name in list.split(',') {
            let at = SWITCHES
                .iter()
                .position(|&s| s == name)
                .ok_or_else(|| format!("unknown switch {name}"))?;
            on.0[at] = true;
        }
        Ok(on)
    }
    fn on(self, name: &str) -> bool {
        SWITCHES.iter().zip(self.0).any(|(&s, on)| on && s == name)
    }
}

pub struct Points {
    point: Point,
    sky: sky::Source,
    frame: u32,
}

fn paint(id: u32, cx: &mut InitCx<'_>, color: [f32; 3], roughness: f32, metallic: f32, glow: f32) {
    let mut model = match id {
        FLOOR | BOX => primitives::cuboid(),
        ROUND | INKED => primitives::cylinder(40),
        _ => primitives::sphere(48, 32),
    };
    model.materials.push(Material {
        shading: Shading::Pbr,
        base_color: [color[0], color[1], color[2], 1.],
        roughness,
        metallic,
        emissive: color,
        emissive_strength: glow,
        ..Default::default()
    });
    model.meshes[0].primitives[0].material = Some(0);
    cx.render.register_model(ModelId(id), model);
}

/// A unit square on the ground that shows one repeat of a texture.
fn tile() -> amper_assets::Model {
    let corner = |x: f32, z: f32| {
        amper_assets::Vertex::with_tangent(
            Vec3::new(x - 0.5, 0., z - 0.5),
            Vec3::Y,
            Vec3::X.extend(1.),
            amper_client::glam::Vec2::new(x, z),
            [0; 4],
            [0; 4],
        )
    };
    primitives::model(
        vec![
            corner(0., 0.),
            corner(0., 1.),
            corner(1., 1.),
            corner(1., 0.),
        ],
        vec![0, 1, 2, 0, 2, 3],
    )
}

/// Strands on a clear card, drawn as streaks that thin out towards the tips.
fn strands() -> amper_assets::Texture {
    const SIDE: u32 = 512;
    let mut rgba = Vec::with_capacity((SIDE * SIDE * 4) as usize);
    for y in 0..SIDE {
        for x in 0..SIDE {
            let along = y as f32 / SIDE as f32;
            let across = x as f32 / SIDE as f32 * 34. + 0.5 * (along * 5.).sin();
            let id = across.floor();
            let seed = (id * 12.9898).sin().abs() * 43.758;
            let tip = 0.72 + 0.28 * seed.fract();
            let width = 0.42 * (1. - (along / tip).powi(4)).max(0.);
            let edge = (width - (across - id - 0.5).abs()) * SIDE as f32 / 34.;
            let shade = 0.55 + 0.45 * (seed * 7.).fract();
            let c = |v: f32| (255. * v * shade) as u8;
            rgba.extend([
                c(0.62),
                c(0.40),
                c(0.24),
                (255. * (edge + 0.5).clamp(0., 1.)) as u8,
            ]);
        }
    }
    let mut texture = amper_assets::Texture {
        name: "strands".into(),
        usage: amper_assets::TextureUsage::Color,
        format: amper_assets::TextureFormat::Rgba8Srgb,
        mips: vec![amper_assets::Mip {
            width: SIDE,
            height: SIDE,
            bytes: rgba,
        }],
    };
    texture.generate_mips();
    texture
}

/// A curtain one unit wide and high that hangs in folds.
fn drape() -> amper_assets::Model {
    const N: u16 = 96;
    let at = |u: f32, w: f32| {
        let deep = 0.035 + 0.05 * w;
        let fold = (u * 19. + 0.8 * (w * 3.).sin()).sin() + 0.35 * (u * 41. + w * 2.).sin();
        Vec3::new(u - 0.5, 1. - w, deep * fold)
    };
    let mut vertices = Vec::new();
    let mut indices = Vec::new();
    for j in 0..=N {
        for i in 0..=N {
            let (u, w) = (f32::from(i) / f32::from(N), f32::from(j) / f32::from(N));
            let e = 1e-3;
            let along = (at(u + e, w) - at(u - e, w)).normalize();
            let down = (at(u, w + e) - at(u, w - e)).normalize();
            vertices.push(amper_assets::Vertex::with_tangent(
                at(u, w),
                down.cross(along).normalize(),
                along.extend(1.),
                amper_client::glam::Vec2::new(u, w),
                [0; 4],
                [0; 4],
            ));
            if i < N && j < N {
                let a = j * (N + 1) + i;
                let b = a + N + 1;
                indices.extend([a, b, b + 1, a, b + 1, a + 1]);
            }
        }
    }
    primitives::model(vertices, indices)
}

/// A hanging card, one unit wide and high.
fn card() -> amper_assets::Model {
    let corner = |x: f32, y: f32| {
        amper_assets::Vertex::with_tangent(
            Vec3::new(x - 0.5, -y, 0.),
            Vec3::Z,
            Vec3::NEG_Y.extend(1.),
            amper_client::glam::Vec2::new(x, y),
            [0; 4],
            [0; 4],
        )
    };
    primitives::model(
        vec![
            corner(0., 0.),
            corner(0., 1.),
            corner(1., 1.),
            corner(1., 0.),
        ],
        vec![0, 1, 2, 0, 2, 3],
    )
}

fn put(s: &mut Scene, id: u32, at: Vec3, size: Vec3, turn: Quat) {
    s.mesh(
        ModelId(id),
        Affine3A::from_scale_rotation_translation(size, turn, at),
        &Look::default(),
    );
}

impl Points {
    pub fn new(
        cx: &mut InitCx<'_>,
        point: Point,
        preset: Preset,
        on: Switches,
        timing: bool,
    ) -> Result<Self, Error> {
        cx.render.preset = preset;
        cx.settings.display.set_preset(match preset {
            Preset::Mobile => QualityPreset::Mobile,
            Preset::Medium => QualityPreset::Low,
            _ => QualityPreset::High,
        });
        cx.render.profile_passes = timing;
        // Keep radiance linear up to the common curve.
        cx.render.stock_material = Some(|mut module: MaterialModule| {
            module.source = module
                .source
                .replace("linear_to_display(radiance)", "radiance")
                .into();
            module
        });
        cx.render.post.input = PostInput::Linear;
        cx.render.post.tonemapper = Tonemapper::Aces;
        cx.render.post.exposure_ev = if matches!(point, Point::Room | Point::Gradient) {
            -0.6
        } else {
            -1.7
        };
        if on.on("ssao") || on.on("gtao") {
            cx.render.post.ssao = Some(SsaoSettings {
                radius: 0.6,
                ..Default::default()
            });
            cx.render.ssao_normals = SsaoNormals::DepthMedium;
            if on.on("gtao") {
                cx.render.post.ao = Ao::Gtao;
            }
        }
        // The display settings of the host would otherwise pick the method.
        cx.settings.display.quality.ao = None;
        let mut shadows = ShadowSettings::for_preset(preset);
        shadows.round_edges = on.on("round-shadows");
        if on.on("sun-size") {
            shadows.sun_radius = 0.03;
        }
        cx.render.set_shadow_settings(preset, shadows);
        if on.on("contact") {
            cx.render.contacts = Some(amper_render::ContactSettings::for_preset(preset, 0.4));
        }
        cx.render.post.smooth_ao = on.on("smooth-ao");
        cx.render.post.smooth_edges = on.on("smooth-edges");
        cx.render.post.dither = on.on("dither");
        cx.render.camera_effects.taa = on.on("taa");
        cx.render.camera_effects.spatial_upscale = on.on("upscale");
        if point == Point::Glow {
            cx.render.post.bloom = Some(BloomSettings::default());
        }
        if point == Point::Gloss {
            cx.render.reflections = Some(Reflections {
                screen_space: true,
                strength: 0.3,
                ..Default::default()
            });
        }
        if point == Point::Mist {
            cx.render.fog = Some(FogSettings {
                density: 0.09,
                height_falloff: 0.7,
                ambient: Vec3::new(0.3, 0.36, 0.45),
                ..Default::default()
            });
            cx.render.volumetric_fog = true;
        }
        paint(FLOOR, cx, [0.3, 0.28, 0.25], 0.85, 0., 0.);
        paint(BOX, cx, [0.4, 0.33, 0.25], 0.7, 0., 0.);
        paint(ROUND, cx, [0.12, 0.22, 0.34], 0.6, 0., 0.);
        paint(BALL, cx, [0.45, 0.12, 0.07], 0.5, 0., 0.);
        paint(LAMP, cx, [1., 0.62, 0.25], 0.5, 0., 9.);
        for i in 0..6 {
            paint(GLOSS + i, cx, [0.9, 0.85, 0.78], i as f32 / 5., 1., 0.);
        }
        cx.render
            .register_model(ModelId(BRICK), models::finish(tile(), "brick")?);
        cx.render.register_model(ModelId(LEAF), primitives::cone(4));
        cx.render
            .set_material_module(ModelId(LEAF), primitives::lit_material_shadowed([1.; 3]));
        paint(INKED, cx, [0.75, 0.5, 0.3], 0.9, 0., 0.);
        cx.render.set_material_module(
            ModelId(INKED),
            MaterialModule::stock_opaque().with_screen_outline(1.5, [0.02, 0.02, 0.03]),
        );
        cx.render.smooth_cutouts = on.on("soft-cutouts");
        let mut hair = card();
        hair.textures.push(strands());
        hair.materials.push(Material {
            shading: Shading::Pbr,
            base_color_texture: Some(amper_assets::TextureRef {
                texture: 0,
                uv_set: 0,
                wrap: [amper_assets::Wrap::Clamp; 2],
                min_filter: None,
                mag_filter: None,
            }),
            alpha: amper_assets::AlphaMode::Mask(0.5),
            double_sided: true,
            roughness: 0.42,
            metallic: 0.,
            lobes: amper_assets::Lobes {
                anisotropy: 0.9,
                ..Default::default()
            },
            ..Default::default()
        });
        hair.meshes[0].primitives[0].material = Some(0);
        cx.render.register_model(ModelId(HAIR), hair);
        for (id, color, twill, threads) in [
            (LINEN, [0.62, 0.55, 0.42], false, 150.),
            (DENIM, [0.10, 0.17, 0.36], true, 190.),
            (WOOL, [0.42, 0.05, 0.07], false, 90.),
        ] {
            let mut model = drape();
            model.materials.push(Material {
                shading: Shading::Pbr,
                base_color: [color[0], color[1], color[2], 1.],
                roughness: 0.85,
                metallic: 0.,
                lobes: if on.on("weave") {
                    amper_assets::Lobes {
                        weave: 0.6,
                        weave_threads: threads,
                        twill,
                        sheen: 0.7,
                        ..Default::default()
                    }
                } else {
                    Default::default()
                },
                ..Default::default()
            });
            model.meshes[0].primitives[0].material = Some(0);
            cx.render.register_model(ModelId(id), model);
        }
        if point == Point::Drawn {
            super::drawn::register(cx, on.on("stylised"), on.on("ink"));
        }
        let night = matches!(point, Point::Room | Point::Gradient);
        let k = if night { 0.02 } else { 1. };
        let sky = sky::Sky::Procedural {
            zenith: Vec3::new(0.12, 0.25, 0.55) * k,
            horizon: Vec3::new(0.55, 0.6, 0.68) * k,
            ground: Vec3::new(0.12, 0.11, 0.1) * k,
            radius_degrees: 2.,
        };
        Ok(Self {
            point,
            sky: sky.load(|_| unreachable!())?,
            frame: 0,
        })
    }

    fn draw(&self, s: &mut Scene, t: f32) -> (Vec3, Vec3, f32) {
        let q = Quat::IDENTITY;
        let v = Vec3::new;
        if self.point != Point::Texture {
            put(s, FLOOR, v(0., -0.2, 0.), v(60., 0.2, 60.), q);
        }
        match self.point {
            Point::Occlusion | Point::Shadows => {
                for i in 0..7 {
                    let x = (i as f32 - 3.) * 1.5;
                    let turn = Quat::from_rotation_y(i as f32 * 0.7);
                    put(
                        s,
                        BOX,
                        v(x, 0., -1.5),
                        v(0.9, 0.5 + 0.35 * i as f32, 0.9),
                        turn,
                    );
                    put(s, ROUND, v(x + 0.5, 0., 0.3), v(0.5, 1.1, 0.5), q);
                    put(s, BALL, v(x, 0.0, 1.6), Vec3::splat(0.7), q);
                    put(s, BOX, v(x - 0.4, 0., 0.9), v(0.12, 0.9, 0.12), turn);
                }
                put(s, BOX, v(0., 0., -3.4), v(12., 3.2, 0.4), q);
                (v(0., 6.5, 8.5), v(0., 0.4, -0.4), 0.7)
            }
            Point::Edges => {
                let turn = Quat::from_rotation_y(0.2 + t * 0.12);
                for i in 0..24 {
                    let x = (i as f32 - 11.5) * 0.42;
                    let at = turn * v(x, 0., -1.);
                    put(s, BOX, at, v(0.035, 2.6, 0.035), turn);
                    put(s, BOX, turn * v(x, 0.7, 2.), v(0.03, 0.03, 3.), turn);
                }
                for i in 0..5 {
                    let x = (i as f32 - 2.) * 2.;
                    let lean = Quat::from_rotation_z(0.06 + 0.12 * i as f32);
                    put(s, ROUND, v(x, 0., 0.6), v(0.3, 1.9, 0.3), lean);
                }
                put(s, BOX, v(0., 0., -4.), v(14., 4., 0.4), q);
                (v(0., 3.4, 8.), v(0., 1., 0.), 0.7)
            }
            Point::Room | Point::Gradient => {
                put(s, FLOOR, v(0., 0., -4.), v(14., 6., 0.3), q);
                put(s, FLOOR, v(-7., 0., 0.), v(0.3, 6., 14.), q);
                put(s, FLOOR, v(7., 0., 0.), v(0.3, 6., 14.), q);
                let dim = self.point == Point::Gradient;
                let lamps = if dim { 1 } else { 3 };
                for i in 0..lamps {
                    let x = (i as f32 - (lamps - 1) as f32 * 0.5) * 4.;
                    let at = v(x, 2.6, -2.6);
                    put(s, LAMP, at - Vec3::Y * 0.08, Vec3::splat(0.16), q);
                    s.shadowed_point_light(
                        i as u64 + 1,
                        PointLight {
                            position: at,
                            color: [1., 0.62, 0.3],
                            intensity: if dim { 1.2 } else { 14. },
                            radius: 11.,
                        },
                    );
                    if !dim {
                        put(s, BOX, v(x + 0.8, 0., -1.), v(1., 0.8, 1.), q);
                        put(s, ROUND, v(x - 0.9, 0., -0.6), v(0.4, 1.6, 0.4), q);
                    }
                }
                (v(0., 2.6, 6.5), v(0., 1.8, -2.), 0.8)
            }
            Point::Gloss => {
                for i in 0..6 {
                    let x = (i as f32 - 2.5) * 1.5;
                    put(s, GLOSS + i, v(x, 0., 0.), Vec3::splat(1.2), q);
                    for k in 0..14 {
                        let at = v(x - 0.6 + k as f32 * 0.09, 0., 1.6);
                        put(s, GLOSS + i, at, Vec3::splat(0.08), q);
                    }
                }
                put(s, GLOSS + 1, v(0., 0., -3.), v(12., 0.02, 3.), q);
                put(s, BOX, v(0., 0., -3.), v(9., 1.6, 0.4), q);
                (v(0.4 * t.sin(), 3., 7.), v(0., 0.5, 0.), 0.7)
            }
            Point::Mist => {
                for i in 0..40 {
                    let a = i as f32 * 2.4;
                    let r = 3. + i as f32 * 0.6;
                    let at = v(a.cos() * r, 0., -6. - a.sin() * r * 0.7);
                    put(s, ROUND, at, v(0.5, 4. + (i % 5) as f32, 0.5), q);
                }
                (v(0., 2.4, 9.), v(0., 2.2, -4.), 0.8)
            }
            Point::Glow => {
                for i in 0..9 {
                    let x = (i as f32 - 4.) * 1.1;
                    put(
                        s,
                        LAMP,
                        v(x, 0.5, 0.),
                        Vec3::splat(0.04 + 0.05 * i as f32),
                        q,
                    );
                }
                put(s, BOX, v(0., 0., -1.5), v(11., 2.4, 0.3), q);
                (v(0., 2., 7.), v(0., 1., 0.), 0.7)
            }
            Point::Texture => {
                for x in -12..12 {
                    for z in -30..4 {
                        put(
                            s,
                            BRICK,
                            v(x as f32 * 2., 0., z as f32 * 2.),
                            v(2., 1., 2.),
                            q,
                        );
                    }
                }
                (v(0., 1.6, 7.), v(0., 0.8, 0.), 0.8)
            }
            Point::Outline => {
                for i in 0..28 {
                    let x = (i % 7) as f32 * 1.4 - 4.2;
                    let z = (i / 7) as f32 * 1.5 - 3.;
                    let lean = Quat::from_rotation_z(0.25 * (i as f32 + t).sin());
                    put(s, INKED, v(x, 0., z), v(0.6, 0.9, 0.6), lean);
                    put(s, INKED, v(x, 0.9, z), v(0.36, 0.36, 0.36), lean);
                }
                (v(0., 7., 9.), v(0., 0.3, -0.4), 0.7)
            }
            Point::Foliage => {
                for i in 0..1600 {
                    let a = i as f32 * 2.399963;
                    let r = (i as f32).sqrt() * 0.13;
                    let at = v(a.cos() * r, 0., a.sin() * r);
                    let bend = 0.22 * (t * 1.7 + at.x * 0.8 + at.z * 0.5).sin();
                    s.mesh(
                        ModelId(LEAF),
                        Affine3A::from_scale_rotation_translation(
                            v(0.07, 0.55 + 0.25 * (i as f32 * 1.7).sin(), 0.03),
                            Quat::from_rotation_z(bend) * Quat::from_rotation_y(a),
                            at,
                        ),
                        &Look {
                            color: [0.16, 0.34 + 0.1 * a.sin(), 0.07],
                            ..Default::default()
                        },
                    );
                }
                (v(0., 2.6, 5.6), v(0., 0.3, 0.), 0.7)
            }
            Point::Hair => {
                // Heads of hair near, at game distance and far, from cards in three layers.
                for (at, size) in [
                    (v(-0.42, 1.62, 2.9), 0.62),
                    (v(0.62, 1.62, 1.2), 0.62),
                    (v(2.3, 1.7, -4.), 0.62),
                    (v(-2.6, 1.8, -9.), 0.62),
                ] {
                    put(s, BALL, at - v(0., 0.36, 0.), Vec3::splat(0.36), q);
                    for i in 0..42 {
                        let layer = (i % 3) as f32;
                        let turn = Quat::from_rotation_y(i as f32 * 0.4488 + layer * 0.15)
                            * Quat::from_rotation_x(-0.32 - 0.1 * layer + 0.03 * (t * 2.).sin());
                        let out = Quat::from_rotation_y(i as f32 * 0.4488 + layer * 0.15)
                            * v(0., 0.02 * layer, 0.12 + 0.02 * layer);
                        put(s, HAIR, at + out, v(0.17, size + 0.05 * layer, 1.), turn);
                    }
                }
                (v(0., 1.5, 5.2), v(0.1, 1.32, 0.), 0.5)
            }
            Point::Drawn => {
                for (x, yaw) in [(-0.95, 0.63), (0., 0.), (0.95, -0.63)] {
                    super::drawn::bust(s, v(x, 1.45, 0.), yaw);
                }
                (v(0., 1.5, 3.4), v(0., 1.35, 0.), 0.5)
            }
            Point::Cloth => {
                for (i, id) in [LINEN, DENIM, WOOL].into_iter().enumerate() {
                    let x = (i as f32 - 1.) * 1.05;
                    let turn = Quat::from_rotation_y(0.3 * (t * 0.8).sin());
                    put(s, id, v(x, 0.02, 1.4), Vec3::splat(0.95), turn);
                    put(s, id, v(x * 1.4, 0.02, -2.4), Vec3::splat(0.95), turn);
                    put(s, id, v(x * 2.4, 0.02, -9.), Vec3::splat(0.95), turn);
                }
                (v(0., 1.15, 3.7), v(0., 0.45, 0.), 0.62)
            }
        }
    }
}

impl Game for Points {
    fn simulate(&mut self, _: &mut SimCx<'_>) {}
    fn ui(&mut self, _: &mut UiCx<'_>) {}
    fn present(&mut self, cx: &mut PresentCx<'_>) {
        let t = self.frame as f32 / 60.;
        self.frame += 1;
        cx.scene.set_sky(&self.sky);
        let color = match self.point {
            Point::Room | Point::Gradient => Vec3::ZERO,
            Point::Occlusion => Vec3::splat(0.6),
            Point::Glow => Vec3::splat(0.4),
            Point::Drawn => Vec3::new(2.3, 2.05, 1.75),
            _ => Vec3::new(3.4, 3., 2.5),
        };
        cx.scene.set_frame_inputs(FrameInputs {
            lighting: Some(LightingFrame {
                sun: DirectionalLight {
                    direction: if self.point == Point::Drawn {
                        // Swing from one side of the faces to the other.
                        let (sin, cos) = (1.2 * (0.45 + t * 0.7).cos()).sin_cos();
                        Vec3::new(sin, 0.35, cos).normalize()
                    } else {
                        Vec3::new(-0.55, 0.75, 0.4).normalize()
                    },
                    color,
                },
                ..Default::default()
            }),
            clocks: Some([t, t]),
            ..Default::default()
        });
        let (eye, at, fov) = self.draw(cx.scene, t);
        cx.camera.set_matrices(
            rh::view::look_at_mat4(eye, at, Vec3::Y),
            rh::proj::directx::perspective(fov, cx.size[0] as f32 / cx.size[1] as f32, 0.1, 200.),
        );
    }
}
