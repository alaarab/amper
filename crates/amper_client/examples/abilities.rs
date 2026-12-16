//! Ring windup, one hit query and a short stun. Use --capture DIR for three PNGs.
use amper_client::{
    DataPath, Error,
    app::{self, AppConfig, Game, InitCx, PresentCx, SimCx, UiCx},
    glam::{Affine3A, Quat, Vec3, camera::rh},
    render::{Look, ModelId, primitives},
    ui::{UiScale, ability::AbilitySlot},
    vfx::{Telegraph, TelegraphStyle},
};
use amper_core::{
    Vec2,
    ability::{Charges, Cooldown, Footprint, Target},
};
use serde_json::json;

const GROUND: ModelId = ModelId(1);
const UNIT: ModelId = ModelId(2);
const BASE: ModelId = ModelId(3);
const RING: Footprint = Footprint::Ring {
    center: Vec2::ZERO,
    inner: 1.55,
    outer: 3.5,
};
const WINDUP: Cooldown = Cooldown {
    start: 0,
    ready: 120,
};
const HZ: u32 = 60;
const PERIOD: u32 = 300;
const UNITS: [Target; 6] = [
    unit(1, 0., 0.),
    unit(2, -2.5, 0.4),
    unit(3, 1.6, -1.7),
    unit(4, 1.2, 2.1),
    unit(5, -4.6, -1.6),
    unit(6, 4.8, 0.7),
];
const fn unit(id: u64, x: f32, y: f32) -> Target {
    Target {
        id,
        center: Vec2::new(x, y),
        radius: 0.32,
    }
}

struct Scene {
    slots: [AbilitySlot; 3],
    tick: u32,
    capture: Option<u32>,
    hits: Vec<u64>,
}

// Transparent glyphs on the same square atlas footprint.
fn icon(index: usize) -> Vec<u8> {
    let mut pixels = vec![0; 64 * 64 * 4];
    for (i, pixel) in pixels.as_chunks_mut::<4>().0.iter_mut().enumerate() {
        let x = (i % 64) as i32 - 32;
        let y = (i / 64) as i32 - 32;
        let d = x * x + y * y;
        let ink = match index {
            0 => (380..=570).contains(&d) || d < 95,
            1 => (x + y).abs() < 5 && x.abs() < 19 || (x - 13).abs() + (y + 13).abs() < 12,
            _ => x.abs() + y.abs() < 25 && x.abs() + y.abs() > 14,
        };
        if ink {
            pixel.copy_from_slice(
                &[
                    [255, 198, 86, 255],
                    [93, 234, 211, 255],
                    [186, 167, 255, 255],
                ][index],
            );
        }
    }
    pixels
}

impl Scene {
    fn new(cx: &mut InitCx<'_>) -> Result<Self, Error> {
        cx.render.register_model(GROUND, primitives::plane());
        cx.render
            .register_model(UNIT, primitives::capsule(0.32, 0.38, 24, 8));
        cx.render.register_model(BASE, primitives::cylinder(32));
        cx.render
            .set_material_module(GROUND, primitives::unlit_material([1.; 3]));
        for id in [UNIT, BASE] {
            cx.render
                .set_material_module(id, primitives::lit_material_shadowed([1.; 3]));
        }
        let ui = &mut cx.ui;
        ui.set_scale_policy(UiScale::Auto);
        ui.load_font(&DataPath::from_bytes(
            "Inter.ttf",
            &include_bytes!("assets/Inter-Regular.ttf")[..],
            0,
        ))?;
        let names = ["ring", "line", "area"];
        let slots = names.map(|name| AbilitySlot::declare(ui, name));
        let mut children = vec![];
        for (i, key) in ["Q", "W", "E"].iter().enumerate() {
            ui.register_image(names[i], [64, 64], &icon(i))?;
            children.push(slots[i].node(names[i], key));
        }
        let doc = json!({"screen":"abilities","layer":"hud","root":{"box":{"style":{"size":["100%","100%"]},"children":[
            {"box":{"style":{"anchor":"bottom_center","bottom":24,"size":[348,120],"flex":"row","gap":12},"children":children}}
        ]}}});
        let id = ui.load_screen(&DataPath::from_bytes(
            "abilities.json",
            doc.to_string().into_bytes(),
            0,
        ))?;
        ui.push(id);
        Ok(Self {
            slots,
            tick: 0,
            capture: None,
            hits: vec![],
        })
    }
    fn advance(&mut self, tick: u32) {
        if tick < self.tick {
            self.hits.clear();
        }
        if tick >= WINDUP.ready && self.tick < WINDUP.ready {
            RING.query_into(&UNITS, UNITS.len(), &mut self.hits);
        }
        self.tick = tick;
    }
}
impl Game for Scene {
    fn simulate(&mut self, cx: &mut SimCx<'_>) {
        self.advance(self.capture.unwrap_or((cx.time.now * 60.) as u32 % PERIOD));
    }
    fn present(&mut self, cx: &mut PresentCx<'_>) {
        let mut draw = |model, pos, scale, color| {
            cx.scene.mesh(
                model,
                Affine3A::from_scale_rotation_translation(scale, Quat::IDENTITY, pos),
                &Look {
                    color,
                    ..Default::default()
                },
            );
        };
        draw(GROUND, Vec3::ZERO, Vec3::splat(50.), [0.32, 0.55, 0.16]);
        for unit in UNITS {
            let hit = self.hits.contains(&unit.id) && self.tick < WINDUP.ready + HZ;
            let p = Vec3::new(unit.center.x, 0., unit.center.y);
            draw(BASE, p, Vec3::new(0.86, 0.08, 0.86), [0.025, 0.045, 0.07]);
            draw(
                UNIT,
                p + Vec3::Y * 0.08,
                Vec3::ONE,
                if hit {
                    [1., 0.24, 0.03]
                } else {
                    [0.08, 0.32, 0.8]
                },
            );
            if hit {
                draw(
                    BASE,
                    p + Vec3::Y * 1.34,
                    Vec3::new(0.54, 0.10, 0.54),
                    [1., 0.78, 0.12],
                );
            }
        }
        if self.tick <= WINDUP.ready {
            cx.vfx.telegraph(&Telegraph::from_footprint(
                RING,
                TelegraphStyle::contrast([1., 0.32, 0.06]),
                WINDUP.view(self.tick, HZ).fill,
            ));
        }
        cx.camera.set_matrices(
            rh::view::look_at_mat4(Vec3::new(0., 10., 9.), Vec3::new(0., 0., 0.7), Vec3::Y),
            rh::proj::directx::perspective(
                std::f32::consts::FRAC_PI_4,
                cx.size[0] as f32 / cx.size[1] as f32,
                0.1,
                100.,
            ),
        );
    }
    fn ui(&mut self, cx: &mut UiCx<'_>) {
        for (slot, ready) in self.slots.iter().zip([WINDUP.ready, 60, 240]) {
            let cooldown = Cooldown { start: 0, ready };
            let charging = self.tick < ready;
            let charges = Charges {
                current: if charging { 1 } else { 2 },
                max: 2,
                next_ready: charging.then_some(ready),
            };
            slot.update(cx.ui.model(), cooldown, charges, self.tick, HZ);
        }
    }
}
fn main() -> Result<(), Error> {
    let config = AppConfig {
        title: "Ability footprints",
        settings_key: "amper-abilities",
        ..Default::default()
    };
    #[cfg(not(target_arch = "wasm32"))]
    if std::env::args().nth(1).as_deref() == Some("--capture") {
        use amper_client::headless::{Gpu, Headless, HeadlessConfig};
        let dir = std::path::PathBuf::from(std::env::args_os().nth(2).expect("--capture DIR"));
        std::fs::create_dir_all(&dir)?;
        let mut client = Headless::new(
            HeadlessConfig {
                app: config,
                gpu: Gpu::Any,
                size: [1280, 720],
                ..Default::default()
            },
            Scene::new,
        )?;
        for (tick, name) in [(80, "windup"), (120, "impact"), (145, "stun")] {
            client.game().capture = Some(tick);
            client.step(4);
            if tick >= 120 {
                assert_eq!(client.game().hits, [3, 4, 2]);
            }
            client
                .try_screenshot()?
                .save_png(dir.join(format!("{name}.png")))?;
        }
        return Ok(());
    }
    app::run(config, Scene::new);
    Ok(())
}
