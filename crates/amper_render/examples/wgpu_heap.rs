//! Run with `--features amper_client_core/heap-scopes --example wgpu_heap -- gl` (or `vulkan`).
//! On Mesa, MESA_EXTENSION_OVERRIDE="-GL_ARB_buffer_storage -GL_EXT_buffer_storage"
//! exercises the GL backend's CPU mapping fallback used by WebGL2.
//! Add `WGPU_GL_FENCE_BEHAVIOR=AutoFinish` to model Amper's WebGL2 submission
//! retirement. Pass `split` after the backend to exercise a large mesh and mip.

#[cfg(not(target_arch = "wasm32"))]
use amper_client_core::Error;

#[cfg(not(target_arch = "wasm32"))]
fn main() -> Result<(), Error> {
    use amper_assets::{Assets, Bounds, Indices, Mesh, Mip, Model, Primitive, Texture, Vertex};
    use amper_client_core::{
        PaletteArena,
        heap::{Scope, Scoped, snapshot},
        heap_scope,
    };
    use amper_render::{
        FrameGpu, GpuCx, Look, ModelId, Preset, RenderSetup, Renderer, Scene, SceneOverlays, wgpu,
    };
    use glam::{Affine3A, Mat4, Vec3};
    use std::alloc::System;

    #[global_allocator]
    static ALLOC: Scoped<System> = Scoped::new(System);

    let report = |label| {
        let bytes = snapshot().scopes[Scope::Wgpu as usize].bytes;
        println!(
            "{label}: {} live, {} peak bytes",
            bytes.live_bytes, bytes.peak_bytes
        );
    };
    let mut descriptor = wgpu::InstanceDescriptor::new_without_display_handle_from_env();
    descriptor.backends = match std::env::args().nth(1).as_deref() {
        Some("gl") => wgpu::Backends::GL,
        Some("vulkan") => wgpu::Backends::VULKAN,
        _ => return Err("expected gl or vulkan".into()),
    };
    let (device, queue) = {
        heap_scope!(Wgpu);
        let instance = wgpu::Instance::new(descriptor);
        let adapter = pollster::block_on(instance.request_adapter(&Default::default()))?;
        println!("{:?}", adapter.get_info());
        pollster::block_on(adapter.request_device(&wgpu::DeviceDescriptor {
            required_limits:
                wgpu::Limits::downlevel_webgl2_defaults().using_resolution(adapter.limits()),
            ..Default::default()
        }))?
    };

    let split = std::env::args().nth(2).as_deref() == Some("split");
    const SIDE: u32 = 1024;
    const MODEL_COUNT: u32 = 24;
    let mut setup = RenderSetup::default();
    let mut scene = Scene::with_capacity(MODEL_COUNT as usize);
    for i in 0..MODEL_COUNT {
        let id = ModelId(i);
        let large = split && i == 0;
        let height = if large { SIDE + 7 } else { SIDE };
        let indices = if large {
            Indices::U32(vec![149_997, 149_998, 149_999])
        } else {
            Indices::U16(vec![0, 1, 2])
        };
        let vertices: Vec<_> = [[-0.09, -0.09, 0.5], [0.09, -0.09, 0.5], [0.0, 0.09, 0.5]]
            .into_iter()
            .cycle()
            .take(if large { 150_000 } else { 36_000 })
            .map(|position| Vertex {
                position,
                normal: [0, 32767],
                tangent: [32766, 0],
                uv: [0; 2],
                joints: [0; 4],
                weights: [255, 0, 0, 0],
            })
            .collect();
        setup.register_model(
            id,
            Model {
                meshes: vec![Mesh {
                    name: "triangle".into(),
                    lod: 0,
                    transform: Mat4::IDENTITY,
                    skinned: false,
                    primitives: vec![Primitive {
                        material: None,
                        bounds: Bounds {
                            min: Vec3::new(-0.09, -0.09, 0.5),
                            max: Vec3::new(0.09, 0.09, 0.5),
                        },
                        indices,
                        vertices,
                        uv_scale: [1.0; 2],
                        uv_offset: [0.0; 2],
                        uv1: None,
                        colors: vec![],
                    }],
                }],
                textures: vec![Texture {
                    name: "image".into(),
                    usage: amper_assets::TextureUsage::Color,
                    format: amper_assets::TextureFormat::Rgba8,
                    mips: vec![Mip {
                        width: SIDE,
                        height,
                        bytes: vec![255; (SIDE * height * 4) as usize],
                    }],
                }],
                ..Default::default()
            },
        );
        let x = i % 6;
        let y = i / 6;
        scene.mesh(
            id,
            Affine3A::from_translation(Vec3::new(x as f32 * 0.3 - 0.75, y as f32 * 0.4 - 0.6, 0.0)),
            &Look::default(),
        );
    }
    let gpu = GpuCx::new(&device, &queue);
    let format = wgpu::TextureFormat::Rgba8Unorm;
    let size = [128; 2];
    let output = device
        .create_texture(&wgpu::TextureDescriptor {
            label: Some("heap measurement"),
            size: wgpu::Extent3d {
                width: size[0],
                height: size[1],
                depth_or_array_layers: 1,
            },
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format,
            usage: wgpu::TextureUsages::RENDER_ATTACHMENT,
            view_formats: &[],
        })
        .create_view(&Default::default());
    report("device");
    let mut renderer = Renderer::new(&gpu, format, Preset::Medium, &setup)?;
    report("after model uploads");
    let mut encoder = device.create_command_encoder(&Default::default());
    let draws = renderer.encode(
        &gpu,
        &mut encoder,
        &output,
        &FrameGpu {
            time: Default::default(),
            size,
            scene: &scene,
            palettes: &PaletteArena::new(1, 1),
            view_projection: Mat4::IDENTITY,
            view: None,
            eye: None,
            render_scale: 1.0,
        },
        &Assets::default(),
        SceneOverlays::default(),
    )?;
    assert!(draws >= MODEL_COUNT as usize);
    let submission = heap_scope!(Wgpu, queue.submit([encoder.finish()]));
    report("after frame submission");
    device.poll(wgpu::PollType::Wait {
        submission_index: Some(submission),
        timeout: None,
    })?;
    report("after frame completion");
    Ok(())
}

#[cfg(target_arch = "wasm32")]
fn main() {}
