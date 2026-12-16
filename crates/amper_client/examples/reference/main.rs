//! Run with --example reference -- materials, gallery or valley. See the book.
#![allow(clippy::disallowed_methods)] // Presentation-only camera paths and benchmark timing.
use amper_client::{
    DataPath, Error,
    app::{self, AppConfig, Game, InitCx, PresentCx, SimCx, UiCx},
};
use amper_render::{
    DirectionalLight, FrameInputs, LightingFrame, Look, ModelId, PointLight, Preset, Scene,
    primitives, sky,
};
use glam::{Affine3A, Quat, Vec3, camera::rh};
use models::*;
mod bench;
mod gallery;
mod models;
mod valley;

#[derive(Clone, Copy, Debug, PartialEq)]
enum Study {
    Materials,
    Gallery,
    Valley,
}

struct Viewer {
    study: Study,
    gi: bool,
    sky: sky::Source,
    labels: Vec<(amper_ui::TextRef, amper_ui::StyleId)>,
    valley: Option<valley::Valley>,
    tick: u32,
    effective: Option<Preset>,
    size: [u32; 2],
    frames: Option<u32>,
    #[cfg(target_arch = "wasm32")]
    samples: bench::Samples,
}

fn config(benchmark: bool) -> AppConfig {
    AppConfig {
        title: "Amper · Reference",
        settings_key: "amper-reference",
        clock: benchmark.then(|| amper_client::clock::Clock::fixed(1. / 60.)),
        ..Default::default()
    }
}

fn main() -> Result<(), Error> {
    let options = bench::options()?;
    #[cfg(not(target_arch = "wasm32"))]
    if options.frames.is_some() || options.image.is_some() {
        return bench::run(options);
    }
    app::run(config(options.frames.is_some()), move |cx| {
        Viewer::new(cx, &options)
    });
    Ok(())
}

fn light(position: [f32; 3], color: [f32; 3], intensity: f32, radius: f32) -> PointLight {
    PointLight {
        position: position.into(),
        color,
        intensity,
        radius,
    }
}

impl Viewer {
    fn new(cx: &mut InitCx<'_>, opt: &bench::Options) -> Result<Self, Error> {
        use amper_client::settings::QualityPreset;
        cx.render.preset = opt.preset;
        // Display Medium retains HDR and 4x MSAA, which select renderer High.
        cx.settings.display.set_preset(match opt.preset {
            Preset::Mobile => QualityPreset::Mobile,
            Preset::Medium => QualityPreset::Low,
            _ => QualityPreset::High,
        });
        // Stock PBR encodes for a display-space post chain. Keep radiance
        // linear until the common ACES pass, including transparent surfaces.
        cx.render.stock_material = Some(|mut module| {
            assert!(
                module.source.contains("linear_to_display(radiance)"),
                "stock PBR output changed"
            );
            module.source = module
                .source
                .replace("linear_to_display(radiance)", "radiance")
                .into();
            module
        });
        cx.render.post.exposure_ev = match opt.study {
            Study::Materials => -0.95,
            Study::Gallery => -1.35,
            Study::Valley => -1.2,
        };
        cx.render.post.input = amper_render::PostInput::Linear;
        cx.render.post.tonemapper = amper_render::Tonemapper::Aces;
        cx.render.post.vignette.intensity = 0.14;
        let mut labels = Vec::new();
        let mut valley = None;
        let mut sky = sky::Sky::Procedural {
            zenith: Vec3::new(0.012, 0.035, 0.095),
            horizon: Vec3::new(0.38, 0.43, 0.54),
            ground: Vec3::new(0.012, 0.014, 0.021),
            radius_degrees: 2.,
        };
        match opt.study {
            Study::Materials => {
                cx.ui.load_font(&DataPath::from_bytes(
                    "Inter-Regular.ttf",
                    &include_bytes!("../assets/Inter-Regular.ttf")[..],
                    0,
                ))?;

                let ui = cx.ui.world();
                let style = ui.register_label_style("finish", "Inter", 26, [0.92, 0.95, 1., 1.]);
                for (i, &(name, _)) in FINISHES.iter().enumerate() {
                    let id = 100 + i as u32 * 2;
                    cx.render.register_model(
                        ModelId(id),
                        finish(mesh(include_bytes!("orb.mesh")), name)?,
                    );
                    let mut cloth = finish(mesh(include_bytes!("silk.mesh")), name)?;
                    cloth.materials[0].double_sided = true;
                    cx.render.register_model(ModelId(id + 1), cloth);
                    let title = match name {
                        "enamel" => "Painted metal",
                        "lacquer" => "Car paint",
                        "brushed" => "Brushed steel",
                        "oak" => "Rough oak",
                        "walnut" => "Polished walnut",
                        _ => name,
                    };
                    labels.push((ui.register_text(name, &title.to_uppercase()), style));
                }
                cx.render.register_model(
                    ModelId(150),
                    paint(primitives::cuboid(), [0.038, 0.072, 0.124], 0.63, 0.),
                );
                cx.render.register_model(
                    ModelId(151),
                    paint(primitives::cuboid(), [0.036, 0.06, 0.08], 0.39, 0.),
                );
            }
            Study::Gallery => {
                gallery::setup(cx)?;
                sky = sky::Sky::Procedural {
                    zenith: Vec3::new(0.11, 0.2, 0.41),
                    horizon: Vec3::new(0.15, 0.2, 0.29),
                    ground: Vec3::new(0.012, 0.02, 0.036),
                    radius_degrees: 2.,
                };
            }
            Study::Valley => {
                valley = Some(valley::Valley::new(cx)?);
                sky = sky::Sky::Procedural {
                    zenith: Vec3::new(0.036, 0.105, 0.32),
                    horizon: Vec3::new(0.34, 0.43, 0.69),
                    ground: Vec3::new(0.04, 0.075, 0.11),
                    radius_degrees: 3.,
                };
            }
        }
        Ok(Self {
            study: opt.study,
            gi: opt.gi,
            labels,
            valley,
            sky: sky.load(|_| unreachable!())?,
            tick: 0,
            effective: None,
            size: [0; 2],
            frames: opt.frames,
            #[cfg(target_arch = "wasm32")]
            samples: Default::default(),
        })
    }

    fn materials(&self, cx: &mut PresentCx<'_>, t: f32) -> (Vec3, Vec3, f32) {
        let s = &mut *cx.scene;
        // Orbit the samples once per flight. The rack follows the camera
        // to keep labels aligned while the objects turn relative to it.
        let a = t * std::f32::consts::TAU / 16.;
        let orbit = Quat::from_rotation_y(a);
        let mut place = |id, p: [f32; 3], size: [f32; 3], rotation| {
            s.mesh(
                ModelId(id),
                Affine3A::from_scale_rotation_translation(
                    size.into(),
                    rotation,
                    orbit * Vec3::from(p),
                ),
                &Look::default(),
            );
        };
        place(150, [0., -6., -1.36], [40., 22., 0.45], orbit);
        for (i, &(text, style)) in self.labels.iter().enumerate() {
            let x = (i % 5) as f32 * 3.15 - 6.3;
            let y = 2.94 - (i / 5) as f32 * 1.96;
            place(151, [x, y - 0.64, -0.55], [2.99, 0.065, 1.95], orbit);
            place(
                100 + i as u32 * 2,
                [x - 0.56, y + 0.125, 0.],
                [0.7; 3],
                Quat::IDENTITY,
            );
            place(
                101 + i as u32 * 2,
                [x + 0.83, y + 0.18, -0.15],
                [0.92, 1.23, 1.],
                orbit * Quat::from_rotation_y(-0.38 + 0.22 * a.sin()),
            );
            if i == 15 || i == 16 {
                for k in -4..=4 {
                    place(
                        151,
                        [x + 0.29 * k as f32, y - 0.57, -0.94],
                        [0.105, 1.18, 0.08],
                        orbit,
                    );
                }
            }
            cx.world_ui
                .label_with(orbit * Vec3::new(x, y - 0.83, 0.36), text, style, false);
        }
        s.light(light(
            (orbit * Vec3::new(1., -0.38, -0.84)).into(),
            [1., 0.56, 0.33],
            2.6,
            3.,
        ));
        s.light(light([-4., 3., 3.], [1., 0.72, 0.43], 16., 12.));
        s.spot_light(
            light([5., 4., 4.], [0.67, 0.8, 1.], 52., 15.),
            Vec3::new(-0.45, -0.6, -1.).normalize(),
            0.74,
        );

        (orbit * Vec3::new(0., 0.55, 11.9), Vec3::ZERO, 0.76)
    }
}

impl Game for Viewer {
    fn simulate(&mut self, _cx: &mut SimCx<'_>) {
        #[cfg(target_arch = "wasm32")]
        if let Some(n) = self.frames {
            self.samples
                .record(_cx, self.tick, n, self.study, self.size);
        }
    }
    fn present(&mut self, cx: &mut PresentCx<'_>) {
        if !cx.render.pipelines_warm() {
            return;
        }
        self.size = cx.size;
        self.effective = cx.render.preset();
        let t = if let Some(n) = self.frames {
            16. * self.tick.saturating_sub(bench::WARMUP).min(n - 1) as f32 / n as f32
        } else {
            cx.time.now as f32
        };
        self.tick += 1;
        cx.scene.set_sky(&self.sky);
        let (dir, color) = match self.study {
            Study::Materials => (
                Quat::from_rotation_y(t * std::f32::consts::TAU / 16.)
                    * Vec3::new(-0.92 + 0.82 * (t * 0.52).sin(), 1.15, 0.47),
                Vec3::new(4.25, 3.96, 3.72),
            ),
            Study::Gallery => (Vec3::new(0.53, 0.62, -0.62), Vec3::new(4., 3.15, 2.13)),
            Study::Valley => (Vec3::new(0.76, 0.22, -0.68), Vec3::new(2.12, 1.24, 0.83)),
        };
        cx.scene.set_frame_inputs(FrameInputs {
            lighting: Some(LightingFrame {
                sun: DirectionalLight {
                    direction: dir.normalize(),
                    color,
                },
                ..Default::default()
            }),
            clocks: Some([t, t]),
            ..Default::default()
        });
        let (eye, at, fov) = match &mut self.valley {
            Some(v) => v.draw(cx, t),
            None if self.study == Study::Gallery => gallery::draw(cx.scene, t, self.gi),
            None => self.materials(cx, t),
        };
        cx.camera.set_matrices(
            rh::view::look_at_mat4(eye, at, Vec3::Y),
            rh::proj::directx::perspective(fov, cx.size[0] as f32 / cx.size[1] as f32, 0.09, 450.),
        );
    }
    fn ui(&mut self, _: &mut UiCx<'_>) {}
}

#[cfg(all(test, not(target_arch = "wasm32")))]
#[test]
fn all_studies_submit_geometry() -> Result<(), Error> {
    use amper_client::headless::{Headless, HeadlessConfig};
    for study in [Study::Materials, Study::Gallery, Study::Valley] {
        let mut viewer = Headless::new(
            HeadlessConfig {
                trace_capacity: 32,
                ..Default::default()
            },
            |cx| Viewer::new(cx, &bench::Options::test(study)),
        )?;
        for _ in 0..bench::WARMUP + 4 {
            viewer.try_step()?;
            assert!(
                viewer.traces().rows().last().unwrap().instances >= 40,
                "{study:?}"
            );
        }
    }
    Ok(())
}
