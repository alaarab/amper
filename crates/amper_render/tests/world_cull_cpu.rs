//! cargo test --release --locked -p amper_render --test world_cull_cpu -- --ignored --nocapture
use amper_assets::{Assets, Material};
use amper_client_core::{Error, FrameTime, PaletteArena};
use amper_render::{
    FrameGpu, GpuCx, Look, ModelId, PointLight, Preset, RenderSetup, Renderer, Scene,
    SceneOverlays, StaticWorldDesc, pipeline_stats::FrameStage, primitives, wgpu::*,
};
use glam::{Affine3A, Mat4, Vec3, camera::rh};
use pollster::block_on;

const MODELS: u32 = 64;
const SPACING: f32 = 4.;
const FRAMES: usize = 200;

/// Prints Prep time for static worlds of several sizes, seen from outside, from street level
/// and whole, without and with shadowed local lights.
#[test]
#[ignore = "measures real time; run by hand on an idle host"]
fn world_cull_cpu() -> Result<(), Error> {
    let instance = Instance::new(InstanceDescriptor::new_without_display_handle_from_env());
    let adapter = block_on(instance.request_adapter(&RequestAdapterOptions::default()))?;
    println!("{:?}", adapter.get_info());
    let (device, queue) = block_on(adapter.request_device(&DeviceDescriptor::default()))?;
    let gpu = GpuCx::new(&device, &queue);
    let format = TextureFormat::Rgba8Unorm;
    let output = device
        .create_texture(&TextureDescriptor {
            label: Some("world cull"),
            size: Extent3d {
                width: 64,
                height: 64,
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
    for i in 0..MODELS {
        let mut model = primitives::plane();
        model.materials.push(Material {
            base_color: [i as f32 / MODELS as f32, 0.6, 0.4, 1.],
            ..Default::default()
        });
        model.meshes[0].primitives[0].material = Some(0);
        setup.register_model(ModelId(i), model);
        setup.set_material_module(ModelId(i), primitives::lit_material_shadowed([1.; 3]));
    }
    let worlds = [1_000_u32, 8_000, 50_000].map(|count| {
        let side = (count as f32).sqrt().ceil() as u32;
        let half = side as f32 * SPACING * 0.5;
        let at = |i: u32| {
            let (x, z) = (i % side, i / side);
            Vec3::new(x as f32 * SPACING - half, 0., z as f32 * SPACING - half)
        };
        let meshes = (0..count)
            .map(|i| {
                // Neighbours use different models, as in a dressed level.
                let model = ModelId(i.wrapping_mul(2_654_435_761) >> 26);
                (model, Affine3A::from_translation(at(i)), Look::default())
            })
            .collect();
        (
            count,
            half,
            setup.build_static_world(&StaticWorldDesc { meshes }),
        )
    });
    let mut renderer = Renderer::new(&gpu, format, Preset::High, &setup)?;
    let assets = Assets::default();
    let palettes = PaletteArena::new(1, 1);
    for (count, half, world) in worlds {
        let street = rh::proj::directx::perspective(1.2, 1., 0.1, 150.);
        let outside = Vec3::new(0., 1.7, half + 100.);
        let above = Vec3::Y * 40.;
        let views = [
            (
                "none",
                outside,
                street * rh::view::look_at_mat4(outside, outside + Vec3::Z, Vec3::Y),
            ),
            (
                "street",
                Vec3::Y * 1.7,
                street * rh::view::look_at_mat4(Vec3::Y * 1.7, Vec3::new(0., 1.7, -1.), Vec3::Y),
            ),
            (
                "all",
                above,
                rh::proj::directx::orthographic(
                    -half - 5.,
                    half + 5.,
                    -half - 5.,
                    half + 5.,
                    1.,
                    100.,
                ) * rh::view::look_at_mat4(above, Vec3::ZERO, Vec3::NEG_Z),
            ),
        ];
        for (name, eye, view_projection) in views {
            for lights in [0, 2] {
                let mut scene = Scene::default();
                scene.set_world(world);
                for i in 0..lights {
                    scene.shadowed_point_light(
                        i,
                        PointLight {
                            position: Vec3::new(eye.x + i as f32 * 6. - 3., 3., eye.z - 4.),
                            color: [1.; 3],
                            radius: 12.,
                            intensity: 3.,
                        },
                    );
                }
                let mut prep = Vec::with_capacity(FRAMES);
                let mut jobs = 0;
                for i in 0..FRAMES + 20 {
                    let mut encoder =
                        device.create_command_encoder(&CommandEncoderDescriptor::default());
                    renderer.encode(
                        &gpu,
                        &mut encoder,
                        &output,
                        &FrameGpu {
                            time: FrameTime {
                                now: i as f64 / 60.,
                                ..Default::default()
                            },
                            size: [64, 64],
                            scene: &scene,
                            palettes: &palettes,
                            view_projection,
                            view: None::<Mat4>,
                            eye: Some(eye),
                            render_scale: 1.,
                        },
                        &assets,
                        SceneOverlays::default(),
                    )?;
                    // Nothing reads the picture: only the uploads are submitted.
                    drop(encoder);
                    queue.submit([]);
                    device.poll(PollType::Poll)?;
                    let stats = renderer.frame_stats();
                    jobs = stats.jobs;
                    if i >= 20 {
                        prep.push(stats.cpu_ms(FrameStage::Prep));
                    }
                }
                prep.sort_unstable_by(f64::total_cmp);
                println!(
                    "{count:>6} world jobs, view {name:<6}, {lights} shadowed lights: \
                     {jobs:>6} kept, Prep median {:.4} ms p95 {:.4} ms",
                    prep[FRAMES / 2],
                    prep[FRAMES * 95 / 100],
                );
            }
        }
    }
    Ok(())
}
