//! cargo test --release --locked -p amper_render --test prep_cpu -- --ignored --nocapture
use amper_assets::{Assets, Material};
use amper_client_core::{Error, FrameTime, PaletteArena, RigId};
use amper_render::{
    FrameGpu, GpuCx, Lod, Look, ModelId, PointLight, Preset, RenderSetup, Renderer, Scene,
    SceneOverlays,
    multimesh::{MultiMesh, Placement},
    pipeline_stats::FrameStage,
    primitives,
    wgpu::*,
};
use glam::{Affine3A, Mat4, Vec3, camera::rh};
use pollster::block_on;
use std::sync::Arc;
use web_time::Instant;

fn report(stage: &str, mut values: Vec<f64>) {
    values.sort_unstable_by(f64::total_cmp);
    let mid = values.len() / 2;
    let median = (values[mid - 1] + values[mid]) / 2.;
    println!(
        "{stage} mean {:.6} ms p95 {:.6} ms median {median:.6} ms",
        values.iter().sum::<f64>() / values.len() as f64,
        values[values.len() * 95 / 100 - 1]
    );
}

#[test]
#[ignore = "600 frames on a headless GPU"]
fn prep_cpu() -> Result<(), Error> {
    let instance = Instance::new(InstanceDescriptor::new_without_display_handle_from_env());
    let adapter = block_on(instance.request_adapter(&RequestAdapterOptions::default()))?;
    println!("{:?}", adapter.get_info());
    let (device, queue) = block_on(adapter.request_device(&DeviceDescriptor::default()))?;
    let gpu = GpuCx::new(&device, &queue);
    let format = TextureFormat::Rgba8Unorm;
    let output = device
        .create_texture(&TextureDescriptor {
            label: Some("prep"),
            size: Extent3d {
                width: 1920,
                height: 1080,
                depth_or_array_layers: 1,
            },
            mip_level_count: 1,
            sample_count: 1,
            dimension: TextureDimension::D2,
            format,
            usage: TextureUsages::RENDER_ATTACHMENT,
            view_formats: &[],
        })
        .create_view(&TextureViewDescriptor::default());
    let mut setup = RenderSetup::default();
    setup.preset = Preset::High;
    const MODELS: u32 = 96;
    for i in 0..MODELS {
        let mut model = primitives::plane();
        model.materials.push(Material {
            base_color: [(i % 20) as f32 / 20., 0.6, 0.4, 1.],
            ..Default::default()
        });
        let mesh = &mut model.meshes[0];
        mesh.primitives[0].material = Some(0);
        if i < 20 {
            mesh.skinned = true;
            for vertex in &mut mesh.primitives[0].vertices {
                vertex.weights = [255, 0, 0, 0];
            }
        }
        setup.register_model(ModelId(i), model);
        setup.set_material_module(ModelId(i), primitives::lit_material_shadowed([1.; 3]));
    }
    let mut renderer = Renderer::new(&gpu, format, Preset::High, &setup)?;
    let assets = Assets::default();
    let mut scene = Scene::default();
    let rig = RigId(1);
    let mut palettes = PaletteArena::new(1, 1);
    palettes.begin_frame();
    palettes.rig_mut(rig).unwrap()[0] = Mat4::IDENTITY;
    let look = Look::default();
    let root = |i: u32| {
        Affine3A::from_translation(Vec3::new(
            (i % 100) as f32 - 49.5,
            0.,
            (i / 100) as f32 - 24.5,
        ))
    };
    for i in 0..4500 {
        let model = ModelId(i % MODELS);
        if model.0 < 20 {
            scene.skinned_at(model, Lod::Lod0, rig, root(i), &look, look.payload());
        } else {
            scene.mesh(model, root(i), &look);
        }
    }
    Arc::new(MultiMesh::new(
        (4500..5000).map(|i| Placement::new(root(i), [1.; 4], [0.; 4])),
        16.,
        1.,
        0.,
    ))
    .submit(&mut scene, ModelId(20), [0.; 3], None);
    for i in 0..16 {
        scene.light(PointLight {
            position: Vec3::new((i % 4) as f32 * 24. - 36., 4., (i / 4) as f32 * 12. - 18.),
            color: [1.; 3],
            radius: 12.,
            intensity: 3.,
        });
    }
    let eye = Vec3::Y * 40.;
    let view = rh::view::look_at_mat4(eye, Vec3::ZERO, Vec3::NEG_Z);
    let projection = rh::proj::directx::orthographic(-50., 50., -28.125, 28.125, 1., 100.);
    let mut prep = Vec::with_capacity(600);
    let mut finish = Vec::with_capacity(600);
    let warm: usize = std::env::var("WARM").map_or(60, |v| v.parse().unwrap());
    let count: usize = std::env::var("FRAMES").map_or(600, |v| v.parse().unwrap());
    for i in 0..warm + count {
        let mut encoder = device.create_command_encoder(&CommandEncoderDescriptor::default());
        let run = if i >= warm { measured_encode } else { plain_encode };
        let draws = run(&mut renderer,
            &gpu,
            &mut encoder,
            &output,
            &FrameGpu {
                time: FrameTime {
                    now: i as f64 / 60.,
                    ..Default::default()
                },
                size: [1920, 1080],
                scene: &scene,
                palettes: &palettes,
                view_projection: projection * view,
                view: Some(view),
                eye: Some(eye),
                render_scale: 1.,
            },
            &assets,
            SceneOverlays::default(),
        )?;
        let mut stats = renderer.frame_stats();
        #[expect(
            clippy::disallowed_methods,
            reason = "Measure encoder finish in this ignored benchmark"
        )]
        // wall-clock: real time spent closing the encoder, reported without a threshold.
        let start = Instant::now();
        let commands = if i >= warm { measured_finish(encoder) } else { encoder.finish() };
        stats.record_cpu(FrameStage::Finish, start.elapsed());
        queue.submit([commands]);
        if i == warm {
            println!("draws {draws} jobs {}", stats.jobs);
        }
        if i >= warm {
            prep.push(stats.cpu_ms(FrameStage::Prep));
            finish.push(stats.cpu_ms(FrameStage::Finish));
        }
    }
    report("Prep", prep);
    report("Finish", finish);
    Ok(())
}

#[inline(never)]
fn measured_encode(r: &mut Renderer, gpu: &GpuCx<'_>, e: &mut CommandEncoder, o: &TextureView, f: &FrameGpu<'_>, a: &Assets, s: SceneOverlays<'_>) -> Result<usize, Error> {
    std::hint::black_box(r.encode(gpu, e, o, f, a, s))
}
#[inline(never)]
fn plain_encode(r: &mut Renderer, gpu: &GpuCx<'_>, e: &mut CommandEncoder, o: &TextureView, f: &FrameGpu<'_>, a: &Assets, s: SceneOverlays<'_>) -> Result<usize, Error> {
    std::hint::black_box(r.encode(gpu, e, o, f, a, s)).map(|v| v + std::hint::black_box(0))
}
#[inline(never)]
fn measured_finish(e: CommandEncoder) -> CommandBuffer {
    #[expect(clippy::disallowed_methods, reason = "bench")]
    std::hint::black_box(e.finish())
}
