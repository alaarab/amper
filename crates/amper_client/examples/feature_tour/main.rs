//! Run with --capture for PNGs, or --features dev -- --watch for live graph and impact edits.
#![allow(clippy::disallowed_methods)] // Trigonometry here drives presentation only.
mod robot;

use amper_client::{
    DataPath, Error,
    anim::{LayerId, ParamId, PoseHooks, RigConfig, RigId},
    app::{self, AppConfig, Game, InitCx, PresentCx, SimCx, UiCx},
    feel::Impact,
    glam::{Affine3A, Quat, Vec3, camera::rh},
    render::{
        FilmGrain, Lod, Look, MaterialModule, MaterialPass, MaterialPhase, ModelId, Preset,
        primitives,
    },
    ui::{Bar, Kind, LayerName, ScreenId, SlotId},
};
const STEP: Vec3 = Vec3::new(-1.6, 0., 0.);
const BOT: ModelId = ModelId(0x8000_0000);
const FLOOR: ModelId = ModelId(0x8000_0001);
const ORB: ModelId = ModelId(0x8000_0002);
const SHADOW: ModelId = ModelId(0x8000_0003);

fn main() -> Result<(), Error> {
    let app = AppConfig {
        title: "Amper Feature Tour",
        settings_key: "amper-feature-tour",
        ..Default::default()
    };
    #[cfg(not(target_arch = "wasm32"))]
    if std::env::args().any(|a| a == "--capture") {
        return capture(app);
    }
    app::run(app, |cx| {
        cx.audio.enable_output()?;
        Tour::new(cx)
    });
    Ok(())
}

struct Tour {
    rig: RigId,
    base: LayerId,
    direction: ParamId,
    speed: ParamId,
    x: f32,
    travel: f32,
    phase: f32,
    hits: i64,
    toast: ScreenId,
    count: SlotId,
    charge: SlotId,
}

fn motion(cx: &mut InitCx<'_>) -> Result<DataPath, Error> {
    #[cfg(all(feature = "dev", debug_assertions, not(target_arch = "wasm32")))]
    if std::env::args().any(|a| a == "--watch") {
        let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("examples/feature_tour");
        cx.watch_assets(&dir)?;
        cx.watch_feel(dir.join("feel.json"))?;
        return Ok(DataPath::new(dir.join("motion.json")));
    }
    let _ = cx;
    Ok(DataPath::from_bytes(
        "motion.json",
        &include_bytes!("motion.json")[..],
        0,
    ))
}

impl Tour {
    fn new(cx: &mut InitCx<'_>) -> Result<Self, Error> {
        cx.register_skinned_model(BOT, robot::model())?;
        // Keep the stock fragment entry point when adding the outline pass.
        let stock = MaterialModule {
            label: "shell".into(),
            source: include_str!("../../../amper_render/shaders/default_material.wgsl").into(),
            passes: vec![MaterialPass::new(
                MaterialPhase::Opaque,
                "mesh_vertex",
                Some("forward"),
            )],
            textures: vec![],
        };
        cx.render
            .set_material_module(BOT, stock.with_screen_outline(3., [0.003, 0.006, 0.018]));
        cx.render.set_character_shading(BOT, 0.85, 0.65);
        cx.render.register_ground_shadow(SHADOW);
        cx.render.register_model(FLOOR, primitives::cylinder(80));
        cx.render.register_model(ORB, primitives::sphere(32, 16));
        for id in [FLOOR, ORB] {
            cx.render
                .set_material_module(id, primitives::lit_material([1.; 3]));
        }
        cx.render.preset = Preset::High;
        cx.render.set_clear_color([0.025, 0.045, 0.12, 1.]);
        cx.render.set_film_grain(Some(FilmGrain {
            strength: 0.24,
            rate_hz: 24.,
            seed: 7,
        }));

        cx.vfx.load_recipes(&DataPath::from_bytes(
            "impact.json",
            &include_bytes!("impact.json")[..],
            0,
        ))?;
        cx.vfx
            .prepare_meshes(cx.render, 0x8000_0100, |_| Ok(None))?;

        let bank = &br#"{"ping":{"files":["tone.ogg"],"bus":"ui","limit":2}}"#[..];
        let tone = &include_bytes!("../../../amper_audio/tests/fixtures/tone.ogg")[..];
        cx.audio
            .load_bank_with(&DataPath::from_bytes("bank.json", bank, 0), |_| {
                Ok(tone.into())
            })?;
        cx.load_feel(include_bytes!("feel.json"))?;
        let path = motion(cx)?;
        let graph = cx.anim.load_graph(&path, &Default::default())?;
        let rig = cx.anim.add_rig(
            BOT,
            graph,
            &RigConfig {
                look: true,
                ..Default::default()
            },
        );
        if let Some(e) = cx.anim.binding_error(BOT, graph) {
            return Err(e.into());
        }
        cx.ui.load_font(&DataPath::from_bytes(
            "Inter-Regular.ttf",
            &include_bytes!("../assets/Inter-Regular.ttf")[..],
            0,
        ))?;
        let count = cx.ui.model().declare("hits", Kind::Int);
        let charge = cx.ui.model().declare("charge", Kind::Float);
        let hud = cx.ui.load_screen(&DataPath::from_bytes(
            "hud.json",
            &include_bytes!("hud.json")[..],
            0,
        ))?;
        let toast = cx.ui.load_screen(&DataPath::from_bytes(
            "toast.json",
            &include_bytes!("toast.json")[..],
            0,
        ))?;
        cx.ui.push(hud);
        Ok(Self {
            rig,
            base: cx.anim.layer(graph, "base").ok_or("missing layer")?,
            direction: cx.anim.param(graph, "direction"),
            speed: cx.anim.param(graph, "speed"),
            x: -1.,
            travel: 1.,
            phase: 0.28,
            hits: 0,
            toast,
            count,
            charge,
        })
    }
    fn energy(&self) -> f32 {
        1. - (self.hits % 5) as f32 * 0.2
    }
    fn impact(&mut self, cx: &mut PresentCx<'_>, at: Vec3) {
        let cases = [
            ("basic", 0.2),
            ("heavy", 0.75),
            ("medium", 0.6),
            ("accent", 0.9),
            ("structure_break", 1.0),
        ];
        let (kind, weight) = cases[self.hits as usize % cases.len()];
        self.hits += 1;
        cx.feel.impact(Impact {
            weight,
            at,
            source: Some(self.rig),
            target: None,
            kind,
        });
    }
}

impl PoseHooks for Tour {
    fn ground_height(&mut self, _: RigId, p: Vec3) -> Option<f32> {
        Some(floor(p))
    }
}
fn floor(p: Vec3) -> f32 {
    if Vec3::new(p.x, 0., p.z).distance(STEP) < 0.85 {
        0.09
    } else {
        0.
    }
}

impl Game for Tour {
    fn simulate(&mut self, _: &mut SimCx<'_>) {}
    fn pose_hooks(&mut self) -> Option<&mut dyn PoseHooks> {
        Some(self)
    }
    fn present(&mut self, cx: &mut PresentCx<'_>) {
        let dt = cx.time.dt;
        self.phase += dt / 1.35;
        let pad = Vec3::new(1.24, 0., 0.58);
        if self.phase >= 1. {
            self.phase -= 1.;
            self.impact(cx, pad);
        }
        let orb = pad + Vec3::Y * (6.8 * self.phase * (1. - self.phase));

        // The previous update stripped the root translation from the pose.
        if let Some(layer) = cx.anim.layer_view(self.rig, self.base) {
            self.x += layer.root_motion().translation.x;
        }
        if self.x > -0.25 {
            self.travel = -1.;
        } else if self.x < -1.25 {
            self.travel = 1.;
        }
        let mut rig = cx.anim.rig(self.rig);
        rig.set_param(self.direction, self.travel * 0.85);
        rig.set_param(self.speed, 0.6 + 0.35 * self.phase);
        rig.set_root(Affine3A::from_translation(Vec3::X * self.x));
        rig.look_at(Some(orb + Vec3::Y * 0.21), 1.);
        cx.scene.skinned(BOT, Lod::Lod0, self.rig, &Look::default());
        cx.scene.ground_shadow(
            SHADOW,
            Vec3::new(self.x, floor(Vec3::X * self.x), 0.),
            0.62,
            0.8,
        );
        cx.scene
            .ground_shadow(SHADOW, pad, 0.35, 0.65 - 0.25 * orb.y);
        let mut draw = |id, at, scale, color| {
            cx.scene.mesh(
                id,
                Affine3A::from_scale_rotation_translation(scale, Quat::IDENTITY, at),
                &Look {
                    color,
                    ..Default::default()
                },
            )
        };
        draw(
            FLOOR,
            Vec3::NEG_Y * 0.22,
            Vec3::new(5.6, 0.22, 5.6),
            [0.22, 0.32, 0.5],
        );
        draw(FLOOR, STEP, Vec3::new(1.7, 0.09, 1.7), [0.32, 0.5, 0.65]);
        draw(ORB, orb, Vec3::splat(0.42), [1., 0.44, 0.07]);
        cx.world_ui.bar(
            Vec3::new(self.x, 2.38, 0.),
            &Bar {
                fill: self.energy(),
                trail: 0.,
                overlay: 0.,
                color: [0.1, 0.85, 0.96],
            },
        );
        let aspect = cx.size[0] as f32 / cx.size[1] as f32;
        cx.camera.set_matrices(
            rh::view::look_at_mat4(Vec3::new(1.5, 2.75, 5.), Vec3::Y * 1.1, Vec3::Y),
            rh::proj::directx::perspective(0.75, aspect, 0.1, 50.),
        );
    }
    fn ui(&mut self, cx: &mut UiCx<'_>) {
        let contact = self.hits > 0 && self.phase < 0.24;
        match (contact, cx.ui.top(LayerName::Toast)) {
            (true, None) => cx.ui.push(self.toast),
            (false, Some(_)) => cx.ui.pop(LayerName::Toast),
            _ => {}
        }
        cx.ui.model().set_i64(self.count, self.hits);
        cx.ui.model().set_f32(self.charge, self.energy());
    }
}

#[cfg(not(target_arch = "wasm32"))]
fn capture(app: AppConfig) -> Result<(), Error> {
    use amper_client::headless::{Gpu, Headless, HeadlessConfig};
    let dir = std::path::PathBuf::from(std::env::var_os("HOME").ok_or("missing HOME")?)
        .join("Pictures/amper/feature-tour");
    std::fs::create_dir_all(&dir)?;
    let mut client = Headless::new(
        HeadlessConfig {
            app,
            gpu: Gpu::Any,
            size: [1280, 720],
            ..Default::default()
        },
        Tour::new,
    )?;
    for (steps, name) in [(26, "patrol"), (43, "impact"), (14, "drain")] {
        for _ in 0..steps {
            client.try_step()?;
        }
        let path = dir.join(format!("{name}.png"));
        client.try_screenshot()?.save_png(&path)?;
        println!("{}", path.display());
    }
    Ok(())
}

#[cfg(all(test, not(target_arch = "wasm32")))]
#[test]
fn first_frames_and_impact() -> Result<(), Error> {
    use amper_client::headless::{Gpu, Headless, HeadlessConfig};
    let mut client = Headless::new(
        HeadlessConfig {
            gpu: Gpu::Any,
            ..Default::default()
        },
        Tour::new,
    )?;
    client.game().hits = 1;
    client.game().phase = 0.95;
    for _ in 0..12 {
        client.try_step()?;
    }
    assert_eq!(client.game().hits, 2);
    assert!(client.game().x > -1.);
    let image = client.try_screenshot()?;
    assert!(image.rgba.chunks_exact(4).any(|p| p[0] > 200 && p[2] < 150));
    Ok(())
}
