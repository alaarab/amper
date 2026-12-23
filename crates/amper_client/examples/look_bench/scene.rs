use super::*;
use amper_client::{
    DataPath,
    app::{Game, InitCx, PresentCx, SimCx, UiCx},
    glam::{Affine3A, Quat, Vec3, camera::rh},
    render::{
        Lighting, Look, MaterialModule, MaterialPass, MaterialPhase, ModelId, Preset, primitives,
        wgpu::BlendState,
    },
};

const STONE: ModelId = ModelId(0x8000_0010);
const ARMOR: ModelId = ModelId(0x8000_0011);
const CORE: ModelId = ModelId(0x8000_0012);
const RING: ModelId = ModelId(0x8000_0013);
const PILLAR: ModelId = ModelId(0x8000_0014);
const LINE: ModelId = ModelId(0x8000_0015);
const SHADOW: ModelId = ModelId(0x8000_0016);

fn material(entry: &'static str, blend: bool) -> MaterialModule {
    let phase = if blend {
        MaterialPhase::Transparent
    } else {
        MaterialPhase::Opaque
    };
    let mut pass = MaterialPass::new(phase, "mesh_vertex", Some(entry));
    if entry == "haze" {
        pass.cull = None; // Flat discs and lines have opposite winding.
    }
    if blend {
        pass.blend = Some(BlendState::ALPHA_BLENDING);
    }
    MaterialModule {
        label: entry.into(),
        source: include_str!("fade.wgsl").into(),
        passes: vec![pass],
        textures: vec![],
    }
}

pub(super) struct Fight {
    pub tick: u32,
    paving: [f32; 320],
    #[cfg(test)]
    pub flat: bool,
    light_count: u32,
    shields: bool,
    features: Features,
}
impl Fight {
    pub fn new(cx: &mut InitCx<'_>, features: Features, timing: bool) -> Result<Self, Error> {
        cx.render.preset = Preset::High;
        cx.render.profile_passes = timing;
        if features.on("hits") {
            use amper_client::render::{PostInput, Tonemapper};
            cx.render.post.input = PostInput::Linear;
            cx.render.post.tonemapper = Tonemapper::Aces;
            cx.render.post.auto_exposure = Some(Default::default());
            cx.render.post.bloom = (!features.on("no-bloom")).then(Default::default);
            if features.on("selective") {
                cx.render.highlights.overlay_queue = Some(amper_client::vfx::OVERLAY_QUEUE);
            }
            if features.on("shoulder") {
                cx.render.highlights.shoulder = 1.;
            }
        }
        cx.render.set_lighting(
            &Lighting {
                sun_color: [1., 0.86, 0.65],
                ambient: [0.24, 0.31, 0.46],
                ..Default::default()
            }
            .sun_toward(Vec3::new(-0.8, 1., 0.45)),
        );
        cx.render.set_clear_color([0.03, 0.04, 0.07, 1.]);
        cx.render.register_ground_shadow(SHADOW);
        for (id, model) in [
            (STONE, primitives::cuboid()),
            (ARMOR, primitives::cylinder(8)),
        ] {
            cx.render.register_model(id, model);
            cx.render
                .set_material_module(id, primitives::lit_material([1.; 3]));
        }
        cx.render.register_model(CORE, primitives::sphere(12, 8));
        cx.render.set_material_module(
            CORE,
            if features.on("hits") {
                material("weighted_core", false)
            } else {
                primitives::unlit_material([1.; 3])
            },
        );
        cx.render.register_model(RING, primitives::disc(64, 0.87));
        cx.render.register_model(LINE, primitives::plane());
        for id in [RING, LINE] {
            let mut module = material("haze", true);
            if features.on("hits") {
                module.passes[0].queue = amper_client::vfx::OVERLAY_QUEUE;
            }
            cx.render.set_material_module(id, module);
        }
        let soft = features.on("soft-fade");
        cx.render.register_model(PILLAR, primitives::cylinder(10));
        cx.render.set_material_module(
            PILLAR,
            material(if soft { "soft" } else { "stipple" }, soft),
        );
        cx.ui.load_font(&DataPath::from_bytes(
            "Inter-Regular.ttf",
            &include_bytes!("../assets/Inter-Regular.ttf")[..],
            0,
        ))?;
        let hud = cx.ui.load_screen(&DataPath::from_bytes(
            "bench.json",
            &include_bytes!("hud.json")[..],
            0,
        ))?;
        cx.ui.push(hud);
        if features.on("contact") || features.on("short-ao") {
            let mut c = amper_client::render::ContactSettings::for_preset(Preset::High, 0.36);
            if !features.on("contact") {
                c.length = 0.;
            }
            if !features.on("short-ao") {
                c.radius = 0.;
            }
            cx.render.contacts = Some(c);
        }
        // Bake static wall and plinth proximity once per paving stone.
        let paving = std::array::from_fn(|i| {
            let x = ((i % 20) as f32 - 9.5).abs() * 1.6;
            let z = ((i / 20) as f32 - 9.) * 1.35;
            let mut gap = (z + 7.2).abs() - 0.6;
            for base in [-5., -2., 1.] {
                gap = gap.min((x - 7.).abs().max((z - base).abs()) - 0.85);
            }
            let shade = if features.on("crevices") {
                0.22 * (1. - gap).clamp(0., 1.)
            } else {
                0.
            };
            (0.18 + noise(i as u32) * 0.09) * (1. - shade)
        });
        let light_count = if features.on("lights-100") {
            100
        } else if features.on("lights-16") {
            16
        } else {
            u32::from(features.on("lights"))
        };
        if light_count > 0 {
            for tier in [Preset::High, Preset::Medium, Preset::Mobile] {
                let mut settings = tier.effect_lights();
                settings.enabled = true;
                cx.render.set_effect_light_settings(tier, settings);
            }
        }
        Ok(Self {
            tick: 0,
            paving,
            #[cfg(test)]
            flat: false,
            light_count,
            shields: features.on("shields"),
            features,
        })
    }
}

// Integer hash keeps the fixture independent of draw order.
fn noise(index: u32) -> f32 {
    let x = (index ^ 0x7331).wrapping_mul(0x9e3779b9);
    ((x ^ (x >> 16)) & 65535) as f32 / 65535.
}

fn target(second: usize) -> usize {
    match second {
        6 => 22,
        2 => 14,
        9 => 21,
        _ => second * 7 % 40,
    }
}

impl Game for Fight {
    fn simulate(&mut self, _: &mut SimCx<'_>) {}
    fn ui(&mut self, _: &mut UiCx<'_>) {}
    fn present(&mut self, cx: &mut PresentCx<'_>) {
        let t = self.tick as f32 / HZ as f32;
        self.tick = (self.tick + 1) % END;
        let aspect = cx.size[0] as f32 / cx.size[1] as f32;
        let view = rh::view::look_at_mat4(Vec3::new(0., 8., 12.), Vec3::Y * 0.6, Vec3::Y);
        let projection = rh::proj::directx::perspective(0.82, aspect, 0.1, 60.);
        cx.camera.set_matrices(view, projection);
        let vp = projection * view;
        let hits = self.features.on("hits");
        if self.features.on("pin") {
            cx.scene.set_arena_ev(0., 0.);
        }
        let mut draw = |id, at, scale, color, opacity| {
            cx.scene.mesh(
                id,
                Affine3A::from_scale_rotation_translation(scale, Quat::IDENTITY, at),
                &Look {
                    color,
                    opacity,
                    ..Default::default()
                },
            );
        };
        #[cfg(test)]
        if self.flat {
            draw(STONE, Vec3::NEG_Y, Vec3::new(100., 1., 100.), [0.4; 3], 1.);
            return;
        }
        for (i, &v) in self.paving.iter().enumerate() {
            let p = Vec3::new((i % 20) as f32 - 9.5, -0.2, (i / 20) as f32 - 9.);
            draw(
                STONE,
                p * Vec3::new(1.6, 1., 1.35),
                Vec3::new(1.58, 0.2, 1.33),
                [v, v * 1.1, v * 1.3],
                1.,
            );
        }
        // Stepped rear wall keeps the edge of the tile field out of the shot.
        for i in -12..=12 {
            let height = if i % 3 == 0 { 5. } else { 3.8 };
            let base = Vec3::new(i as f32 * 1.45, 0., -7.2);
            draw(
                STONE,
                base,
                Vec3::new(1.43, height, 1.2),
                [0.13, 0.16, 0.23],
                1.,
            );
            draw(
                STONE,
                base + Vec3::Y * height,
                Vec3::new(1.45, 0.24, 1.52),
                [0.28, 0.28, 0.34],
                1.,
            );
        }
        for x in [-7., 7.] {
            for z in [-5., -2., 1.] {
                for (y, w, h) in [(0., 1.7, 0.4), (0.4, 1.2, 1.8), (2.2, 1.5, 0.25)] {
                    draw(
                        STONE,
                        Vec3::new(x, y, z),
                        Vec3::new(w, h, w),
                        [0.23, 0.26, 0.32],
                        1.,
                    );
                }
            }
        }
        let mut positions = [Vec3::ZERO; 40];
        for (i, p) in positions.iter_mut().enumerate() {
            let side = if i < 20 { -1. } else { 1. };
            let phase = noise(i as u32) * std::f32::consts::TAU;
            let rank = (i % 20 / 5) as f32;
            let advance = (1.8 - t).max(0.) * 1.65;
            let stride = (t * 5. + phase).sin();
            *p = Vec3::new(
                side * (0.57 + rank * 1.18 + advance + 0.25 * stride),
                0.,
                (i % 5) as f32 * 1.6 - 3.2 + 0.28 * phase.cos(),
            );
            let cloth = if side < 0. {
                [0.04, 0.42, 0.68]
            } else {
                [0.78, 0.13, 0.055]
            };
            let trim = [0.83, 0.59, 0.3];
            // The hit lifts the torso off its planted feet and pushes the struck rank back.
            let second = t as usize;
            let hit = if second == 6 && rank == 0. {
                0.42
            } else if second > 0 && target(second) == i {
                0.27
            } else {
                0.
            };
            let recoil = hit * (1. - (t.fract() * 1.6).min(1.)).powi(2);
            let body = *p + Vec3::new(side * recoil, 0.31 + 0.08 * stride.abs() + recoil * 0.4, 0.);
            for sign in [-1., 1.] {
                draw(
                    ARMOR,
                    *p + Vec3::new(sign * stride * 0.16, 0., sign * 0.14),
                    Vec3::new(0.22, 0.43, 0.22),
                    [0.08, 0.09, 0.14],
                    1.,
                );
                draw(
                    ARMOR,
                    body + Vec3::new(0., 0.5, sign * 0.32),
                    Vec3::new(0.38, 0.23, 0.36),
                    trim,
                    1.,
                );
            }
            if self.shields {
                let center = body + Vec3::new(-side * 0.42, 0., 0.16);
                for (offset, scale, color) in [
                    (0., Vec3::new(0.12, 0.83, 0.76), trim),
                    (0.055, Vec3::new(0.07, 0.71, 0.64), [0.21, 0.25, 0.32]),
                    (0.1, Vec3::new(0.08, 0.27, 0.24), trim),
                ] {
                    draw(
                        STONE,
                        center + Vec3::new(-side * offset, (0.83 - scale.y) * 0.5, 0.),
                        scale,
                        color,
                        1.,
                    );
                }
            }
            draw(ARMOR, body, Vec3::new(0.69, 0.64, 0.72), cloth, 1.);
            draw(
                ARMOR,
                body + Vec3::Y * 0.64,
                Vec3::new(0.44, 0.36, 0.44),
                [0.39, 0.44, 0.54],
                1.,
            );
            draw(STONE, body + Vec3::Y, Vec3::new(0.37, 0.18, 0.1), cloth, 1.);
        }
        // Intersect the ray to the near flank with the column plane.
        let flank = positions[14];
        let gap = (flank.x * 7. / (12. - flank.z) + 2.45).abs();
        let opacity = 0.35 + 0.65 * ((gap - 0.27) * 2.3).clamp(0., 1.);
        for (y, w, h) in [(0., 1.85, 0.5), (0.5, 1.42, 3.3), (3.8, 1.75, 0.32)] {
            draw(
                PILLAR,
                Vec3::new(-2.45, y, 5.),
                Vec3::new(w, h, w),
                [0.32, 0.38, 0.49],
                opacity,
            );
        }
        for second in 1..=10 {
            let age = t - second as f32;
            if !(-0.7..0.95).contains(&age) {
                continue;
            }
            let index = target(second);
            let at = positions[index] + Vec3::Y * 0.05;
            let power = if second == 6 { 2.1 } else { 1. };
            let fire = if hits {
                [3., 1.11, 0.135]
            } else {
                [1., 0.37, 0.045]
            };
            if age < 0. {
                draw(
                    LINE,
                    at + Vec3::X * 1.8,
                    Vec3::new(3.6, 1., 0.055),
                    fire,
                    0.85,
                );
                draw(RING, at, Vec3::splat(1.7 * power), fire, 0.75);
                continue;
            }
            for i in 0..self.light_count {
                use amper_client::vfx::{LightCurve, Priority};
                let angle = i as f32 * 2.4;
                let distance = if i == 0 { 0. } else { noise(i) * power * 1.7 };
                let origin = at + Vec3::new(angle.cos() * distance, 0., angle.sin() * distance);
                cx.vfx.effect_light(
                    second as u64 * 100 + u64::from(i),
                    if i == 0 {
                        Priority::Critical
                    } else {
                        Priority::Minor
                    },
                    origin,
                    age,
                    LightCurve {
                        color: fire,
                        peak: if i == 0 { 10. * power } else { 2. },
                        rise: 0.,
                        hold: 0.07,
                        falloff: 0.65,
                        radius: [2.8 * power, 1.2],
                        height: 0.95,
                    },
                );
            }
            let fade = 1. - age;
            draw(
                RING,
                at,
                Vec3::splat(power * (1.5 + 3. * age)),
                fire,
                fade * 0.8,
            );
            draw(
                CORE,
                at,
                Vec3::new(0.95, 2.6, 0.95) * power * fade.powi(3),
                if hits {
                    match second {
                        2 => [5., 4.5, 0.1],
                        6 => [0.1, 4.5, 5.],
                        9 => [5.; 3],
                        _ => [5., 1.5, 0.1],
                    }
                } else {
                    [5., 2.4, 0.65]
                },
                1.,
            );
            let spark = |i| {
                let angle = i as f32 * 2.4;
                let r = (0.4 + age * 3.) * power * (0.5 + noise(i));
                let y = (0.35 + noise(i + 49) + age * (3. - 5. * age)).max(0.);
                at + Vec3::new(angle.cos() * r, y, angle.sin() * r)
            };
            let points = std::array::from_fn::<_, 32, _>(|i| spark(i as u32));
            let settings = amper_client::vfx::Overlap::for_preset(Preset::High);
            let centers = points.map(|point| vp.project_point3(point).truncate());
            for (point, center) in points.into_iter().zip(centers) {
                let gain = if self.features.on("overlap") {
                    let density = centers
                        .iter()
                        .map(|&other| settings.coverage(center.distance_squared(other)))
                        .sum::<f32>();
                    settings.gain(amper_client::vfx::Priority::Minor, density - 1.)
                } else {
                    1.
                };
                draw(
                    CORE,
                    point,
                    Vec3::new(0.08, 0.26, 0.08) * fade,
                    [2.2 * gain, 0.65 * gain, 0.12 * gain],
                    if hits { 0.1 } else { 1. },
                );
            }
        }
        for p in positions {
            cx.scene.ground_shadow(SHADOW, p, 0.54, 0.65);
        }
    }
}
