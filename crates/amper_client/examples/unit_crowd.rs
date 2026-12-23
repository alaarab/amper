//! Measure many animated units from real model files: loading, memory and a settled frame.
//!
//! ```text
//! cargo run --release -p amper_client --example unit_crowd --features heap-scopes -- --units 200 path/to/*.apak
//! ```
//!
//! Give it the GLB or APAK files a game ships. Each unit gets its own rig and plays the first
//! clip of its model. It draws without a window, on the adapter `WGPU_BACKEND` allows, with the
//! engine's stock material. Compare two engine versions
//! on the same quiet computer and with the same files; one run alone says little.
//!
//! `--units <n>` is how many stand in the scene, `--frames <n>` how many settled frames count.
//! `--drop-clips` turns `AppConfig::keep_model_clips` off.

#[cfg(target_arch = "wasm32")]
fn main() {}

#[cfg(not(target_arch = "wasm32"))]
#[global_allocator]
static ALLOCATOR: amper_client::core::heap::Scoped<std::alloc::System> =
    amper_client::core::heap::Scoped::new(std::alloc::System);

#[cfg(not(target_arch = "wasm32"))]
fn main() -> Result<(), amper_client::Error> {
    bench::run()
}

#[cfg(not(target_arch = "wasm32"))]
mod bench {
    use amper_client::{
        DataPath, Error,
        anim::{RigConfig, RigId},
        app::{AppConfig, Game, InitCx, PresentCx, SimCx, UiCx},
        assets,
        capture::trace::FrameRow,
        core::heap,
        glam::{Affine3A, Vec3, camera::rh},
        headless::{Gpu, Headless, HeadlessConfig},
        render::{Lod, Look, ModelId, Preset},
    };
    use std::{path::PathBuf, time::Instant};

    /// Drawn before the measured frames, so pipelines and uploads are done.
    const SETTLE: usize = 60;
    const MIB: f64 = 1024. * 1024.;

    struct Crowd {
        models: Vec<ModelId>,
        units: Vec<(ModelId, RigId)>,
        load: bool,
        ready: bool,
    }

    impl Game for Crowd {
        fn simulate(&mut self, _: &mut SimCx<'_>) {}

        fn present(&mut self, cx: &mut PresentCx<'_>) {
            if std::mem::take(&mut self.load) {
                for &id in &self.models {
                    cx.assets.load(id).expect("the ID was reserved");
                }
            }
            self.ready = self.models.iter().all(|&id| cx.assets.model_complete(id));
            if self.ready {
                for &(model, rig) in &self.units {
                    cx.scene.skinned(model, Lod::Lod0, rig, &Look::default());
                }
            }
            cx.camera.set_matrices(
                rh::view::look_at_mat4(Vec3::new(0., 26., 26.), Vec3::ZERO, Vec3::Y),
                rh::proj::directx::perspective(0.9, 16. / 9., 0.1, 200.),
            );
        }

        fn ui(&mut self, _: &mut UiCx<'_>) {}
    }

    pub fn run() -> Result<(), Error> {
        let (mut units, mut frames, mut keep_clips) = (200, 300, true);
        let mut files = Vec::<PathBuf>::new();
        let mut args = std::env::args().skip(1);
        while let Some(arg) = args.next() {
            let mut number = || -> Result<usize, Error> {
                let value = args.next().ok_or_else(|| format!("{arg} needs a value"))?;
                Ok(value.parse()?)
            };
            match arg.as_str() {
                "--units" => units = number()?.max(1),
                "--drop-clips" => keep_clips = false,
                "--frames" => frames = number()?.max(1),
                _ if arg.starts_with("--") => return Err(format!("unknown option {arg}").into()),
                _ => files.push(arg.into()),
            }
        }
        // Names, joints and first clips, read before anything is measured. Rigid models are left
        // out: this is about units that move.
        let mut models = Vec::new();
        let mut joints = 1;
        for path in files {
            let size = std::fs::metadata(&path)?.len();
            let model = assets::read_model(&DataPath::new(&path), None)?;
            if let (Some(skin), Some(clip)) = (&model.skin, model.clips.first()) {
                joints = joints.max(skin.joints.len());
                models.push((path, size, clip.name.clone()));
            }
        }
        if models.is_empty() {
            return Err("name at least one GLB or APAK file with a skeleton and a clip".into());
        }
        println!(
            "{units} units of {} models, {:.1} MiB of files, at most {joints} joints",
            models.len(),
            models.iter().map(|&(_, size, _)| size).sum::<u64>() as f64 / MIB,
        );
        measure(models, units, frames, joints, keep_clips)
    }

    fn measure(
        files: Vec<(PathBuf, u64, String)>,
        units: usize,
        frames: usize,
        joints: usize,
        keep_clips: bool,
    ) -> Result<(), Error> {
        let mut app = AppConfig {
            keep_model_clips: keep_clips,
            ..AppConfig::default()
        };
        app.capacities.rigs = app.capacities.rigs.max(units);
        app.capacities.joints_per_rig = app.capacities.joints_per_rig.max(joints);
        let mut client = Headless::new(
            HeadlessConfig {
                app,
                gpu: Gpu::Any,
                size: [1280, 720],
                trace_capacity: SETTLE + frames,
                ..Default::default()
            },
            |cx: &mut InitCx<'_>| {
                cx.render.preset = Preset::High;
                let mut models = Vec::new();
                for (path, _, clip) in files {
                    let id = cx.assets.reserve_path(DataPath::new(path), None, false)?;
                    models.push((id, cx.anim.single_clip_graph(&clip)));
                }
                let side = (units as f32).sqrt().ceil() as usize;
                let units = (0..units)
                    .map(|index| {
                        let (model, graph) = models[index % models.len()];
                        let rig = cx.anim.add_rig(model, graph, &RigConfig::default());
                        let [x, z] = [index % side, index / side]
                            .map(|at| (at as f32 - side as f32 / 2.) * 1.6);
                        let mut unit = cx.anim.rig(rig);
                        unit.set_root(Affine3A::from_translation(Vec3::new(x, 0., z)));
                        (model, rig)
                    })
                    .collect();
                Ok(Crowd {
                    models: models.into_iter().map(|(id, _)| id).collect(),
                    units,
                    load: false,
                    ready: false,
                })
            },
        )?;
        if let Some(info) = client.adapter_info() {
            println!("{} ({:?})", info.name, info.backend);
        }
        #[expect(clippy::disallowed_methods, reason = "this measures real time")]
        let started = Instant::now();
        let models = client.game().models.clone();
        client.game().load = true;
        let mut steps = 0;
        while !client.game().ready {
            client.try_step()?;
            if let Some(error) = models.iter().find_map(|&id| client.assets().error(id)) {
                return Err(error.to_owned().into());
            }
            steps += 1;
            if started.elapsed().as_secs() > 120 {
                return Err("the models did not load in two minutes".into());
            }
        }
        client.wait_gpu()?;
        println!(
            "load      {:>9.1} ms over {steps} frames, first full frame included",
            started.elapsed().as_secs_f64() * 1_000.
        );
        for _ in 0..SETTLE {
            client.try_step()?;
            client.wait_gpu()?;
        }
        let allocations = heap::allocations();
        for _ in 0..frames {
            client.try_step()?;
            // A software GPU would otherwise fall behind and take the next frame's processor time.
            client.wait_gpu()?;
        }
        let allocations = heap::allocations() - allocations;
        report(client.traces().rows(), frames);
        println!(
            "allocated {:>9.1} per frame",
            allocations as f64 / frames as f64
        );
        let memory = heap::snapshot();
        println!(
            "memory    {:>9.1} MiB now, {:.1} MiB at the most",
            memory.total.live_bytes as f64 / MIB,
            memory.total.peak_bytes as f64 / MIB,
        );
        for scope in memory.scopes.iter() {
            if scope.bytes.live_bytes as f64 > 0.1 * MIB {
                println!(
                    "  {:<14}{:>6.1} MiB now, {:.1} MiB at the most",
                    scope.scope,
                    scope.bytes.live_bytes as f64 / MIB,
                    scope.bytes.peak_bytes as f64 / MIB,
                );
            }
        }
        if let Some(gpu) = client.gpu_memory(8) {
            println!(
                "GPU       {:>9.1} MiB used, {:.1} MiB reserved",
                gpu.allocated_bytes as f64 / MIB,
                gpu.reserved_bytes as f64 / MIB,
            );
            for part in gpu.largest_allocations {
                println!("  {:>8.1} MiB  {}", part.size as f64 / MIB, part.name);
            }
        }
        Ok(())
    }

    fn report(rows: &[FrameRow], frames: usize) {
        let rows = &rows[rows.len().saturating_sub(frames)..];
        let line = |name: &str, value: &dyn Fn(&FrameRow) -> f64| {
            let mut values: Vec<_> = rows.iter().map(value).collect();
            values.sort_by(f64::total_cmp);
            println!(
                "{name:<10}{:>9.3} median {:>9.3} p95",
                values[values.len() / 2],
                values[(values.len() * 95 / 100).min(values.len() - 1)],
            );
        };
        line("draws", &|row| row.draws as f64);
        line("jobs", &|row| row.render.jobs as f64);
        line("poses KiB", &|row| row.palette_bytes as f64 / 1024.);
        line("animate ms", &|row| row.anim.total_ms);
        line("  sample", &|row| row.anim.sample_ms);
        line("  blend", &|row| row.anim.blend_ms);
        line("render ms", &|row| row.phase_ms[7]);
        line("frame ms", &|row| row.phase_ms.iter().sum());
    }
}
