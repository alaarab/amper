//! Run with --features net to enable amper_core. Pass --capture for ground and accessibility comparisons.
use amper_client::{
    DataPath, Error,
    app::{self, AppConfig, Game, InitCx, PresentCx, SimCx, UiCx},
    glam::{Affine3A, Vec3, camera::rh},
    render::{Look, ModelId, primitives},
    status::{Cue, Edge, Markers, Pips, Unit},
};
use amper_core::effects::{Effects, Event, Policy, Spec};
use std::num::NonZeroU32;

const SLATE: [f32; 3] = [0.04, 0.065, 0.11];

// Machado, Oliveira and Fernandes (2009), deuteranomaly at severity 1.
// Apply the matrix to linear light, including the ground and the UI.
#[cfg(not(target_arch = "wasm32"))]
#[allow(clippy::disallowed_methods)]
fn deuteranopia(rgba: &mut [u8]) {
    let linear = std::array::from_fn::<_, 256, _>(|i| {
        let v = i as f32 / 255.0;
        if v <= 0.04045 {
            v / 12.92
        } else {
            ((v + 0.055) / 1.055).powf(2.4)
        }
    });
    for pixel in rgba.as_chunks_mut::<4>().0 {
        let [r, g, b] = [pixel[0], pixel[1], pixel[2]].map(|v| linear[v as usize]);
        let rgb = [
            0.367322 * r + 0.860646 * g - 0.227968 * b,
            0.280085 * r + 0.672501 * g + 0.047413 * b,
            -0.011820 * r + 0.042940 * g + 0.968881 * b,
        ];
        for (out, value) in pixel.iter_mut().zip(rgb) {
            let s = if value <= 0.0031308 {
                12.92 * value
            } else {
                1.055 * value.powf(1.0 / 2.4) - 0.055
            };
            *out = (s * 255.0 + 0.5) as u8;
        }
    }
}

fn main() -> Result<(), Error> {
    let app = AppConfig {
        title: "Status effects",
        settings_key: "amper-status",
        ..Default::default()
    };
    #[cfg(not(target_arch = "wasm32"))]
    if std::env::args().any(|a| a == "--capture") {
        use amper_client::headless::{Gpu, Headless, HeadlessConfig};
        let mut client = Headless::new(
            HeadlessConfig {
                app,
                gpu: Gpu::Any,
                size: [1920, 1080],
                ..Default::default()
            },
            Demo::new,
        )?;
        for (steps, ground, name) in [
            (6, SLATE, "effects"),
            (16, SLATE, "effects-stun"),
            (3, [0.41, 0.69, 0.18], "effects-grass"),
            (3, [0.38, 0.39, 0.42], "effects-stone"),
            (8, SLATE, "overheal"),
        ] {
            client.game().ground = ground;
            for _ in 0..steps {
                client.try_step()?;
            }
            let mut image = client.try_screenshot()?;
            image.save_png(format!("{name}.png"))?;
            if name == "effects-stun" {
                deuteranopia(&mut image.rgba);
                image.save_png("effects-cvd.png")?;
            }
        }
        client.game().crowd = true;
        for _ in 0..3 {
            client.try_step()?;
        }
        client.try_screenshot()?.save_png("effects-crowd.png")?;
        return Ok(());
    }
    app::run(app, Demo::new);
    Ok(())
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Kind {
    Taunt,
    Burst,
    Shield,
    Stun,
    Regen,
}
impl Kind {
    fn cue(self) -> Cue {
        match self {
            Self::Taunt => Cue::Taunt,
            Self::Burst => Cue::Burst,
            Self::Shield => Cue::Shield,
            Self::Stun => Cue::Control,
            Self::Regen => Cue::Heal,
        }
    }
}

#[derive(Default)]
struct Fighter {
    effects: Effects<Kind, u8>,
    edges: Vec<(Cue, Edge)>,
    muted_until: u32,
    hp: u8,
}

impl Fighter {
    fn step(&mut self, tick: u32, index: usize) {
        self.effects.advance(tick, |at, event, effect| match event {
            Event::Expire => self.edges.push((effect.kind.cue(), Edge::Expire)),
            Event::Pulse => {
                if self.hp == 100 {
                    self.muted_until = at + 15;
                }
                self.hp = (self.hp + 5).min(100);
            }
        });
        let phase = tick % 240;
        if phase == 1 || (phase == 17 && index == 0) {
            if phase == 1 {
                self.hp = 95;
            }
            use Kind::*;
            for &(kind, duration) in match index {
                0 if phase == 17 => &[(Stun, 75)][..],
                0 => &[(Taunt, 150)][..],
                1 => &[(Burst, 90)][..],
                _ => &[(Shield, 180), (Regen, 180)][..],
            } {
                let spec = Spec {
                    kind,
                    source: 7,
                    duration: NonZeroU32::new(duration).unwrap(),
                    interval: if kind == Regen {
                        NonZeroU32::new(15)
                    } else {
                        None
                    },
                };
                if self.effects.apply(spec, tick, Policy::Longest) {
                    self.edges.push((kind.cue(), Edge::Apply));
                }
            }
        }
    }
}

struct Demo {
    ground: [f32; 3],
    crowd: bool,
    pips: Pips,
    tick: u32,
    units: [Fighter; 3],
}
impl Demo {
    fn new(cx: &mut InitCx<'_>) -> Result<Self, Error> {
        const FONT: &[u8] = include_bytes!("assets/Inter-Regular.ttf");
        cx.ui
            .load_font(&DataPath::from_bytes("Inter-Regular.ttf", FONT, 0))?;
        for (id, model) in [
            (ModelId(1), primitives::plane()),
            (ModelId(2), primitives::capsule(0.34, 0.5, 24, 8)),
        ] {
            cx.render.register_model(id, model);
            cx.render
                .set_material_module(id, primitives::lit_material([0.0; 3]));
        }
        Ok(Self {
            ground: SLATE,
            crowd: false,
            pips: Pips::new(cx.vfx, cx.ui.world(), "Inter")?,
            tick: 0,
            units: Default::default(),
        })
    }
}
impl Game for Demo {
    fn simulate(&mut self, _: &mut SimCx<'_>) {
        self.tick += 1;
        for (index, f) in self.units.iter_mut().enumerate() {
            f.step(self.tick, index);
        }
    }
    fn present(&mut self, cx: &mut PresentCx<'_>) {
        cx.camera.set_matrices(
            rh::view::look_at_mat4(Vec3::new(0.0, 10.0, 10.0), Vec3::Y * 0.8, Vec3::Y),
            rh::proj::directx::perspective(0.72, cx.size[0] as f32 / cx.size[1] as f32, 0.1, 100.0),
        );
        cx.scene.mesh(
            ModelId(1),
            Affine3A::from_translation(-Vec3::Y * 0.015) * Affine3A::from_scale(Vec3::splat(100.0)),
            &Look {
                color: self.ground,
                ..Default::default()
            },
        );
        for (index, f) in self.units.iter_mut().enumerate() {
            let unit = Unit {
                feet: Vec3::X * (index as f32 - 1.0) * 2.65,
                height: 1.68,
                radius: 0.78,
            };
            cx.scene.mesh(
                ModelId(2),
                Affine3A::from_translation(unit.feet),
                &Look {
                    color: [0.49, 0.61, 0.79],
                    ..Default::default()
                },
            );
            let mut markers = Markers::default();
            for a in f.effects.iter() {
                markers.add(if a.kind == Kind::Regen && self.tick < f.muted_until {
                    Cue::Overheal
                } else {
                    a.kind.cue()
                });
            }
            if self.crowd {
                markers = Markers::default();
                let roles: &[_] = match index {
                    0 => &[Cue::Damage, Cue::Buff, Cue::Debuff],
                    1 => &[
                        Cue::Control,
                        Cue::Taunt,
                        Cue::Burst,
                        Cue::Shield,
                        Cue::Heal,
                        Cue::Buff,
                    ],
                    _ => &[Cue::Shield, Cue::Heal],
                };
                for &cue in roles {
                    markers.add(cue);
                }
            }
            self.pips.draw(cx, &unit, &markers, 3);
            for (cue, edge) in f.edges.drain(..) {
                self.pips.stinger(cx, &unit, cue, edge, None);
            }
        }
    }
    fn ui(&mut self, _: &mut UiCx<'_>) {}
}

#[test]
fn only_wasted_pulses_are_muted() {
    let mut fighter = Fighter::default();
    for tick in 1..=16 {
        fighter.step(tick, 2);
    }
    assert_eq!(fighter.hp, 100);
    assert_eq!(fighter.muted_until, 0);
    fighter.step(31, 2);
    assert_eq!(fighter.muted_until, 46);
}
