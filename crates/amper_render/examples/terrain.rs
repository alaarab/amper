//! Render a procedural terrain to a PNG. Pass --gl or --pbr to compare paths.
use amper_assets::Assets;
use amper_client_core::{Error, PaletteArena};
use amper_render::{
    FrameGpu, GpuCx, ModelId, Preset, RenderSetup, Renderer, Scene, SceneOverlays,
    terrain::{Landscape, Shading},
    wgpu::*,
};
use glam::{Vec3, camera::rh};
use pollster::block_on;
use std::time::Duration;

const SIDE: u32 = 768;
const FORMAT: TextureFormat = TextureFormat::Rgba8Unorm;

#[path = "terrain_web/field.rs"]
mod field;
use field::{field, png};
fn main() -> Result<(), Error> {
    let gi = std::env::args().any(|a| a == "--gi");
    let gl = std::env::args().any(|a| a == "--gl");
    let shading = if std::env::args().any(|a| a == "--pbr") {
        Shading::Pbr
    } else {
        Shading::Stylized
    };
    let mut setup = RenderSetup::default();
    setup.preset = Preset::High;
    setup.set_lighting(
        &amper_render::Lighting {
            sun_color: [1., 0.91, 0.78],
            sun_intensity: 1.25,
            ambient: [0.24, 0.32, 0.43],
            ..Default::default()
        }
        .sun_toward(Vec3::new(-1., 0.85, 0.3)),
    );
    setup.set_clear_color([0.59, 0.78, 0.91, 1.]);
    let field = field(gl || setup.preset == Preset::Mobile)?;
    let mut assets = Assets::default();
    let mut scene = Scene::default();
    let eye = Vec3::new(117., 71., 201.);
    let view = rh::view::look_at_mat4(eye, Vec3::new(94., 24., 108.), Vec3::Y);
    let projection = rh::proj::directx::perspective(0.91, 1., 0.2, 400.);
    #[cfg(not(target_arch = "wasm32"))]
    if std::env::args().any(|a| a == "--stream") {
        use amper_assets::terrain::stream::{PAGE_BYTES, Stream, export};
        use amper_render::terrain::stream::LandscapeStream;
        let dir = std::path::PathBuf::from(format!(".scratch/terrain-demo-{}", std::process::id()));
        export(&dir, &field)?;
        let mut land = Stream::open(&dir, 36 * PAGE_BYTES, 0.7)?;
        let mut cache =
            LandscapeStream::painted(&mut assets, &mut setup, &field, &land, shading, gl)?;
        for _ in 0..5000 {
            if land.update([eye.x, eye.z], 6)? {
                break;
            }
            std::thread::sleep(Duration::from_millis(1));
        }
        if land.pages().len() != 36 {
            return Err("terrain load timeout".into());
        }
        for _ in 0..5000 {
            scene.clear();
            cache.draw(&mut assets, &mut scene, &land, eye, setup.preset, gl)?;
            if cache.ready(&land) {
                break;
            }
            std::thread::sleep(Duration::from_millis(1));
        }
        if !cache.ready(&land) {
            return Err("terrain mesh timeout".into());
        }
        eprintln!(
            "{} streamed chunks, {} bytes",
            scene.instance_count(),
            cache.gpu_bytes()
        );
        std::fs::remove_dir_all(dir)?;
    }
    if scene.instance_count() == 0 {
        let world = Landscape::register(&mut setup, &field, ModelId(100), shading, gl);
        world.draw(&mut scene, projection * view, eye);
        eprintln!(
            "{} chunks, {} bytes",
            scene.instance_count(),
            world.gpu_bytes
        );
    }
    if gi {
        scene.gi_volume = Some((
            amper_render::gi::Volume {
                spacing: 4.,
                budget_us: 5000,
                ..Default::default()
            },
            amper_render::gi::DebugView::Off,
        ));
        scene.gi_sky = Vec3::new(0.24, 0.32, 0.43);
        scene.gi_open_world = true;
        Landscape::submit_gi(&mut scene, &field, eye);
    }
    let adapter = amper_render::instance::offscreen()?.adapter;
    let (device, queue) = block_on(adapter.request_device(&DeviceDescriptor {
        required_limits: if gi {
            Limits::default()
        } else {
            Limits::downlevel_webgl2_defaults()
        },
        ..Default::default()
    }))?;
    let gpu = GpuCx::new(&device, &queue);
    let mut renderer = Renderer::new(&gpu, FORMAT, setup.preset, &setup)?;
    let size = Extent3d {
        width: SIDE,
        height: SIDE,
        depth_or_array_layers: 1,
    };
    let image = gpu.device.create_texture(&TextureDescriptor {
        label: Some("terrain"),
        size,
        mip_level_count: 1,
        sample_count: 1,
        dimension: TextureDimension::D2,
        format: FORMAT,
        usage: TextureUsages::RENDER_ATTACHMENT | TextureUsages::COPY_SRC,
        view_formats: &[],
    });
    let buffer = gpu.device.create_buffer(&BufferDescriptor {
        label: Some("terrain"),
        size: (SIDE * SIDE * 4).into(),
        usage: BufferUsages::MAP_READ | BufferUsages::COPY_DST,
        mapped_at_creation: false,
    });
    let mut encoder = gpu
        .device
        .create_command_encoder(&CommandEncoderDescriptor::default());
    // Let the near and far probe histories settle for the comparison.
    for _ in 0..if gi { 16 } else { 1 } {
        renderer.encode(
            &gpu,
            &mut encoder,
            &image.create_view(&TextureViewDescriptor::default()),
            &FrameGpu {
                time: Default::default(),
                size: [SIDE; 2],
                scene: &scene,
                palettes: &PaletteArena::new(0, 0),
                view_projection: projection * view,
                view: Some(view),
                eye: Some(eye),
                render_scale: 1.0,
            },
            &assets,
            SceneOverlays::default(),
        )?;
        gpu.queue.submit([encoder.finish()]);
        encoder = gpu
            .device
            .create_command_encoder(&CommandEncoderDescriptor::default());
    }
    encoder.copy_texture_to_buffer(
        image.as_image_copy(),
        TexelCopyBufferInfo {
            buffer: &buffer,
            layout: TexelCopyBufferLayout {
                offset: 0,
                bytes_per_row: Some(SIDE * 4),
                rows_per_image: Some(SIDE),
            },
        },
        size,
    );
    let submit = gpu.queue.submit([encoder.finish()]);
    let slice = buffer.slice(..);
    let (tx, rx) = std::sync::mpsc::sync_channel(1);
    slice.map_async(MapMode::Read, move |result| tx.send(result).unwrap());
    gpu.device.poll(PollType::Wait {
        submission_index: Some(submit),
        timeout: Some(Duration::from_secs(30)),
    })?;
    rx.recv_timeout(Duration::from_secs(30))??;
    png(
        std::fs::File::create(if gi {
            ".scratch/terrain.png"
        } else {
            "terrain.png"
        })?,
        SIDE,
        false,
        &slice.get_mapped_range()?,
    )
}

#[test]
fn terrain_frame_and_memory_budgets() -> Result<(), Error> {
    let terrain = field(false)?;
    let mut previous = usize::MAX;
    for (preset, gl) in [
        (Preset::High, false),
        (Preset::Medium, false),
        (Preset::Mobile, true),
    ] {
        let mut setup = RenderSetup::default();
        setup.preset = preset;
        let world = Landscape::register(&mut setup, &terrain, ModelId(100), Shading::Pbr, gl);
        assert!(world.gpu_bytes < 4 * 1024 * 1024);
        assert!(world.gpu_bytes <= previous);
        if gl {
            assert!(world.gpu_bytes < previous);
        }
        previous = world.gpu_bytes;
        let mut scene = Scene::default();
        let eye = Vec3::new(96., 64., 160.);
        let proj = rh::proj::directx::perspective(0.9, 1., 0.2, 400.);
        let view = rh::view::look_at_mat4(eye, Vec3::new(96., 0., 70.), Vec3::Y);
        let start = std::time::Instant::now();
        for _ in 0..200 {
            scene.clear();
            world.draw(&mut scene, proj * view, eye);
            assert!((1..36).contains(&scene.instance_count()));
        }
        let frame = start.elapsed() / 200;
        eprintln!(
            "{preset:?}: {frame:?} submission, {} bytes",
            world.gpu_bytes
        );
        assert!(frame < Duration::from_millis(2));
        scene.clear();
        world.draw(
            &mut scene,
            proj * rh::view::look_at_mat4(eye, eye + Vec3::Y, Vec3::Z),
            eye,
        );
        assert_eq!(scene.instance_count(), 0);
    }
    Ok(())
}
