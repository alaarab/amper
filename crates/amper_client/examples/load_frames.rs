//! Measure how long frames take while many animated characters load.
//!
//! ```text
//! cargo run --release -p amper_client --example load_frames
//! ```
//!
//! It builds its characters in memory and draws without a window, on the adapter
//! `WGPU_BACKEND` allows. `arrive` draws each character as soon as it has loaded, like a title
//! screen. `burst` loads all of them first and then draws them in one frame, like a match that
//! starts. Times are this process's own: a frame does not wait for the GPU.
//!
//! `--models <n>`, `--vertices <n>` and `--texture <pixels>` size the characters, `--outline`
//! gives them a screen outline, `--budget <bytes>` is what one frame may upload,
//! `--scenario <arrive|burst>` runs one, and `--csv <dir>` keeps every frame.

#[cfg(target_arch = "wasm32")]
fn main() {}

#[cfg(not(target_arch = "wasm32"))]
fn main() -> Result<(), amper_client::Error> {
    bench::run()
}

#[cfg(not(target_arch = "wasm32"))]
mod bench {
    use amper_client::{
        DataPath, Error,
        anim::{RigConfig, RigId},
        app::{Game, InitCx, PresentCx, SimCx, UiCx},
        assets::{
            self, Bone, BoneTrack, Clip, ClipMarkers, Material, Mip, Model, Skin, Texture,
            TextureFormat, TextureRef, TextureUsage, Track, Trs, Wrap,
        },
        capture::trace::FrameRow,
        glam::{Affine3A, Quat, Vec3, camera::rh},
        headless::{Gpu, Headless, HeadlessConfig},
        render::{Lod, Look, MaterialModule, ModelId, Preset, primitives},
    };
    use std::time::{Duration, Instant};

    const BONES: u32 = 52;
    const CLIPS: u32 = 24;
    const CLIP_SAMPLES: u32 = 45;
    const FRAME: Duration = Duration::from_micros(16_667);
    /// Frames before the first load, and after everything is drawn.
    const SETTLE: usize = 30;

    struct Options {
        models: usize,
        vertices: u32,
        texture: u32,
        outline: bool,
        budget: usize,
        scenario: Option<String>,
        csv: Option<std::path::PathBuf>,
    }

    fn options() -> Result<Options, Error> {
        let mut options = Options {
            models: 40,
            vertices: 12_000,
            texture: 1024,
            outline: false,
            budget: 8 * 1024 * 1024,
            scenario: None,
            csv: None,
        };
        let mut args = std::env::args().skip(1);
        while let Some(arg) = args.next() {
            if arg == "--outline" {
                options.outline = true;
                continue;
            }
            let value = args.next().ok_or_else(|| format!("{arg} needs a value"))?;
            match arg.as_str() {
                "--models" => options.models = value.parse()?,
                "--vertices" => options.vertices = value.parse()?,
                "--texture" => options.texture = value.parse()?,
                "--budget" => options.budget = value.parse()?,
                "--scenario" => options.scenario = Some(value),
                "--csv" => options.csv = Some(value.into()),
                _ => return Err(format!("unknown option {arg}").into()),
            }
        }
        Ok(options)
    }

    struct Characters {
        models: Vec<ModelId>,
        rigs: Vec<RigId>,
        load: bool,
        budget: usize,
        /// Hold every draw back until all of them have loaded.
        burst: bool,
        released: bool,
        drawn: usize,
    }

    impl Game for Characters {
        fn simulate(&mut self, _: &mut SimCx<'_>) {}

        fn present(&mut self, cx: &mut PresentCx<'_>) {
            if std::mem::take(&mut self.load) {
                // What a window does without being asked.
                cx.render.set_upload_budget(self.budget);
                for &id in &self.models {
                    cx.assets.load(id).expect("the ID was reserved");
                }
            }
            let ready = |id: &ModelId| cx.assets.model_complete(*id);
            if !self.burst || self.models.iter().all(ready) {
                self.released = true;
            }
            self.drawn = 0;
            if self.released {
                for (&id, &rig) in self.models.iter().zip(&self.rigs) {
                    if cx.assets.model_complete(id) {
                        cx.scene.skinned(id, Lod::Lod0, rig, &Look::default());
                        self.drawn += 1;
                    }
                }
            }
            cx.camera.set_matrices(
                rh::view::look_at_mat4(Vec3::new(0., 6., 16.), Vec3::ZERO, Vec3::Y),
                rh::proj::directx::perspective(0.9, 16. / 9., 0.1, 100.),
            );
        }

        fn ui(&mut self, _: &mut UiCx<'_>) {}
    }

    /// One character: a skinned mesh, a skeleton, its clips and three textures.
    fn character(options: &Options) -> Model {
        let rings = 60;
        let sides = (options.vertices / (rings + 1)).clamp(3, 1000);
        let mut model = primitives::sphere_radius(0.6, sides as u16, rings as u16);
        let mesh = &mut model.meshes[0];
        mesh.skinned = true;
        for vertex in &mut mesh.primitives[0].vertices {
            // Up the chain of bones, one above the other.
            let at = vertex.position[1] / 1.2 * (BONES - 2) as f32;
            vertex.joints = [at as u8, at as u8 + 1, 0, 0];
            vertex.weights = [155, 100, 0, 0];
        }
        mesh.primitives[0].material = Some(0);
        model.textures = [
            TextureUsage::Color,
            TextureUsage::Normal,
            TextureUsage::Data,
        ]
        .into_iter()
        .map(|usage| texture(usage, options.texture))
        .collect();
        let map = |texture| {
            Some(TextureRef {
                texture,
                uv_set: 0,
                wrap: [Wrap::Repeat; 2],
                min_filter: None,
                mag_filter: None,
            })
        };
        model.materials = vec![Material {
            name: "body".into(),
            base_color_texture: map(0),
            normal_texture: map(1),
            metallic_roughness_texture: map(2),
            ..Material::default()
        }];
        let bones: Vec<_> = (0..BONES)
            .map(|index| Bone {
                name: format!("bone_{index}"),
                parent: index.checked_sub(1),
                rest: Trs {
                    translation: Vec3::Y * if index == 0 { 0. } else { 0.024 },
                    rotation: Quat::IDENTITY,
                    scale: Vec3::ONE,
                },
            })
            .collect();
        model.skin = Some(Skin {
            joints: Skin::inverse_binds_from_bones(&bones),
            bones,
            sockets: Vec::new(),
        });
        model.clips = (0..CLIPS).map(clip).collect();
        for clip in &model.clips {
            let markers = ClipMarkers {
                frames: CLIP_SAMPLES - 1,
                looped: true,
                ..Default::default()
            };
            model.sidecar.clips.insert(clip.name.clone(), markers);
        }
        model
    }

    fn texture(usage: TextureUsage, size: u32) -> Texture {
        let bytes = (0..size * size)
            .flat_map(|i| {
                let (x, y) = (i % size, i / size);
                [(x ^ y) as u8, (x + y) as u8, 200, 255]
            })
            .collect();
        Texture {
            name: format!("{usage:?}"),
            usage,
            format: if usage == TextureUsage::Color {
                TextureFormat::Rgba8Srgb
            } else {
                TextureFormat::Rgba8
            },
            mips: vec![Mip {
                width: size,
                height: size,
                bytes,
            }],
        }
    }

    fn clip(index: u32) -> Clip {
        let rotation =
            |sample: u32| Quat::from_rotation_z(((sample + index) % CLIP_SAMPLES) as f32 / 4000.);
        Clip {
            name: format!("clip_{index}"),
            fps: 30,
            duration: (CLIP_SAMPLES - 1) as f32 / 30.,
            sample_count: CLIP_SAMPLES,
            tracks: (0..BONES)
                .map(|bone| BoneTrack {
                    bone,
                    translation: None,
                    rotation: Some(Track::Samples((0..CLIP_SAMPLES).map(rotation).collect())),
                })
                .collect(),
        }
    }

    pub fn run() -> Result<(), Error> {
        let options = options()?;
        let pack = assets::write_zpak(
            &character(&options),
            options.texture,
            &assets::RustBlockEncoder,
        )?;
        println!(
            "{} characters, {} KiB each, outline {}",
            options.models,
            pack.len() / 1024,
            options.outline
        );
        for scenario in ["arrive", "burst"] {
            if options
                .scenario
                .as_deref()
                .is_none_or(|only| only == scenario)
            {
                measure(&options, &pack, scenario)?;
            }
        }
        Ok(())
    }

    fn measure(options: &Options, pack: &[u8], scenario: &str) -> Result<(), Error> {
        let mut client = Headless::new(
            HeadlessConfig {
                gpu: Gpu::Any,
                size: [320, 180],
                trace_capacity: 4096,
                ..Default::default()
            },
            |cx: &mut InitCx<'_>| {
                cx.render.preset = Preset::High;
                cx.render.prewarm(&[]);
                let mut game = Characters {
                    models: Vec::new(),
                    rigs: Vec::new(),
                    load: false,
                    budget: options.budget,
                    burst: scenario == "burst",
                    released: false,
                    drawn: 0,
                };
                let graph = cx.anim.single_clip_graph("clip_0");
                for index in 0..options.models {
                    let path =
                        DataPath::from_bytes(format!("character_{index}.zpak"), pack.to_vec(), 0);
                    let id = cx.assets.reserve_path(path, None, false)?;
                    if options.outline {
                        cx.render.set_material_module(
                            id,
                            MaterialModule::stock_opaque().with_screen_outline(1.5, [0.; 3]),
                        );
                    }
                    let rig = cx.anim.add_rig(id, graph, &RigConfig::default());
                    let place = Vec3::new((index % 10) as f32 - 4.5, 0., (index / 10) as f32) * 1.5;
                    cx.anim.rig(rig).set_root(Affine3A::from_translation(place));
                    game.models.push(id);
                    game.rigs.push(rig);
                }
                Ok(game)
            },
        )?;
        if let Some(info) = client.adapter_info() {
            println!("{scenario}: {} ({:?})", info.name, info.backend);
        }
        let mut frames = Vec::new();
        let mut settled = 0;
        while settled < SETTLE {
            if frames.len() == SETTLE {
                client.game().load = true;
            }
            let models = client.game().models.clone();
            if let Some(error) = models.iter().find_map(|&id| client.assets().error(id)) {
                return Err(error.to_owned().into());
            }
            if frames.len() > 4000 {
                return Err("the characters did not load".into());
            }
            #[expect(clippy::disallowed_methods, reason = "this measures real time")]
            let started = Instant::now();
            client.try_step()?;
            frames.push(started.elapsed().as_secs_f64() * 1_000.);
            settled += usize::from(client.game().drawn == options.models);
            // A software GPU would otherwise fall behind and take the next frame's processor time.
            client.wait_gpu()?;
            std::thread::sleep(FRAME.saturating_sub(started.elapsed()));
        }
        let rows = client.traces().rows();
        if let Some(directory) = &options.csv {
            client.traces().save(&directory.join(scenario))?;
        }
        report(&frames[SETTLE..], &rows[SETTLE..]);
        Ok(())
    }

    /// What the frame thread spent, by stage. The rest of a frame is what no stage covers.
    fn stages(total: f64, row: &FrameRow) -> [(&'static str, f64); 7] {
        let render = row.phase_ms[7];
        [
            ("frame", total),
            // Takes finished models from the loader and binds their skeletons and clips.
            ("publish", row.phase_ms[0]),
            ("animate", row.phase_ms[4]),
            ("upload", row.render.model_upload_ms),
            ("pipelines", row.render.pipeline_ms),
            (
                "draw",
                render
                    - row.render.model_upload_ms.min(render)
                    - row.render.pipeline_ms.min(render),
            ),
            ("after", total - row.phase_ms.iter().sum::<f64>()),
        ]
    }

    fn report(frames: &[f64], rows: &[FrameRow]) {
        let stages: Vec<_> = frames
            .iter()
            .zip(rows)
            .map(|(&total, row)| stages(total, row))
            .collect();
        let worst = (0..frames.len())
            .max_by(|&a, &b| frames[a].total_cmp(&frames[b]))
            .expect("frames were measured");
        println!(
            "  {:<10}{:>10}{:>14}{:>10}{:>10}",
            "ms", "median", "worst frame", "highest", "all"
        );
        for (stage, (name, at_worst)) in stages[worst].iter().enumerate() {
            let mut values: Vec<_> = stages.iter().map(|row| row[stage].1).collect();
            let all: f64 = values.iter().sum();
            values.sort_by(f64::total_cmp);
            println!(
                "  {name:<10}{:>10.2}{at_worst:>14.2}{:>10.2}{all:>10.1}",
                values[values.len() / 2],
                values[values.len() - 1],
            );
        }
        let uploads = rows.iter().map(|row| row.model_uploads);
        println!(
            "  {} frames, {} over 33 ms, at most {} models uploaded in one, {} in the worst",
            frames.len(),
            frames.iter().filter(|&&ms| ms > 33.4).count(),
            uploads.max().unwrap_or(0),
            rows[worst].model_uploads,
        );
    }
}
