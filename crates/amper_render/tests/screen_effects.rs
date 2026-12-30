#![cfg(any(target_os = "linux", target_os = "macos"))]

use amper_assets::{Assets, Bounds, Indices, Mesh, Model, Primitive, Vertex};
use amper_client_core::{Error, PaletteArena};
use amper_render::environment::Effects;
use amper_render::{
    FilmGrain, FrameGpu, GpuCx, Look, MaterialModule, MaterialPass, MaterialPhase, ModelId,
    PassContributor, PassId, Preset, RenderSetup, Renderer, Scene, SceneGpu, SceneOverlays,
    ScreenMultiply, SsaoNormals, SsaoSettings, TransparentDraw, wgpu::*,
};
use glam::{Affine3A, Mat4, Vec3, camera::rh};
use pollster::block_on;

const SIDE: u32 = 64;
const FORMAT: TextureFormat = TextureFormat::Rgba8Unorm;

fn device() -> Result<(Device, Queue), Error> {
    device_with(Features::empty())
}

fn device_with(required_features: Features) -> Result<(Device, Queue), Error> {
    let mut descriptor = InstanceDescriptor::new_without_display_handle_from_env();
    descriptor.backends = if cfg!(target_os = "macos") {
        Backends::METAL
    } else {
        Backends::VULKAN
    };
    let instance = Instance::new(descriptor);
    let adapter = block_on(instance.request_adapter(&RequestAdapterOptions {
        force_fallback_adapter: cfg!(target_os = "linux"),
        ..Default::default()
    }))?;
    Ok(block_on(adapter.request_device(&DeviceDescriptor {
        required_features,
        required_limits: Limits::downlevel_defaults(),
        ..Default::default()
    }))?)
}

fn capture(
    gpu: &GpuCx<'_>,
    renderer: &mut Renderer,
    scene: &Scene,
    overlays: SceneOverlays<'_>,
) -> Result<Vec<u8>, Error> {
    capture_at(gpu, renderer, scene, overlays, 0.0)
}

fn capture_at(
    gpu: &GpuCx<'_>,
    renderer: &mut Renderer,
    scene: &Scene,
    overlays: SceneOverlays<'_>,
    now: f64,
) -> Result<Vec<u8>, Error> {
    capture_size(gpu, renderer, scene, overlays, now, [SIDE; 2])
}

fn capture_size(
    gpu: &GpuCx<'_>,
    renderer: &mut Renderer,
    scene: &Scene,
    overlays: SceneOverlays<'_>,
    now: f64,
    [width, height]: [u32; 2],
) -> Result<Vec<u8>, Error> {
    capture_camera::<false>(
        gpu,
        renderer,
        scene,
        overlays,
        now,
        [width, height],
        Vec3::ZERO,
    )
}

fn capture_camera<const PERSPECTIVE: bool>(
    gpu: &GpuCx<'_>,
    renderer: &mut Renderer,
    scene: &Scene,
    overlays: SceneOverlays<'_>,
    now: f64,
    [width, height]: [u32; 2],
    pan: Vec3,
) -> Result<Vec<u8>, Error> {
    capture_scaled::<PERSPECTIVE>(
        gpu,
        renderer,
        scene,
        overlays,
        now,
        [width, height],
        (pan, 1.),
    )
}

fn capture_scaled<const PERSPECTIVE: bool>(
    gpu: &GpuCx<'_>,
    renderer: &mut Renderer,
    scene: &Scene,
    overlays: SceneOverlays<'_>,
    now: f64,
    [width, height]: [u32; 2],
    (pan, render_scale): (Vec3, f32),
) -> Result<Vec<u8>, Error> {
    capture_pose::<PERSPECTIVE, 10>(
        gpu,
        renderer,
        scene,
        overlays,
        now,
        [width, height],
        (pan, render_scale),
        &PaletteArena::new(0, 0),
    )
}

#[allow(clippy::too_many_arguments)]
fn capture_pose<const PERSPECTIVE: bool, const FAR: u32>(
    gpu: &GpuCx<'_>,
    renderer: &mut Renderer,
    scene: &Scene,
    overlays: SceneOverlays<'_>,
    now: f64,
    [width, height]: [u32; 2],
    (pan, render_scale): (Vec3, f32),
    palettes: &PaletteArena,
) -> Result<Vec<u8>, Error> {
    let size = Extent3d {
        width,
        height,
        depth_or_array_layers: 1,
    };
    let image = gpu.device.create_texture(&TextureDescriptor {
        label: Some("screen effects readback"),
        size,
        mip_level_count: 1,
        sample_count: 1,
        dimension: TextureDimension::D2,
        format: FORMAT,
        usage: TextureUsages::RENDER_ATTACHMENT | TextureUsages::COPY_SRC,
        view_formats: &[],
    });
    let buffer = gpu.device.create_buffer(&BufferDescriptor {
        label: Some("screen effects readback"),
        size: (width * height * 4).into(),
        usage: BufferUsages::MAP_READ | BufferUsages::COPY_DST,
        mapped_at_creation: false,
    });
    let mut encoder = gpu
        .device
        .create_command_encoder(&CommandEncoderDescriptor::default());
    let eye = pan + Vec3::new(0.0, 0.0, 4.0);
    let view = rh::view::look_at_mat4(eye, pan, Vec3::Y);
    let projection = if PERSPECTIVE {
        rh::proj::directx::perspective(0.49, 1.0, 0.1, FAR as f32)
    } else {
        rh::proj::directx::orthographic(-1.0, 1.0, -1.0, 1.0, 0.1, 10.0)
    };
    renderer.encode(
        gpu,
        &mut encoder,
        &image.create_view(&TextureViewDescriptor::default()),
        &FrameGpu {
            time: amper_client_core::FrameTime {
                now,
                ..Default::default()
            },
            size: [width, height],
            scene,
            palettes,
            view_projection: projection * view,
            view: Some(view),
            eye: Some(eye),
            render_scale,
        },
        &Assets::default(),
        overlays,
    )?;
    encoder.copy_texture_to_buffer(
        image.as_image_copy(),
        TexelCopyBufferInfo {
            buffer: &buffer,
            layout: TexelCopyBufferLayout {
                offset: 0,
                bytes_per_row: Some(width * 4),
                rows_per_image: Some(height),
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
        timeout: Some(std::time::Duration::from_secs(60)),
    })?;
    rx.recv_timeout(std::time::Duration::from_secs(60))??;
    Ok(slice.get_mapped_range()?.to_vec())
}

fn pixel(image: &[u8], x: u32, y: u32) -> [u8; 4] {
    let i = ((y * SIDE + x) * 4) as usize;
    image[i..i + 4].try_into().unwrap()
}

fn crease() -> Model {
    let vertices = [
        [-1.0, -1.0, 0.8],
        [0.0, -1.0, 0.0],
        [1.0, -1.0, 0.8],
        [-1.0, 1.0, 0.8],
        [0.0, 1.0, 0.0],
        [1.0, 1.0, 0.8],
    ]
    .into_iter()
    .map(|position| Vertex {
        position,
        normal: [0, 0],
        tangent: [32766, 0],
        uv: [0; 2],
        joints: [0; 4],
        weights: [255, 0, 0, 0],
    })
    .collect();
    Model {
        meshes: vec![Mesh {
            name: "fold".into(),
            lod: 0,
            transform: Mat4::IDENTITY,
            skinned: false,
            primitives: vec![Primitive {
                material: None,
                bounds: Bounds {
                    min: Vec3::new(-1.0, -1.0, 0.0),
                    max: Vec3::new(1.0, 1.0, 0.8),
                },
                vertices,
                indices: Indices::U16(vec![0, 1, 3, 3, 1, 4, 1, 2, 4, 4, 2, 5]),
                uv_scale: [1.0; 2],
                uv_offset: [0.0; 2],
                uv1: None,
                colors: vec![],
            }],
        }],
        ..Default::default()
    }
}

#[test]
fn depth_ssao_darkens_a_crease_and_leaves_planar_pixels_unchanged() -> Result<(), Error> {
    let (device, queue) = device()?;
    let gpu = GpuCx::new(&device, &queue);
    let id = ModelId(0xff00);
    let mut setup = RenderSetup::default();
    setup.register_model(id, crease());
    setup.set_material_module(
        id,
        MaterialModule {
            label: "unlit fold".into(),
            source:
                "@fragment fn unlit(v: Fragment) -> @location(0) vec4<f32> { return vec4(1.0); }"
                    .into(),
            passes: vec![MaterialPass::new(
                MaterialPhase::Opaque,
                "mesh_vertex",
                Some("unlit"),
            )],
            textures: vec![],
        },
    );
    let mut scene = Scene::default();
    scene.mesh(id, Affine3A::IDENTITY, &Look::default());
    let settings = SsaoSettings {
        radius: 0.55,
        intensity: 2.5,
        samples: 32,
        ..Default::default()
    };
    for preset in [Preset::High, Preset::Medium] {
        setup.post.ssao = None;
        let mut renderer = Renderer::new(&gpu, FORMAT, preset, &setup)?;
        let unoccluded = capture(&gpu, &mut renderer, &scene, SceneOverlays::default())?;
        assert_eq!(pixel(&unoccluded, 30, 32), [255; 4]);
        setup.post.ssao = Some(settings);
        for source in [
            SsaoNormals::DepthLow,
            SsaoNormals::DepthMedium,
            SsaoNormals::DepthHigh,
        ] {
            setup.ssao_normals = source;
            let mut renderer = Renderer::new(&gpu, FORMAT, preset, &setup)?;
            let image = capture(&gpu, &mut renderer, &scene, SceneOverlays::default())?;
            let planar = pixel(&image, 14, 32)[0];
            let fold = pixel(&image, 30, 32)[0];
            assert!(planar >= 253, "{preset:?}/{source:?} flat pixel {planar}");
            assert!(fold < 245, "{preset:?}/{source:?} crease pixel {fold}");
        }
    }
    Ok(())
}

fn corner() -> (RenderSetup, Scene) {
    corner_with_receiver(0.65)
}

fn corner_with_receiver(gray: f32) -> (RenderSetup, Scene) {
    let id = ModelId(0xff01);
    let mut setup = RenderSetup::default();
    setup.register_model(id, crease());
    setup.set_material_module(id, MaterialModule {
        label: "red fold".into(),
        source: "@fragment fn corner(v: Fragment) -> @location(0) vec4<f32> { return select(vec4(vec3(GRAY), 1.0), vec4(0.85, 0.1, 0.1, 1.0), v.world.x > 0.0); }".replace("GRAY", &format!("{gray:?}")).into(),
        passes: vec![MaterialPass::new(MaterialPhase::Opaque, "mesh_vertex", Some("corner"))],
        textures: vec![],
    });
    let mut scene = Scene::default();
    scene.mesh(id, Affine3A::IDENTITY, &Look::default());
    setup.ssao_normals = SsaoNormals::DepthMedium;
    setup.post.ao = amper_render::Ao::Gtao;
    setup.post.ssao = Some(SsaoSettings {
        radius: 0.55,
        ..Default::default()
    });
    (setup, scene)
}

fn switch_environment(before: Effects, after: Effects) -> Result<(), Error> {
    let (device, queue) = device()?;
    let gpu = GpuCx::new(&device, &queue);
    let (mut setup, mut scene) = corner();
    setup.post.input = amper_render::PostInput::Linear;
    before.configure(&mut setup);
    let mut live = Renderer::new(&gpu, FORMAT, Preset::High, &setup)?;
    after.configure(&mut setup);
    let mut fresh = Renderer::new(&gpu, FORMAT, Preset::High, &setup)?;

    // Compare the first complete frame and the next history sample. Compilation can
    // take any number of frames, so waiting must not advance a new effect's history.
    let mut draw =
        |renderer: &mut Renderer, effects: Effects, fallback: Option<&[u8]>| -> Result<_, Error> {
            effects.apply(&mut scene, [0.15, 0.35, 0.85]);
            #[allow(clippy::disallowed_methods)]
            // wall-clock: hang guard for a background pipeline that never finishes.
            let start = std::time::Instant::now();
            let first = loop {
                let image = capture(&gpu, renderer, &scene, SceneOverlays::default())?;
                if renderer.environment_ready() {
                    break image;
                }
                if let Some(clear) = fallback {
                    assert!(image == clear, "unfinished effect changed the picture");
                }
                assert!(
                    start.elapsed().as_secs() < 60,
                    "environment pipeline stalled"
                );
            };
            let counts = renderer.pipeline_counts();
            let second = capture(&gpu, renderer, &scene, SceneOverlays::default())?;
            assert_eq!(renderer.pipeline_counts(), counts);
            Ok([first, second])
        };
    let original = draw(&mut live, before, None)?;
    let original_passes = live.frame_stats().passes;
    let expected = draw(&mut fresh, after, None)?;
    assert!(original != expected, "effect made no visible change");
    let counts = live.pipeline_counts();
    let clear = (before.ao == amper_render::Ao::Off && before.fog_density.is_none())
        .then_some(original[0].as_slice());
    let switched = draw(&mut live, after, clear)?;
    assert!(switched == expected, "switch differs from fresh setup");
    assert_eq!(live.frame_stats().passes, fresh.frame_stats().passes);
    if before.ao == after.ao && before.ssil != after.ssil {
        assert_eq!(
            live.pipeline_counts(),
            counts,
            "SSIL uses the GTAO pipelines"
        );
    }
    assert!(
        draw(&mut live, before, None)? == original,
        "switch back differs"
    );
    assert_eq!(live.frame_stats().passes, original_passes);
    Ok(())
}

#[test]
fn a_setup_made_by_hand_keeps_its_effects() -> Result<(), Error> {
    let (device, queue) = device()?;
    let gpu = GpuCx::new(&device, &queue);
    let (mut setup, mut scene) = corner();
    setup.post.bloom = Some(amper_render::BloomSettings::default());
    setup.post.ssao = Some(Default::default());
    let mut renderer = Renderer::new(&gpu, FORMAT, Preset::High, &setup)?;
    let before = capture(&gpu, &mut renderer, &scene, SceneOverlays::default())?;
    let passes = renderer.frame_stats().passes;
    // The reference starts with the same glow, then uses the legacy zero gain
    // directly from its setup, with the same two GTAO history samples.
    let bloom = setup.post.bloom.as_mut().unwrap();
    let glow = bloom.intensity;
    bloom.intensity = 0.;
    let mut reference = Renderer::new(&gpu, FORMAT, Preset::High, &setup)?;
    let (_, mut initial) = corner();
    Effects {
        glow,
        ..Default::default()
    }
    .apply(&mut initial, Default::default());
    assert!(before == capture(&gpu, &mut reference, &initial, SceneOverlays::default())?);
    let expected = capture(&gpu, &mut reference, &scene, SceneOverlays::default())?;
    // The defaults ask for no bloom and no occlusion.
    Effects::default().apply(&mut scene, Default::default());
    let after = capture(&gpu, &mut renderer, &scene, SceneOverlays::default())?;
    assert!(after == expected);
    assert!(renderer.environment_ready());
    assert_eq!(renderer.frame_stats().passes, passes);
    Ok(())
}

#[test]
fn explicit_fog_survives_inheritance() -> Result<(), Error> {
    let (device, queue) = device()?;
    let gpu = GpuCx::new(&device, &queue);
    let inherit = Effects {
        volumetric_fog: false,
        ..Default::default()
    };
    let (mut setup, mut scene) = corner();
    setup.fog = Some(Default::default());
    setup.volumetric_fog = false;
    let (_, mut reference) = corner();
    let blue = [0., 0., 1.];
    reference.set_fog_medium(0.1, blue);
    Effects {
        fog_density: Some(0.1),
        ..inherit
    }
    .apply(&mut scene, [1., 0., 0.]);
    scene.set_fog_medium(0.1, blue);
    inherit.apply(&mut scene, [0.; 3]);
    for live in [false, true] {
        if live {
            inherit.configure(&mut setup);
        }
        let mut renderer = Renderer::new(&gpu, FORMAT, Preset::High, &setup)?;
        let mut matched = Renderer::new(&gpu, FORMAT, Preset::High, &setup)?;
        let expected = capture(&gpu, &mut matched, &reference, SceneOverlays::default())?;
        assert!(capture(&gpu, &mut renderer, &scene, SceneOverlays::default())? == expected);
    }
    Ok(())
}

#[test]
fn skipping_fog_keeps_the_pass() -> Result<(), Error> {
    let (device, queue) = device()?;
    let gpu = GpuCx::new(&device, &queue);
    let (mut setup, mut scene) = corner();
    let fog = Effects {
        fog_density: Some(0.12),
        volumetric_fog: false,
        ..Default::default()
    };
    fog.configure(&mut setup);
    fog.apply(&mut scene, [0., 0., 1.]);
    let mut renderer = Renderer::new(&gpu, FORMAT, Preset::High, &setup)?;
    let hazy = capture(&gpu, &mut renderer, &scene, SceneOverlays::default())?;
    let counts = renderer.pipeline_counts();
    let (_, mut skipped) = corner();
    fog.apply(&mut skipped, [0., 0., 1.]);
    skipped.skip_fog();
    assert!(capture(&gpu, &mut renderer, &skipped, SceneOverlays::default())? != hazy);
    assert!(capture(&gpu, &mut renderer, &scene, SceneOverlays::default())? == hazy);
    assert!(renderer.environment_ready());
    assert_eq!(renderer.pipeline_counts(), counts);
    Ok(())
}

#[test]
fn ssil_reuses_diffusion_pipelines() -> Result<(), Error> {
    let (device, queue) = device()?;
    let gpu = GpuCx::new(&device, &queue);
    let mut setup = RenderSetup::default();
    let mut model = crease();
    model.meshes[0].primitives[0].material = Some(0);
    model.materials.push(amper_assets::Material {
        shading: amper_assets::Shading::Pbr,
        lobes: amper_assets::Lobes {
            scattering: 1.,
            ..Default::default()
        },
        ..Default::default()
    });
    let id = ModelId(0xff01);
    setup.register_model(id, model);
    setup.ssao_normals = SsaoNormals::DepthMedium;
    let mut scene = Scene::default();
    scene.mesh(id, Affine3A::IDENTITY, &Look::default());
    let ao = Effects {
        ao: amper_render::Ao::Gtao,
        ..Default::default()
    };
    ao.configure(&mut setup);
    let mut renderer = Renderer::new(&gpu, FORMAT, Preset::High, &setup)?;
    let before = capture(&gpu, &mut renderer, &scene, SceneOverlays::default())?;
    let counts = renderer.pipeline_counts();
    Effects { ssil: true, ..ao }.apply(&mut scene, [0.; 3]);
    capture(&gpu, &mut renderer, &scene, SceneOverlays::default())?;
    ao.apply(&mut scene, [0.; 3]);
    assert!(capture(&gpu, &mut renderer, &scene, SceneOverlays::default())? == before);
    assert_eq!(renderer.pipeline_counts(), counts);
    let overlays = SceneOverlays::default();
    capture_size(&gpu, &mut renderer, &scene, overlays, 0., [2 * SIDE, SIDE])?;
    assert_eq!(renderer.pipeline_counts(), counts, "a resize compiles none");
    Ok(())
}

#[test]
fn environment_switches_auto_exposure() -> Result<(), Error> {
    switch_environment(
        Effects::default(),
        Effects {
            auto_exposure: true,
            ..Default::default()
        },
    )
}

#[test]
fn environment_switches_bloom() -> Result<(), Error> {
    switch_environment(
        Effects::default(),
        Effects {
            glow: 0.8,
            ..Default::default()
        },
    )
}

#[test]
fn environment_switches_ssao() -> Result<(), Error> {
    switch_environment(
        Effects::default(),
        Effects {
            ao: amper_render::Ao::Ssao,
            ..Default::default()
        },
    )
}

#[test]
fn environment_switches_gtao() -> Result<(), Error> {
    switch_environment(
        Effects::default(),
        Effects {
            ao: amper_render::Ao::Gtao,
            ..Default::default()
        },
    )
}

#[test]
fn environment_switches_ssil_on_existing_gtao() -> Result<(), Error> {
    let ao = Effects {
        ao: amper_render::Ao::Gtao,
        ..Default::default()
    };
    switch_environment(ao, Effects { ssil: true, ..ao })
}

#[test]
fn environment_adds_a_fog_medium() -> Result<(), Error> {
    let clear = Effects {
        volumetric_fog: false,
        ..Default::default()
    };
    switch_environment(
        clear,
        Effects {
            fog_density: Some(0.12),
            ..clear
        },
    )
}

#[test]
fn environment_switches_volumetric_fog() -> Result<(), Error> {
    let analytic = Effects {
        fog_density: Some(0.12),
        volumetric_fog: false,
        ..Default::default()
    };
    switch_environment(
        analytic,
        Effects {
            volumetric_fog: true,
            ..analytic
        },
    )
}

#[test]
fn gtao_darkens_corner_and_bounces_red_light() -> Result<(), Error> {
    let (device, queue) = device()?;
    let gpu = GpuCx::new(&device, &queue);
    for preset in [Preset::High, Preset::Medium] {
        let (mut setup, scene) = corner();
        let mut render = |ao, bounce| -> Result<_, Error> {
            setup.post.ao = ao;
            setup.post.ssgi = bounce;
            let mut renderer = Renderer::new(&gpu, FORMAT, preset, &setup)?;
            for _ in 0..4 {
                capture(&gpu, &mut renderer, &scene, SceneOverlays::default())?;
            }
            capture(&gpu, &mut renderer, &scene, SceneOverlays::default())
        };
        use amper_render::Ao;
        let off = render(Ao::Off, false)?;
        let ao = render(Ao::Gtao, false)?;
        let gi = render(Ao::Gtao, true)?;
        let fold = |image: &[u8]| pixel(image, 30, 32);
        let base = fold(&off);
        let dark = fold(&ao);
        let lit = fold(&gi);
        assert!(pixel(&off, 14, 32)[0].abs_diff(pixel(&ao, 14, 32)[0]) <= 2);
        assert!(base[0] > dark[0] + 5, "{preset:?} {base:?} {dark:?}");
        assert!(
            lit[0] > dark[0] && lit[0] - dark[0] > lit[1].saturating_sub(dark[1]),
            "{preset:?} {lit:?} {dark:?}"
        );
    }
    Ok(())
}

#[test]
fn gtao_perspective_corner_respects_black_receivers() -> Result<(), Error> {
    let (device, queue) = device()?;
    let gpu = GpuCx::new(&device, &queue);
    let render = |gray, ao| -> Result<_, Error> {
        let (mut setup, scene) = corner_with_receiver(gray);
        setup.post.ao = ao;
        setup.post.ssgi = true;
        let mut renderer = Renderer::new(&gpu, FORMAT, Preset::High, &setup)?;
        let mut frame = || {
            capture_camera::<true>(
                &gpu,
                &mut renderer,
                &scene,
                SceneOverlays::default(),
                0.0,
                [SIDE; 2],
                Vec3::ZERO,
            )
        };
        frame()?;
        Ok(pixel(&frame()?, 30, 32)[0])
    };
    use amper_render::Ao;
    assert!(render(0.65, Ao::Gtao)? < render(0.65, Ao::Off)?);
    assert_eq!(render(0.0, Ao::Gtao)?, render(0.0, Ao::Off)?);
    Ok(())
}

#[test]
#[ignore = "requires GPU timestamp queries"]
fn corner_gpu_cost() -> Result<(), Error> {
    let (device, queue) = device_with(Features::TIMESTAMP_QUERY)?;
    let gpu = GpuCx::new(&device, &queue);
    for (ao, ssgi) in [
        (amper_render::Ao::Ssao, false),
        (amper_render::Ao::Gtao, false),
        (amper_render::Ao::Gtao, true),
    ] {
        let (mut setup, scene) = corner();
        setup.profile_passes = true;
        setup.post.ao = ao;
        setup.post.ssgi = ssgi;
        let mut renderer = Renderer::new(&gpu, FORMAT, Preset::High, &setup)?;
        let mut samples = Vec::new();
        for i in 0..40 {
            capture_size(
                &gpu,
                &mut renderer,
                &scene,
                SceneOverlays::default(),
                0.0,
                [1920, 1080],
            )?;
            let times = renderer.read_timings(&gpu)?;
            if i >= 10 {
                let mut row = [0.0; 3];
                for (label, ms) in times {
                    if label.ends_with("AO estimate") {
                        row[0] = ms;
                    }
                    if label.ends_with("AO composite") {
                        row[1] = ms;
                    }
                    if label == "Opaque" {
                        row[2] = ms;
                    }
                }
                samples.push(row);
            }
        }
        let medians = [0, 1, 2].map(|index| {
            samples.sort_by(|a, b| a[index].total_cmp(&b[index]));
            (samples[14][index] + samples[15][index]) * 0.5
        });
        println!("{ao:?} bounce={ssgi} estimate/composite/opaque ms {medians:?}");
    }
    Ok(())
}

#[test]
fn gtao_reuses_matching_history_and_rejects_disocclusion() -> Result<(), Error> {
    let (device, queue) = device()?;
    let gpu = GpuCx::new(&device, &queue);
    let (setup, scene) = corner();
    // Slide the fold right, keeping its left plane at the same depth.
    // A second run moves that plane a metre away from the old surface.
    let moved = |offset: f32, pan: f32| -> Result<_, Error> {
        let mut renderer = Renderer::new(&gpu, FORMAT, Preset::High, &setup)?;
        capture(&gpu, &mut renderer, &scene, SceneOverlays::default())?;
        let mut shifted = Scene::default();
        shifted.mesh(
            ModelId(0xff01),
            Affine3A::from_translation(Vec3::new(0.5, 0.0, -0.4 - offset)),
            &Look::default(),
        );
        let image = capture_camera::<false>(
            &gpu,
            &mut renderer,
            &shifted,
            SceneOverlays::default(),
            0.0,
            [SIDE; 2],
            Vec3::X * pan,
        )?;
        Ok(pixel(&image, 30 - (pan * 32.0) as u32, 32)[0])
    };
    let retained = moved(0.0, 0.0)?;
    let rejected = moved(1.0, 0.0)?;
    let panned = moved(0.0, 0.25)?;
    assert!(retained.abs_diff(panned) <= 2, "{retained} vs {panned}");
    assert!(
        rejected > retained + 4,
        "retained {retained}, rejected {rejected}"
    );
    Ok(())
}

#[test]
fn camera_cut_restarts_occlusion_and_fog_at_the_same_size() -> Result<(), Error> {
    let (device, queue) = device()?;
    let gpu = GpuCx::new(&device, &queue);
    let (mut setup, mut before) = corner();
    setup.fog = Some(Default::default());
    setup.volumetric_fog = true;
    before.set_fog_medium(0.1, [1., 0., 0.]);
    let mut after = Scene::default();
    after.mesh(
        ModelId(0xff01),
        Affine3A::from_translation(Vec3::new(0.5, 0., -0.4)),
        &Look::default(),
    );
    after.set_fog_medium(0.1, [0., 0., 1.]);
    let mut renderer = Renderer::new(&gpu, FORMAT, Preset::High, &setup)?;
    let expected = capture(&gpu, &mut renderer, &after, SceneOverlays::default())?;
    capture(&gpu, &mut renderer, &before, SceneOverlays::default())?;
    after.cut_camera();
    let cut = capture(&gpu, &mut renderer, &after, SceneOverlays::default())?;
    assert!(cut == expected, "a cut should match a fresh view");
    Ok(())
}

#[test]
fn gtao_debug_is_independent_of_bounce() -> Result<(), Error> {
    let (device, queue) = device()?;
    let gpu = GpuCx::new(&device, &queue);
    let (mut setup, mut scene) = corner();
    scene.set_debug_view(amper_render::DebugView::Ao);
    let mut debug = |bounce| {
        setup.post.ssgi = bounce;
        let mut renderer = Renderer::new(&gpu, FORMAT, Preset::High, &setup)?;
        capture(&gpu, &mut renderer, &scene, SceneOverlays::default())
    };
    assert!(debug(false)? == debug(true)?);
    Ok(())
}

#[test]
fn gtao_orthographic_falloff_and_resize_reset() -> Result<(), Error> {
    let (device, queue) = device()?;
    let gpu = GpuCx::new(&device, &queue);
    let (mut setup, scene) = corner();
    setup.post.ssao.as_mut().unwrap().falloff = 6.0;
    for normals in [
        SsaoNormals::Prepass,
        SsaoNormals::DepthLow,
        SsaoNormals::DepthMedium,
    ] {
        setup.ssao_normals = normals;
        let mut renderer = Renderer::new(&gpu, FORMAT, Preset::High, &setup)?;
        let mut at = |z, side| {
            capture_camera::<false>(
                &gpu,
                &mut renderer,
                &scene,
                SceneOverlays::default(),
                0.0,
                [side; 2],
                Vec3::Z * z,
            )
        };
        let near = at(-2.0, SIDE)?;
        let far = at(3.0, SIDE)?;
        assert!(
            pixel(&near, 30, 32)[0] < pixel(&far, 30, 32)[0],
            "{normals:?}"
        );
        at(-2.0, SIDE * 2)?;
        assert!(near == at(-2.0, SIDE)?, "{normals:?}");
    }
    Ok(())
}

#[test]
fn gtao_does_not_blur_the_crease_onto_a_foreground_plane() -> Result<(), Error> {
    let (device, queue) = device()?;
    let gpu = GpuCx::new(&device, &queue);
    let (mut setup, mut scene) = corner();
    // The flat top half ends immediately above the crease at row 32.
    scene.mesh(
        ModelId(0xff01),
        Affine3A::from_translation(Vec3::new(0.0, 1.0, 1.5))
            * Affine3A::from_scale(Vec3::new(1.0, 1.0, 0.001)),
        &Look::default(),
    );
    let mut draw = |ao| {
        setup.post.ao = ao;
        let mut renderer = Renderer::new(&gpu, FORMAT, Preset::High, &setup)?;
        capture(&gpu, &mut renderer, &scene, SceneOverlays::default())
    };
    let off = draw(amper_render::Ao::Off)?;
    let on = draw(amper_render::Ao::Gtao)?;
    let delta = |y| pixel(&off, 30, y)[0].abs_diff(pixel(&on, 30, y)[0]);
    assert!(
        delta(31) <= 1 && delta(32) > 5,
        "{} {}",
        delta(31),
        delta(32)
    );
    Ok(())
}

struct Overlay {
    stage: PassId,
    pipeline: RenderPipeline,
    viewport: [f32; 4],
}

impl Overlay {
    fn new(device: &Device, stage: PassId, viewport: [f32; 4]) -> Self {
        let shader = device.create_shader_module(ShaderModuleDescriptor {
            label: Some("solid overlay"),
            source: ShaderSource::Wgsl(concat!(
                include_str!("../shaders/fullscreen.wgsl"),
                "@fragment fn solid() -> @location(0) vec4<f32> { return vec4(0.8, 0.6, 0.4, 0.7); }",
            ).into()),
        });
        let pipeline = device.create_render_pipeline(&RenderPipelineDescriptor {
            label: Some("solid overlay"),
            layout: None,
            vertex: VertexState {
                module: &shader,
                entry_point: Some("fullscreen"),
                buffers: &[],
                compilation_options: Default::default(),
            },
            fragment: Some(FragmentState {
                module: &shader,
                entry_point: Some("solid"),
                targets: &[Some(FORMAT.into())],
                compilation_options: Default::default(),
            }),
            primitive: PrimitiveState::default(),
            depth_stencil: None,
            multisample: MultisampleState::default(),
            multiview_mask: None,
            cache: None,
        });
        Self {
            stage,
            pipeline,
            viewport,
        }
    }
}

impl PassContributor for Overlay {
    fn prepare(&mut self, _: &GpuCx<'_>, _: &FrameGpu<'_>) {}

    fn draw<'p>(&'p self, stage: PassId, pass: &mut RenderPass<'p>) {
        if stage == self.stage {
            let [x, y, w, h] = self.viewport;
            pass.set_viewport(x, y, w, h, 0.0, 1.0);
            pass.set_pipeline(&self.pipeline);
            pass.draw(0..3, 0..1);
        }
    }
}

/// Proves the order of the overlay stage for a contributor that draws there, using a
/// stand-in. `amper_vfx` draws its quads as transparent jobs and does not use this stage.
#[test]
fn multiply_modulates_vfx_before_ui_and_preserves_alpha() -> Result<(), Error> {
    let (device, queue) = device()?;
    let gpu = GpuCx::new(&device, &queue);
    let mut setup = RenderSetup::default();
    setup.set_clear_color([0.8, 0.6, 0.4, 1.0]);
    let mask = setup.register_multiply_mask([3, 1], vec![255, 128, 0])?;
    let mut renderer = Renderer::new(&gpu, FORMAT, Preset::Medium, &setup)?;
    let mut scene = Scene::default();
    let mut vfx = Overlay::new(&device, PassId::Vfx, [0.0, 0.0, 32.0, 64.0]);
    let ui = Overlay::new(&device, PassId::Ui, [0.0, 0.0, 64.0, 16.0]);
    let multiply = ScreenMultiply {
        color: [0.0, 0.5, 1.0],
        alpha: 0.5,
        ..ScreenMultiply::default()
    };
    let dimmed = [102, 115, 102];
    let partial = [153, 134, 102];
    let original = [204, 153, 102];
    for (mask, offset, expected) in [
        (Some(mask), 0.0, [dimmed, partial, original]),
        (Some(mask), 0.4, [partial, original, original]),
        (None, 0.0, [dimmed; 3]),
    ] {
        scene.set_multiply(ScreenMultiply {
            mask,
            mask_uv: [1.0, 1.0, offset, 0.0],
            ..multiply
        });
        let image = capture(
            &gpu,
            &mut renderer,
            &scene,
            SceneOverlays {
                vfx: Some(&mut vfx),
                ui: Some(&ui),
            },
        )?;
        let check = |pixel: [u8; 4], rgb: [u8; 3], alpha: u8| {
            assert!(
                pixel
                    .into_iter()
                    .zip([rgb[0], rgb[1], rgb[2], alpha])
                    .all(|(a, b)| a.abs_diff(b) <= 1),
                "{pixel:?}"
            );
        };
        check(pixel(&image, 16, 24), expected[0], 179);
        check(pixel(&image, 24, 24), expected[1], 179);
        check(pixel(&image, 48, 24), expected[2], 255);
        check(pixel(&image, 16, 8), original, 179);
    }
    scene.clear();
    let image = capture(&gpu, &mut renderer, &scene, SceneOverlays::default())?;
    assert!(pixel(&image, 16, 24)[0] > 200);
    Ok(())
}

/// The final picture and what lies over it share a render pass, which saves a phone's GPU a
/// trip to memory with the whole window. Pass timers keep a pass each, so they show the
/// picture that two passes give.
#[test]
fn overlays_drawn_in_the_post_pass_look_the_same() -> Result<(), Error> {
    let (device, queue) = device_with(Features::TIMESTAMP_QUERY)?;
    let gpu = GpuCx::new(&device, &queue);
    for preset in [Preset::High, Preset::Medium, Preset::Mobile] {
        for clip in [None, Some([0.25, 0.25, 0.75, 1.0])] {
            let draw = |timed: bool| -> Result<(Vec<u8>, usize), Error> {
                let (mut setup, mut scene) = corner();
                setup.profile_passes = timed;
                let mut renderer = Renderer::new(&gpu, FORMAT, preset, &setup)?;
                scene.viewport_clip = clip;
                scene.set_multiply(ScreenMultiply {
                    color: [0.0, 0.5, 1.0],
                    alpha: 0.5,
                    ..ScreenMultiply::default()
                });
                let mut vfx = Overlay::new(&device, PassId::Vfx, [0.0, 0.0, 32.0, 64.0]);
                let ui = Overlay::new(&device, PassId::Ui, [0.0, 0.0, 64.0, 16.0]);
                let overlays = SceneOverlays {
                    vfx: Some(&mut vfx),
                    ui: Some(&ui),
                };
                let image = capture(&gpu, &mut renderer, &scene, overlays)?;
                Ok((image, renderer.frame_stats().passes))
            };
            let (together, passes) = draw(false)?;
            let (apart, timed) = draw(true)?;
            assert!(together == apart, "{preset:?}, clip {clip:?}");
            // With MSAA the timers also keep the resolve apart from the occlusion.
            let more = if preset.samples() > 1 { 2 } else { 1 };
            assert_eq!(passes + more, timed, "{preset:?}, clip {clip:?}");
        }
    }
    Ok(())
}

/// What a frame moves between a phone's memory and its tiles. Timed passes keep one for every
/// step, so they show the picture that the separate passes give.
#[test]
fn passes_move_only_what_a_scene_needs() -> Result<(), Error> {
    const PLAIN: ModelId = ModelId(0xff01);
    const OUTLINED: ModelId = ModelId(0xff02);
    const GLASS: ModelId = ModelId(0xff03);
    const SOFT: ModelId = ModelId(0xff04);
    let (device, queue) = device_with(Features::TIMESTAMP_QUERY)?;
    let gpu = GpuCx::new(&device, &queue);
    // Passes begun, attachments loaded and attachments stored. A frame has a pass for the shadows,
    // one for the scene and one for the picture. A reader of the scene depth adds its copy and a
    // pass after that. The outlined model gives the depth a stencil, which moves along with it.
    let once = [3, 0, 3];
    let after_depth = |loads| [5, loads, 7];
    let cases = [
        ("empty", once),
        ("plain", once),
        ("outlined", once),
        ("glass", once),
        ("foggy", after_depth(1)),
        ("soft", after_depth(3)),
        // Nothing draws after the copy, so the scene is still finished in one pass.
        ("read by the interface", [4, 0, 6]),
    ];
    let transparent = |entry: &'static str, color: &str| MaterialModule {
        label: entry.into(),
        source: format!(
            "@fragment fn {entry}(v: Fragment) -> @location(0) vec4<f32> {{ return {color}; }}"
        )
        .into(),
        passes: vec![MaterialPass::new(
            MaterialPhase::Transparent,
            "mesh_vertex",
            Some(entry),
        )],
        textures: vec![],
    };
    let models = [
        ("glass", GLASS, "vec4(0., 0.2, 0., 0.5)"),
        (
            "soft",
            SOFT,
            "vec4(0., load_scene_depth(vec2<i32>(v.clip.xy)) * 0.5, 0., 0.5)",
        ),
    ];
    // It reads the scene depth, as every contributor does that does not say otherwise.
    let reader = Overlay::new(&device, PassId::Ui, [0., 0., 64., 16.]);
    for preset in [Preset::High, Preset::Medium, Preset::Mobile] {
        let renderer = |timed: bool| {
            let (mut setup, _) = corner();
            setup.post.ao = amper_render::Ao::Off;
            setup.post.ssao = None;
            setup.fog = Some(Default::default());
            setup.volumetric_fog = false;
            setup.profile_passes = timed;
            setup.register_static_model(
                OUTLINED,
                crease(),
                MaterialModule::stock_opaque().with_screen_outline(2., [1., 0., 0.]),
                Vec::new(),
            );
            for (entry, id, color) in models {
                setup.register_model(id, crease());
                setup.set_material_module(id, transparent(entry, color));
            }
            Renderer::new(&gpu, FORMAT, preset, &setup)
        };
        let (mut joined, mut apart) = (renderer(false)?, renderer(true)?);
        let mut pictures = Vec::new();
        for (name, expected) in cases {
            let mut scene = Scene::default();
            let half = Affine3A::from_scale(Vec3::splat(0.5));
            let near = Affine3A::from_scale_rotation_translation(
                Vec3::splat(0.4),
                Default::default(),
                Vec3::Z,
            );
            if name == "outlined" {
                scene.mesh(OUTLINED, half, &Look::default());
            } else if name != "empty" {
                scene.mesh(PLAIN, half, &Look::default());
            }
            if let Some((_, id, _)) = models.into_iter().find(|(entry, ..)| *entry == name) {
                scene.mesh(id, near, &Look::default());
            }
            if name == "foggy" {
                scene.set_fog_medium(0.3, [0., 0., 1.]);
            } else {
                scene.skip_fog();
            }
            let overlays = || SceneOverlays {
                ui: (name == "read by the interface").then_some(&reader as &dyn PassContributor),
                ..Default::default()
            };
            let picture = capture(&gpu, &mut joined, &scene, overlays())?;
            let stats = joined.frame_stats();
            let moved = [
                stats.passes,
                stats.attachment_loads,
                stats.attachment_stores,
            ];
            assert_eq!(moved, expected, "{preset:?}, {name}");
            let separate = capture(&gpu, &mut apart, &scene, overlays())?;
            assert!(picture == separate, "{preset:?}, {name}");
            assert!(!pictures.contains(&picture), "{preset:?}, {name}");
            pictures.push(picture);
        }
    }
    Ok(())
}

/// Covers what is left at zero in the stencil, without setting a reference of its own.
struct Unmarked {
    pipeline: Option<RenderPipeline>,
    draws: [TransparentDraw; 1],
}

impl PassContributor for Unmarked {
    fn reads_scene_depth(&self) -> bool {
        false
    }

    fn prepare(&mut self, _: &GpuCx<'_>, _: &FrameGpu<'_>) {}

    fn prepare_scene(&mut self, gpu: &GpuCx<'_>, _: &FrameGpu<'_>, scene: &SceneGpu<'_>) {
        assert!(scene.depth_format.has_stencil_aspect());
        let shader = gpu.device.create_shader_module(ShaderModuleDescriptor {
            label: Some("unmarked"),
            source: ShaderSource::Wgsl(
                concat!(
                    include_str!("../shaders/fullscreen.wgsl"),
                    "@fragment fn blue() -> @location(0) vec4<f32> { return vec4(0., 0., 1., 1.); }",
                )
                .into(),
            ),
        });
        let equal = StencilFaceState {
            compare: CompareFunction::Equal,
            ..Default::default()
        };
        let pipeline = gpu
            .device
            .create_render_pipeline(&RenderPipelineDescriptor {
                label: Some("unmarked"),
                layout: None,
                vertex: VertexState {
                    module: &shader,
                    entry_point: Some("fullscreen"),
                    buffers: &[],
                    compilation_options: Default::default(),
                },
                fragment: Some(FragmentState {
                    module: &shader,
                    entry_point: Some("blue"),
                    targets: &[Some(scene.preset.color_format().into())],
                    compilation_options: Default::default(),
                }),
                primitive: PrimitiveState::default(),
                depth_stencil: Some(DepthStencilState {
                    format: scene.depth_format,
                    depth_write_enabled: Some(false),
                    depth_compare: Some(CompareFunction::Always),
                    stencil: StencilState {
                        front: equal,
                        back: equal,
                        read_mask: 0xff,
                        write_mask: 0,
                    },
                    bias: Default::default(),
                }),
                multisample: MultisampleState {
                    count: scene.preset.samples(),
                    ..Default::default()
                },
                multiview_mask: None,
                cache: None,
            });
        self.pipeline = Some(pipeline);
    }

    fn draw<'p>(&'p self, _: PassId, _: &mut RenderPass<'p>) {}

    fn transparent_draws(&self) -> &[TransparentDraw] {
        &self.draws
    }

    fn draw_transparent<'p>(&'p self, _: usize, pass: &mut RenderPass<'p>) {
        pass.set_pipeline(self.pipeline.as_ref().unwrap());
        pass.draw(0..3, 0..1);
    }
}

/// An opaque part's stencil reference does not reach a contributor in the same pass.
#[test]
fn transparent_parts_start_with_a_stencil_reference_of_zero() -> Result<(), Error> {
    const MARKED: ModelId = ModelId(0xff02);
    let (device, queue) = device_with(Features::TIMESTAMP_QUERY)?;
    let gpu = GpuCx::new(&device, &queue);
    let replace = StencilFaceState {
        compare: CompareFunction::Always,
        pass_op: StencilOperation::Replace,
        ..Default::default()
    };
    let mut module = MaterialModule::stock_opaque();
    for pass in &mut module.passes {
        if pass.phase == MaterialPhase::Opaque {
            pass.stencil = StencilState {
                front: replace,
                back: replace,
                read_mask: 0xff,
                write_mask: 0xff,
            };
            pass.stencil_reference = 1;
        }
    }
    for preset in [Preset::High, Preset::Mobile] {
        let draw = |timed: bool, covered: bool| -> Result<_, Error> {
            let (mut setup, _) = corner();
            setup.post.ao = amper_render::Ao::Off;
            setup.post.ssao = None;
            setup.profile_passes = timed;
            setup.register_static_model(MARKED, crease(), module.clone(), Vec::new());
            let mut renderer = Renderer::new(&gpu, FORMAT, preset, &setup)?;
            let mut scene = Scene::default();
            let half = Affine3A::from_scale(Vec3::splat(0.5));
            scene.mesh(MARKED, half, &Look::default());
            let mut unmarked = Unmarked {
                pipeline: None,
                draws: [TransparentDraw {
                    queue: 3000,
                    depth: 0.,
                }],
            };
            let overlays = SceneOverlays {
                vfx: covered.then_some(&mut unmarked as &mut dyn PassContributor),
                ui: None,
            };
            let image = capture(&gpu, &mut renderer, &scene, overlays)?;
            Ok((image, renderer.frame_stats().passes))
        };
        let (together, passes) = draw(false, true)?;
        assert_eq!(passes, 3, "{preset:?}");
        assert!(together == draw(true, true)?.0, "{preset:?}");
        // The part itself, in the middle, stays as it was. What is around it does not.
        let (plain, _) = draw(false, false)?;
        let at =
            |image: &[u8], x: u32, y: u32| image[((y * SIDE + x) * 4) as usize..][..4].to_vec();
        let middle = SIDE / 2;
        assert_eq!(at(&together, middle, middle), at(&plain, middle, middle));
        assert_ne!(at(&together, 1, 1), at(&plain, 1, 1), "{preset:?}");
    }
    Ok(())
}

/// Asks for a copy of the opaque picture and draws nothing.
struct Snapshot(TextureView);

impl PassContributor for Snapshot {
    fn opaque_snapshot(&self) -> Option<&TextureView> {
        Some(&self.0)
    }

    fn reads_scene_depth(&self) -> bool {
        false
    }

    fn prepare(&mut self, _: &GpuCx<'_>, _: &FrameGpu<'_>) {}

    fn draw<'p>(&'p self, _: PassId, _: &mut RenderPass<'p>) {}
}

#[test]
fn fog_and_the_opaque_snapshot_have_a_time_and_a_count() -> Result<(), Error> {
    let (device, queue) = device_with(Features::TIMESTAMP_QUERY)?;
    let gpu = GpuCx::new(&device, &queue);
    let (mut setup, mut scene) = corner();
    setup.post.ao = amper_render::Ao::Off;
    setup.post.ssao = None;
    setup.fog = Some(Default::default());
    setup.volumetric_fog = false;
    setup.profile_passes = true;
    let mut renderer = Renderer::new(&gpu, FORMAT, Preset::High, &setup)?;
    let snapshot = device.create_texture(&TextureDescriptor {
        label: Some("snapshot"),
        size: Extent3d {
            width: SIDE,
            height: SIDE,
            depth_or_array_layers: 1,
        },
        mip_level_count: 1,
        sample_count: 1,
        dimension: TextureDimension::D2,
        format: Preset::High.color_format(),
        usage: TextureUsages::RENDER_ATTACHMENT | TextureUsages::COPY_DST,
        view_formats: &[],
    });
    let mut contributor = Snapshot(snapshot.create_view(&Default::default()));
    // Shadow, opaque, the snapshot, the resolve, the picture and the overlays. Fog adds the depth
    // copy, and its own pass resolves the snapshot along the way.
    for (foggy, passes) in [(true, 7), (false, 6)] {
        if foggy {
            scene.set_fog_medium(0.3, [0., 0., 1.]);
        } else {
            scene.skip_fog();
        }
        let overlays = SceneOverlays {
            vfx: Some(&mut contributor),
            ui: None,
        };
        capture(&gpu, &mut renderer, &scene, overlays)?;
        assert_eq!(renderer.frame_stats().passes, passes, "foggy: {foggy}");
        let times = renderer.read_timings(&gpu)?;
        let timed = |name: &str| times.iter().any(|(label, _)| *label == name);
        assert_eq!(timed("Fog"), foggy);
        assert_eq!(timed("Opaque snapshot"), !foggy);
    }
    Ok(())
}

/// The transparent jobs of the last normal frame name draws that a debug view may not have.
#[test]
fn a_debug_view_ignores_the_transparent_parts_of_the_frame_before() -> Result<(), Error> {
    use amper_render::DebugView;
    const GLASS: ModelId = ModelId(0xff03);
    let (device, queue) = device()?;
    let gpu = GpuCx::new(&device, &queue);
    let (mut setup, mut scene) = corner();
    setup.register_model(GLASS, crease());
    setup.set_material_module(
        GLASS,
        MaterialModule {
            label: "glass".into(),
            source: "@fragment fn glass(v: Fragment) -> @location(0) vec4<f32> { return vec4(0., 0.2, 0., 0.5); }".into(),
            passes: vec![MaterialPass::new(
                MaterialPhase::Transparent,
                "mesh_vertex",
                Some("glass"),
            )],
            textures: vec![],
        },
    );
    scene.mesh(GLASS, Affine3A::IDENTITY, &Look::default());
    let mut renderer = Renderer::new(&gpu, FORMAT, Preset::High, &setup)?;
    capture(&gpu, &mut renderer, &scene, SceneOverlays::default())?;
    let mut empty = Scene::default();
    empty.set_debug_view(DebugView::Albedo);
    capture(&gpu, &mut renderer, &empty, SceneOverlays::default())?;
    Ok(())
}

/// Occlusion, outlines and fog lie over the opaque picture in one pass, each with its own
/// scissor, and give the picture that a pass for each gives.
#[test]
fn effects_that_share_a_pass_look_the_same() -> Result<(), Error> {
    const OUTLINED: ModelId = ModelId(0xff02);
    let (device, queue) = device_with(Features::TIMESTAMP_QUERY)?;
    let gpu = GpuCx::new(&device, &queue);
    for (preset, ao) in [
        (Preset::High, amper_render::Ao::Gtao),
        (Preset::High, amper_render::Ao::Ssao),
        (Preset::Medium, amper_render::Ao::Ssao),
        (Preset::Mobile, amper_render::Ao::Off),
    ] {
        for clip in [None, Some([0.25, 0.25, 0.75, 1.0])] {
            let draw = |timed: bool, effects: bool| -> Result<(Vec<u8>, usize), Error> {
                let (mut setup, mut scene) = corner();
                setup.post.ao = ao;
                setup.post.bloom = Some(amper_render::BloomSettings::default());
                setup.fog = Some(Default::default());
                setup.profile_passes = timed;
                setup.register_static_model(
                    OUTLINED,
                    crease(),
                    MaterialModule::stock_opaque().with_screen_outline(2., [1., 0., 0.]),
                    Vec::new(),
                );
                let mut renderer = Renderer::new(&gpu, FORMAT, preset, &setup)?;
                scene.viewport_clip = clip;
                if effects {
                    let near = Affine3A::from_scale_rotation_translation(
                        Vec3::splat(0.4),
                        Default::default(),
                        Vec3::Z,
                    );
                    scene.mesh(OUTLINED, near, &Look::default());
                    scene.set_fog_medium(0.2, [0., 0., 1.]);
                } else {
                    scene.skip_fog();
                }
                scene.set_scene_multiply(amper_render::SceneMultiply {
                    queue: 2960,
                    focus: [0.25, 0.25],
                    rim: [0.1, 0.25],
                    center_weight: 0.25,
                    strength: 0.5,
                    tint: [0., 0.5, 1.],
                });
                let image = capture(&gpu, &mut renderer, &scene, SceneOverlays::default())?;
                Ok((image, renderer.frame_stats().passes))
            };
            let (together, passes) = draw(false, true)?;
            let (apart, timed) = draw(true, true)?;
            assert!(together == apart, "{preset:?}, {ao:?}, clip {clip:?}");
            assert!(together != draw(false, false)?.0, "{preset:?}, {ao:?}");
            // Outlines, fog, transparents and overlays, and the occlusion where there is one.
            let more = 3 + usize::from(preset != Preset::Mobile);
            assert_eq!(passes + more, timed, "{preset:?}, {ao:?}, clip {clip:?}");
        }
    }
    Ok(())
}

#[test]
fn scene_multiply_respects_focus_rim_and_transparent_queue() -> Result<(), Error> {
    use amper_render::SceneMultiply;

    let (device, queue) = device()?;
    let gpu = GpuCx::new(&device, &queue);
    let mut setup = RenderSetup::default();
    setup.set_clear_color([0.8, 0.6, 0.4, 1.0]);
    let id = ModelId(0xff01);
    setup.register_model(id, crease());
    setup.set_material_module(
        id,
        MaterialModule {
            label: "transparent queue markers".into(),
            source: r"
@fragment fn earlier(v: Fragment) -> @location(0) vec4<f32> {
    if v.world.x > -0.75 { discard; }
    return vec4(0.2, 0.8, 0.6, 1.0);
}
@fragment fn later(v: Fragment) -> @location(0) vec4<f32> {
    if v.world.x < 0.75 { discard; }
    return vec4(0.8, 0.6, 0.4, 1.0);
}
"
            .into(),
            passes: [("earlier", 2950), ("later", 3000)]
                .into_iter()
                .map(|(entry, queue)| MaterialPass {
                    queue,
                    cull: None,
                    ..MaterialPass::new(MaterialPhase::Transparent, "mesh_vertex", Some(entry))
                })
                .collect(),
            textures: vec![],
        },
    );
    let mut scene = Scene::default();
    let effect = SceneMultiply {
        queue: 2960,
        focus: [0.25, 0.25],
        rim: [0.1, 0.25],
        center_weight: 0.25,
        strength: 0.5,
        tint: [0.0, 0.5, 1.0],
    };
    let check = |image: &[u8], x, y, expected: [u8; 4]| {
        let actual = pixel(image, x, y);
        assert!(
            actual
                .into_iter()
                .zip(expected)
                .all(|(a, b)| a.abs_diff(b) <= 2),
            "pixel ({x}, {y}): expected {expected:?}, got {actual:?}"
        );
    };
    for preset in [Preset::High, Preset::Medium] {
        scene.clear();
        scene.mesh(id, Affine3A::IDENTITY, &Look::default());
        scene.set_scene_multiply(effect);
        let mut renderer = Renderer::new(&gpu, FORMAT, preset, &setup)?;
        let image = capture(&gpu, &mut renderer, &scene, SceneOverlays::default())?;
        check(&image, 16, 16, [179, 143, 102, 255]);
        check(&image, 16, 50, [102, 115, 102, 255]);
        check(&image, 4, 50, [26, 153, 153, 255]);
        check(&image, 60, 50, [204, 153, 102, 255]);

        scene.set_scene_multiply(SceneMultiply {
            queue: 3010,
            ..effect
        });
        let image = capture(&gpu, &mut renderer, &scene, SceneOverlays::default())?;
        check(&image, 60, 50, [102, 115, 102, 255]);
        scene.clear();
        let image = capture(&gpu, &mut renderer, &scene, SceneOverlays::default())?;
        check(&image, 16, 50, [204, 153, 102, 255]);
    }
    Ok(())
}

#[test]
fn disabled_film_grain_preserves_the_graded_frame() -> Result<(), Error> {
    let (device, queue) = device()?;
    let gpu = GpuCx::new(&device, &queue);
    for preset in PRESETS {
        let mut setup = graded_field();
        let draw = |setup: &RenderSetup| {
            let mut renderer = Renderer::new(&gpu, FORMAT, preset, setup)?;
            capture(
                &gpu,
                &mut renderer,
                &Scene::default(),
                SceneOverlays::default(),
            )
        };
        let baseline = draw(&setup)?;
        assert!(
            baseline
                .as_chunks::<4>()
                .0
                .iter()
                .all(|p| p[..3].iter().all(|v| v.abs_diff(128) <= 1))
        );
        setup.set_film_grain(Some(FilmGrain {
            strength: 0.0,
            ..GRAIN
        }));
        assert!(draw(&setup)? == baseline);
        setup.set_film_grain(Some(GRAIN));
        setup.set_film_grain(None);
        assert!(draw(&setup)? == baseline);
    }
    Ok(())
}

#[test]
fn film_grain_fades_at_black_and_white() -> Result<(), Error> {
    let (device, queue) = device()?;
    let gpu = GpuCx::new(&device, &queue);
    for preset in PRESETS {
        let mut setup = RenderSetup::default();
        setup.set_film_grain(Some(GRAIN));
        for grey in [0.0, 1.0] {
            setup.set_clear_color([grey, grey, grey, 1.0]);
            let mut renderer = Renderer::new(&gpu, FORMAT, preset, &setup)?;
            let image = capture(
                &gpu,
                &mut renderer,
                &Scene::default(),
                SceneOverlays::default(),
            )?;
            let (mean, variance) = moments(&image);
            assert!(
                (mean - grey * 255.0).abs() <= 1.0 && variance < 0.1,
                "{preset:?} {mean} {variance}"
            );
        }
    }
    Ok(())
}

const GRAIN: FilmGrain = FilmGrain {
    strength: 1.0,
    rate_hz: 4.0,
    seed: 0xfeed_beef,
};
const PRESETS: [Preset; 3] = [Preset::High, Preset::Medium, Preset::Mobile];

fn graded_field() -> RenderSetup {
    let mut setup = RenderSetup::default();
    // Both grades turn black into middle grey. Grain applied before grading would vanish.
    setup.set_clear_color([0.0, 0.0, 0.0, 1.0]);
    setup.post.ldr_grade = Some(
        "fn game_grade(c: vec3<f32>, uv: vec2<f32>) -> vec3<f32> { return vec3(0.5); }".into(),
    );
    setup.post.lut = Some(amper_render::GradeLut {
        edge: 2,
        rgba16f: vec![0x3800; 32],
    });
    setup
}

fn moments(image: &[u8]) -> (f64, f64) {
    let values = image.as_chunks::<4>().0.iter().map(|p| f64::from(p[0]));
    let count = values.len() as f64;
    let mean = values.clone().sum::<f64>() / count;
    let variance = values.map(|v| (v - mean).powi(2)).sum::<f64>() / count;
    (mean, variance)
}

#[test]
fn film_grain_strength_preserves_mean_and_ui() -> Result<(), Error> {
    let (device, queue) = device()?;
    let gpu = GpuCx::new(&device, &queue);
    let ui = Overlay::new(&device, PassId::Ui, [0.0, 0.0, 64.0, 16.0]);
    let split = (16 * SIDE * 4) as usize;
    for preset in PRESETS {
        let mut setup = graded_field();
        let mut draw = |grain| {
            setup.set_film_grain(grain);
            let mut renderer = Renderer::new(&gpu, FORMAT, preset, &setup)?;
            capture(
                &gpu,
                &mut renderer,
                &Scene::default(),
                SceneOverlays {
                    ui: Some(&ui),
                    vfx: None,
                },
            )
        };
        let clean = draw(None)?;
        let weak = draw(Some(FilmGrain {
            strength: 0.5,
            ..GRAIN
        }))?;
        let strong = draw(Some(GRAIN))?;
        let (mean, variance) = moments(&clean[split..]);
        assert!((mean - 127.5).abs() <= 1.0 && variance < 0.01);
        let (half_mean, half) = moments(&weak[split..]);
        let (full_mean, full) = moments(&strong[split..]);
        assert!(
            (half_mean - mean).abs() < 1.0 && (full_mean - mean).abs() < 1.0,
            "{preset:?} {mean} {half_mean} {full_mean}"
        );
        assert!(
            half > 1.0 && (3.5..4.5).contains(&(full / half)),
            "{preset:?} {half} {full}"
        );
        assert!(
            strong[..split]
                .as_chunks::<4>()
                .0
                .iter()
                .all(|p| p[0].abs_diff(204) <= 1)
        );
        assert!(strong[..split] == clean[..split]);
    }
    Ok(())
}

#[test]
fn film_grain_follows_seed_and_presentation_time() -> Result<(), Error> {
    let (device, queue) = device()?;
    let gpu = GpuCx::new(&device, &queue);
    for preset in PRESETS {
        let mut setup = graded_field();
        let mut pair = |grain, a, b| {
            setup.set_film_grain(Some(grain));
            let mut renderer = Renderer::new(&gpu, FORMAT, preset, &setup)?;
            let mut draw = |now| {
                capture_at(
                    &gpu,
                    &mut renderer,
                    &Scene::default(),
                    SceneOverlays::default(),
                    now,
                )
            };
            Ok::<_, Error>((draw(a)?, draw(b)?))
        };
        let (first, next) = pair(GRAIN, 0.5, 0.75)?;
        let (repeat, held) = pair(GRAIN, 0.5, 0.74)?;
        let (still, later) = pair(
            FilmGrain {
                rate_hz: 0.0,
                ..GRAIN
            },
            0.0,
            123.0,
        )?;
        let (reseeded, _) = pair(FilmGrain { seed: 1, ..GRAIN }, 0.0, 0.25)?;
        assert!(first == repeat && first == held && still == later);
        for (a, b) in [(first, next), (still, reseeded)] {
            let changed = a
                .iter()
                .zip(&b)
                .step_by(4)
                .filter(|(x, y)| x.abs_diff(**y) > 2)
                .count();
            assert!(
                changed > (SIDE * SIDE * 3 / 4) as usize,
                "{preset:?} {changed}"
            );
        }
    }
    Ok(())
}

#[test]
fn reflections_trace_across_fold_then_fall_back_to_probe_and_sky() -> Result<(), Error> {
    use amper_render::{ProbeBox, ReflectionProbe, Reflections};
    let (device, queue) = device()?;
    let gpu = GpuCx::new(&device, &queue);
    let mut setup = RenderSetup::default();
    assert!(setup.reflections.is_none());
    setup.post.ssao = None;
    let id = ModelId(0xff01);
    setup.register_model(id, crease());
    let source = "@fragment fn unlit(v: Fragment) -> @location(0) vec4<f32> {
        return vec4(0.0, select(0.0, 0.7, v.world.x > 0.0), 0.0, 1.0);
    }";
    setup.set_material_module(
        id,
        MaterialModule {
            label: "green fold".into(),
            source: source.into(),
            passes: vec![MaterialPass::new(
                MaterialPhase::Opaque,
                "mesh_vertex",
                Some("unlit"),
            )],
            textures: vec![],
        },
    );
    // A steeper fold reflects away from the eye (increasing device depth).
    let steep_id = ModelId(0xff03);
    let mut steep = crease();
    let primitive = &mut steep.meshes[0].primitives[0];
    primitive.bounds.max.z = 1.2;
    for v in &mut primitive.vertices {
        v.position[2] *= 1.5;
    }
    setup.register_model(steep_id, steep);
    setup.set_material_module(
        steep_id,
        MaterialModule {
            label: "steep fold".into(),
            source: source.into(),
            passes: vec![MaterialPass::new(
                MaterialPhase::Opaque,
                "mesh_vertex",
                Some("unlit"),
            )],
            textures: vec![],
        },
    );
    let mut scene = Scene::default();
    scene.mesh(id, Affine3A::IDENTITY, &Look::default());
    // The ray points mostly along +X, but the shifted box makes it exit
    // through +Z. Only that face of the sharpest mip is red.
    let bounds = ProbeBox {
        center: Vec3::new(0., 0., -0.38),
        half_extent: Vec3::splat(0.7),
        blend: 0.1,
        resolution: 4,
    };
    let mut faces = [0, 0, 0, 0, 0, 0, 0, 60].repeat(6 * 21);
    faces[4 * 16 * 8..5 * 16 * 8].copy_from_slice(&[0, 60, 0, 0, 0, 0, 0, 60].repeat(16));
    let data = bounds.encode(&faces).unwrap();
    let probe = ReflectionProbe::decode(&data).unwrap();
    for preset in [Preset::Medium, Preset::High] {
        for screen_space in [false, true] {
            setup.reflections = Some(Reflections {
                probes: [Some(probe.clone()), None, None, None],
                sky: [0., 0., 1.],
                strength: 0.8,
                roughness: 0.,
                thickness: 0.02,
                screen_space,
            });
            let mut renderer = Renderer::new(&gpu, FORMAT, preset, &setup)?;
            let image = capture(&gpu, &mut renderer, &scene, SceneOverlays::default())?;
            let inner = pixel(&image, 24, 32);
            let outer = pixel(&image, 3, 32);
            assert!(
                outer[2] > 80 && outer[0] < 10,
                "sky {preset:?} {screen_space} {outer:?}"
            );
            if !screen_space {
                let edge = pixel(&image, 24, 11);
                assert!(edge[0] > 15 && edge[2] > 15, "blended {preset:?} {edge:?}");
            }
            let (expected, absent) = if screen_space { (1, 0) } else { (0, 1) };
            assert!(
                inner[expected] > 80 && inner[absent] < 10,
                "fold {preset:?} {screen_space} {inner:?}"
            );
        }
    }
    let mut steep_scene = Scene::default();
    steep_scene.mesh(steep_id, Affine3A::IDENTITY, &Look::default());
    let mut renderer = Renderer::new(&gpu, FORMAT, Preset::Medium, &setup)?;
    let image = capture(&gpu, &mut renderer, &steep_scene, SceneOverlays::default())?;
    let hit = pixel(&image, 23, 32);
    assert!(hit[1] > 80 && hit[0] < 10, "receding ray {hit:?}");
    // Both slopes have subpixel crossings and near misses. With no
    // thickness, only segments actually crossing the sampled depth hit.
    for fold in [&scene, &steep_scene] {
        let mut count_hits = |thickness| -> Result<usize, Error> {
            setup.reflections = Some(Reflections {
                strength: 0.8,
                roughness: 0.,
                screen_space: true,
                sky: [0., 0., 1.],
                thickness,
                ..Default::default()
            });
            let mut renderer = Renderer::new(&gpu, FORMAT, Preset::Medium, &setup)?;
            let image = capture(&gpu, &mut renderer, fold, SceneOverlays::default())?;
            Ok((8..30).filter(|&x| pixel(&image, x, 32)[1] > 80).count())
        };
        let exact = count_hits(0.)?;
        let tolerant = count_hits(0.1)?;
        assert!(
            exact > 0 && exact < tolerant,
            "exact {exact} tolerant {tolerant}"
        );
    }
    // The second box contributes green at every LOD. At roughness 0.25
    // the first box is halfway between the red face and its black mip.
    let green = ReflectionProbe::decode(
        &bounds
            .encode(&[0, 0, 0, 60, 0, 0, 0, 60].repeat(6 * 21))
            .unwrap(),
    )
    .unwrap();
    let mut config = Reflections {
        roughness: 0.25,
        strength: 0.8,
        ..Default::default()
    };
    config.add_probe(probe.clone()).unwrap();
    config.add_probe(green).unwrap();
    setup.reflections = Some(config.clone());
    let mut renderer = Renderer::new(&gpu, FORMAT, Preset::Medium, &setup)?;
    let image = capture(&gpu, &mut renderer, &scene, SceneOverlays::default())?;
    let [red, green, blue, _] = pixel(&image, 24, 32);
    assert!(
        red > 20 && green > red + 10 && blue < 10,
        "overlap {red} {green} {blue}"
    );
    config.add_probe(probe.clone()).unwrap();
    config.add_probe(probe.clone()).unwrap();
    assert!(config.add_probe(probe).is_err());

    Ok(())
}

#[test]
fn reflection_respects_msaa_diagonal_coverage() -> Result<(), Error> {
    let (device, queue) = device()?;
    let gpu = GpuCx::new(&device, &queue);
    let id = ModelId(0xff02);
    let mut setup = RenderSetup::default();
    setup.set_clear_color([0., 0., 0., 1.]);
    setup.post.ssao = None;
    let mut triangle = crease();
    triangle.meshes[0].primitives[0].indices = Indices::U16(vec![0, 1, 3]);
    setup.register_model(id, triangle);
    setup.set_material_module(id,MaterialModule{
        label:"black triangle".into(),
        source:"@fragment fn black(v: Fragment) -> @location(0) vec4<f32> { return vec4(0.0,0.0,0.0,1.0); }".into(),
        passes:vec![MaterialPass::new(MaterialPhase::Opaque,"mesh_vertex",Some("black"))],
        textures:vec![],
    });
    setup.reflections = Some(amper_render::Reflections {
        strength: 1.,
        sky: [0.8, 0., 0.],
        screen_space: true,
        ..Default::default()
    });
    let mut scene = Scene::default();
    scene.mesh(id, Affine3A::IDENTITY, &Look::default());
    let mut renderer = Renderer::new(&gpu, FORMAT, Preset::High, &setup)?;
    let image = capture(&gpu, &mut renderer, &scene, SceneOverlays::default())?;
    let red = |x| pixel(&image, x, 32)[0];
    assert!(
        red(15) > red(16) && red(16) > red(17),
        "{:?}",
        [red(15), red(16), red(17)]
    );
    Ok(())
}

#[test]
fn reflected_light_switch_removes_the_reflection_sky() -> Result<(), Error> {
    let (device, queue) = device()?;
    let gpu = GpuCx::new(&device, &queue);
    let id = ModelId(0xff05);
    for preset in [Preset::High, Preset::Medium] {
        for screen_space in [false, true] {
            let mut setup = RenderSetup::default();
            setup.post.ssao = None;
            setup.register_model(id, crease());
            // A black surface, so the picture holds nothing but the reflected sky.
            setup.set_material_module(id,MaterialModule{
                label:"black fold".into(),
                source:"@fragment fn black(v: Fragment) -> @location(0) vec4<f32> { return vec4(0.0,0.0,0.0,1.0); }".into(),
                passes:vec![MaterialPass::new(MaterialPhase::Opaque,"mesh_vertex",Some("black"))],
                textures:vec![],
            });
            let mut scene = Scene::default();
            scene.mesh(id, Affine3A::IDENTITY, &Look::default());
            let mut draw = |renderer: &mut Renderer, reflected_light| {
                amper_render::environment::Effects {
                    reflected_light,
                    ..Default::default()
                }
                .apply(&mut scene, Default::default());
                capture(&gpu, renderer, &scene, SceneOverlays::default())
            };
            let config = amper_render::Reflections {
                strength: 0.8,
                screen_space,
                // Bright: with screen tracing the opposite wall hides most of it.
                sky: [0., 0., 4.],
                ..Default::default()
            };
            setup.reflections = Some(amper_render::Reflections {
                sky: [0.; 3],
                ..config.clone()
            });
            let mut renderer = Renderer::new(&gpu, FORMAT, preset, &setup)?;
            let black = draw(&mut renderer, false)?;
            setup.reflections = Some(config);
            let mut renderer = Renderer::new(&gpu, FORMAT, preset, &setup)?;
            let on = draw(&mut renderer, true)?;
            let off = draw(&mut renderer, false)?;
            let blue = |image: &[u8]| i32::from(pixel(image, 24, 32)[2]);
            assert!(
                blue(&on) > blue(&black) + 40,
                "{preset:?} {screen_space} has no sky to remove: {} {}",
                blue(&on),
                blue(&black)
            );
            assert!(off == black, "{preset:?} {screen_space} keeps the sky");
            assert!(draw(&mut renderer, true)? == on, "the switch is not final");
        }
    }
    Ok(())
}

#[test]
fn ssr_uses_the_nearest_covered_sample_color() -> Result<(), Error> {
    let (device, queue) = device()?;
    let gpu = GpuCx::new(&device, &queue);
    let id = ModelId(0xff04);
    let mut setup = RenderSetup::default();
    setup.set_clear_color([1., 0., 0., 1.]);
    setup.post.ssao = None;
    setup.register_model(id, crease());
    let source = "
        struct MaskedColor {
            @location(0) color: vec4<f32>,
            @builtin(sample_mask) mask: u32,
        }
        @fragment fn sparse(v: Fragment) -> MaskedColor {
            if v.world.x > 0.0 {
                return MaskedColor(vec4(0.0, 1.0, 0.0, 1.0), 2u);
            }
            return MaskedColor(vec4(0.0, 0.0, 0.0, 1.0), 15u);
        }";
    setup.set_material_module(
        id,
        MaterialModule {
            label: "sparse green fold".into(),
            source: source.into(),
            passes: vec![MaterialPass::new(
                MaterialPhase::Opaque,
                "mesh_vertex",
                Some("sparse"),
            )],
            textures: vec![],
        },
    );
    setup.reflections = Some(amper_render::Reflections {
        strength: 0.8,
        screen_space: true,
        roughness: 0.,
        sky: [0., 0., 1.],
        ..Default::default()
    });
    let mut scene = Scene::default();
    scene.mesh(id, Affine3A::IDENTITY, &Look::default());
    let mut renderer = Renderer::new(&gpu, FORMAT, Preset::High, &setup)?;
    let image = capture(&gpu, &mut renderer, &scene, SceneOverlays::default())?;
    let hit = pixel(&image, 24, 32);
    assert!(hit[1] > 80 && hit[0] < 10, "nearest color {hit:?}");
    Ok(())
}

#[test]
fn decals_respect_receivers_angles_and_order_on_both_materials() -> Result<(), Error> {
    decal_panels(false)
}

#[test]
#[ignore = "real time, run on an idle adapter"]
fn decal_frame_time() -> Result<(), Error> {
    decal_panels(true)
}

fn decal_panels(measure: bool) -> Result<(), Error> {
    use amper_assets::{Material, Shading};
    use amper_render::{Decal, primitives};
    let adapter = amper_render::instance::offscreen()?.adapter;
    let (device, queue) = block_on(adapter.request_device(&DeviceDescriptor::default()))?;
    let gpu = GpuCx::new(&device, &queue);
    let mut setup = RenderSetup::default();
    setup.set_lighting(&amper_render::Lighting::default().sun_toward(Vec3::new(0.25, 0.1, 1.)));
    let mut scene = Scene::default();
    for (id, x, shading) in [
        (ModelId(8), -0.5, Shading::Stylized),
        (ModelId(9), 0.5, Shading::Pbr),
    ] {
        let mut tile = primitives::quad();
        tile.meshes[0].primitives[0].material = Some(0);
        tile.materials.push(Material {
            shading,
            metallic: 0.,
            base_color: [0.18, 0.26, 0.35, 1.],
            roughness: 0.9,
            ..Default::default()
        });
        setup.register_model(id, tile);
        for (y, mask) in [(0.5, 1), (-0.5, 2)] {
            scene.set_decal_receive_mask(mask);
            scene.mesh(
                id,
                Affine3A::from_translation(Vec3::new(x, y, 0.)),
                &Look::default(),
            );
        }
    }
    // A tilted, already normal-mapped receiver makes accumulated bias visible.
    let mut tilted = primitives::quad();
    tilted.meshes[0].primitives[0].material = Some(0);
    tilted.materials.push(Material {
        shading: Shading::Pbr,
        metallic: 0.,
        roughness: 0.45,
        base_color: [0.4, 0.3, 0.2, 1.],
        normal_texture: Some(amper_assets::TextureRef {
            texture: 0,
            uv_set: 0,
            wrap: [amper_assets::Wrap::Clamp; 2],
            min_filter: None,
            mag_filter: None,
        }),
        ..Default::default()
    });
    tilted.textures.push(amper_assets::Texture {
        name: "tilted".into(),
        usage: amper_assets::TextureUsage::Normal,
        format: amper_assets::TextureFormat::Rgba8,
        mips: vec![amper_assets::Mip {
            width: 1,
            height: 1,
            bytes: vec![148, 156, 250, 255],
        }],
    });
    setup.register_model(ModelId(10), tilted);
    let sign = setup.decal_layer(
        "sign",
        amper_assets::TextureUsage::Color,
        include_bytes!("../../../examples/assets/decals/sign.png"),
    )?;
    let mut layer = |name: &str, usage, bytes: &[u8]| setup.decal_layer(name, usage, bytes);
    use amper_assets::TextureUsage::*;
    let flat = layer(
        "flat",
        Normal,
        include_bytes!("../../../examples/assets/decals/flat.png"),
    )?;
    let east = layer(
        "east",
        Normal,
        include_bytes!("../../../examples/assets/decals/east.png"),
    )?;
    let normal = layer(
        "normal",
        Normal,
        include_bytes!("../../../examples/assets/decals/normal.png"),
    )?;
    let orm = layer(
        "orm",
        Data,
        include_bytes!("../../../examples/assets/decals/orm.png"),
    )?;
    let embers = layer(
        "embers",
        Color,
        include_bytes!("../../../examples/assets/decals/embers.png"),
    )?;
    let world = setup.build_static_world(&amper_render::StaticWorldDesc {
        meshes: vec![
            (
                ModelId(8),
                Affine3A::from_translation(-Vec3::X * 0.5),
                Look::default(),
            ),
            (
                ModelId(9),
                Affine3A::from_translation(Vec3::X * 0.5),
                Look::default(),
            ),
        ],
    });
    let mut renderer = Renderer::new(&gpu, FORMAT, Preset::High, &setup)?;
    let mut draw = |scene: &Scene| capture(&gpu, &mut renderer, scene, SceneOverlays::default());
    let before = draw(&scene)?;
    let red = Decal {
        mask: 1,
        order: 2,
        half_size: Vec3::splat(0.75),
        albedo: Some(Vec3::ZERO),
        emissive: Some(Vec3::X),
        ..Default::default()
    };
    scene.decal(Decal {
        distance_length: 0.01,
        ..red
    });
    scene.decal(Decal {
        rotation: glam::Quat::from_rotation_y(std::f32::consts::PI),
        ..red
    });
    scene.decal(Decal {
        center: Vec3::Z * 0.85,
        ..red
    });
    assert_eq!(draw(&scene)?, before);
    scene.decal(red);
    scene.decal(Decal {
        order: 1,
        albedo: Some(Vec3::Y),
        emissive: None,
        ..red
    });
    let after = draw(&scene)?;
    for x in [16, 48] {
        let [r, g, b, _] = pixel(&after, x, 16);
        assert!(r > 200 && g < 60 && b < 60, "{x}: {r} {g} {b}");
        assert_eq!(pixel(&after, x, 48), pixel(&before, x, 48));
    }
    assert_eq!(pixel(&after, 4, 16), pixel(&before, 4, 16));
    scene.decal(Decal {
        emissive: Some(Vec3::Y),
        emission_energy: 0.,
        albedo: None,
        ..red
    });
    assert_eq!(draw(&scene)?, after);
    scene.decal(Decal {
        emissive: Some(Vec3::Y),
        albedo: None,
        ..red
    });
    let sum = draw(&scene)?;
    for x in [16, 48] {
        let [r, g, _, _] = pixel(&sum, x, 16);
        assert!(r > 200 && g > 200);
    }
    if !measure {
        let mut relief = |map, angle, count| {
            let mut scene = Scene::default();
            scene.mesh(
                ModelId(10),
                Affine3A::from_rotation_y(-0.4),
                &Look::default(),
            );
            for _ in 0..count {
                scene.decal(Decal {
                    normal_map: map,
                    rotation: glam::Quat::from_rotation_z(angle),
                    ..Default::default()
                });
            }
            draw(&scene)
        };
        let plain = relief(flat, 0., 0)?;
        assert!(relief(flat, 0., 32)? == plain);
        let toward = relief(east, 0., 1)?;
        let away = relief(east, std::f32::consts::PI, 1)?;
        assert!(pixel(&toward, 32, 32)[0] > pixel(&away, 32, 32)[0]);
        let mut sample = |stamp: Decal, mask: u8| {
            let mut test = Scene::default();
            test.set_world(world);
            test.set_world_decal_mask(0, mask);
            for x in [-0.5, 0.5] {
                test.decal(Decal {
                    center: Vec3::new(x, 0., stamp.center.z),
                    ..stamp
                });
            }
            draw(&test)
        };
        let base = sample(Decal::default(), 255)?;
        let paint = Decal {
            albedo_map: sign,
            ..Default::default()
        };
        let colored = sample(paint, 255)?;
        let masked = sample(paint, 0)?;
        for x in [16, 48] {
            assert_ne!(pixel(&base, x, 32), pixel(&colored, x, 32));
            assert_eq!(
                pixel(&masked, x, 32),
                pixel(if x == 16 { &base } else { &colored }, x, 32)
            );
            assert_eq!(pixel(&base, x - 16, 16), pixel(&colored, x - 16, 16));
        }
        for d in [
            Decal {
                albedo_mix: 0.,
                ..paint
            },
            Decal {
                modulate: glam::Vec4::ZERO,
                ..paint
            },
            Decal {
                center: Vec3::Z * 0.5,
                lower_fade: 1.,
                ..paint
            },
            Decal {
                center: -Vec3::Z * 0.5,
                upper_fade: 1.,
                ..paint
            },
            Decal {
                normal_map: sign,
                ..paint
            },
            Decal {
                emission_map: u16::MAX,
                ..paint
            },
        ] {
            assert!(sample(d, 255)? == base, "{d:?}");
        }
        for d in [
            Decal {
                normal_map: normal,
                ..Default::default()
            },
            Decal {
                orm_map: orm,
                ..Default::default()
            },
        ] {
            let shaded = sample(d, 255)?;
            let mut changed = [0; 2];
            for (i, (a, b)) in shaded
                .as_chunks::<4>()
                .0
                .iter()
                .zip(base.as_chunks::<4>().0.iter())
                .enumerate()
            {
                changed[i % 64 / 32] += usize::from(a != b);
            }
            assert!(changed[0] == 0 && changed[1] > 0, "{changed:?} {d:?}");
        }
        let glow = Decal {
            emission_map: embers,
            emission_energy: 2.,
            ..Default::default()
        };
        assert!(
            sample(
                Decal {
                    emission_energy: 0.,
                    ..glow
                },
                255
            )? == base
        );
        let lit = sample(glow, 255)?;
        assert!(lit.iter().zip(&base).any(|(a, b)| a > b));
    }
    if measure {
        eprintln!("adapter {:?}", adapter.get_info());
        let mut draw = |scene: &Scene| {
            capture_size(
                &gpu,
                &mut renderer,
                scene,
                SceneOverlays::default(),
                0.,
                [1280, 720],
            )
        };
        let mut sample = |scene: &Scene| -> Result<_, Error> {
            let pixels = draw(scene)?;
            #[allow(clippy::disallowed_methods, reason = "measure real GPU readback time")]
            // wall-clock: real time for a warmed frame including readback.
            let start = std::time::Instant::now();
            for _ in 0..4 {
                draw(scene)?;
            }
            Ok((pixels, start.elapsed() / 4))
        };
        scene.clear();
        for (id, x) in [(ModelId(8), -0.5), (ModelId(9), 0.5)] {
            for y in [-0.5, 0.5] {
                scene.mesh(
                    id,
                    Affine3A::from_translation(Vec3::new(x, y, 0.)),
                    &Look::default(),
                );
            }
        }
        let (baseline, time) = sample(&scene)?;
        eprintln!("1280x720 including readback, baseline {time:?}");
        for side in [16usize, 32] {
            let mut grid = Scene::default();
            for (id, x) in [(ModelId(8), -0.5), (ModelId(9), 0.5)] {
                for y in [-0.5, 0.5] {
                    grid.mesh(
                        id,
                        Affine3A::from_translation(Vec3::new(x, y, 0.)),
                        &Look::default(),
                    );
                }
            }
            let step = 2. / side as f32;
            for i in 0..side * side {
                grid.decal(Decal {
                    center: Vec3::new(
                        ((i % side) as f32 + 0.5) * step - 1.,
                        ((i / side) as f32 + 0.5) * step - 1.,
                        0.,
                    ),
                    half_size: Vec3::splat(step * 0.49),
                    albedo_map: sign,
                    ..Default::default()
                });
            }
            let (pixels, elapsed) = sample(&grid)?;
            let mut changed = vec![false; side * side];
            for (i, (a, b)) in pixels
                .as_chunks::<4>()
                .0
                .iter()
                .zip(baseline.as_chunks::<4>().0.iter())
                .enumerate()
            {
                if a != b {
                    changed[i / 1280 * side / 720 * side + i % 1280 * side / 1280] = true;
                }
            }
            assert!(changed.iter().all(|&v| v));
            eprintln!(
                "1280x720 including readback, {} visible stamps {elapsed:?}",
                side * side
            );
            assert!(elapsed < std::time::Duration::from_secs(2));
        }
    }
    Ok(())
}

#[test]
fn live_profile_passes() -> Result<(), Error> {
    // The debug session is process-wide, so other tests rendering at the same
    // time add their passes to its frame. Run this test alone in a child process.
    if std::env::var_os("AMPER_LIVE_PROFILE_ALONE").is_none() {
        let status = std::process::Command::new(std::env::current_exe().expect("test binary"))
            .args(["--exact", "live_profile_passes", "--test-threads=1"])
            .env("AMPER_LIVE_PROFILE_ALONE", "1")
            .status()
            .expect("run live_profile_passes alone");
        assert!(
            status.success(),
            "live_profile_passes failed when run alone"
        );
        return Ok(());
    }
    use std::{
        io::{BufRead, BufReader},
        net::TcpListener,
        time::Duration,
    };
    let listener = TcpListener::bind("127.0.0.1:0")?;
    listener.set_nonblocking(true)?;
    let mut session = amper_debug::Session::connect_to(listener.local_addr()?.port()).unwrap();
    let socket = (0..2000)
        .find_map(|_| {
            let result = listener.accept().ok();
            if result.is_none() {
                // wall-clock: poll backoff for local socket readiness.
                std::thread::sleep(Duration::from_millis(1));
            }
            result
        })
        .expect("accept timed out")
        .0;
    socket.set_read_timeout(Some(Duration::from_secs(3)))?;
    let mut lines = BufReader::new(socket).lines();
    for (features, source) in [
        (Features::TIMESTAMP_QUERY, "gpu"),
        (Features::empty(), "cpu"),
    ] {
        let (device, queue) = device_with(features)?;
        let gpu = GpuCx::new(&device, &queue);
        let (setup, scene) = corner();
        let mut renderer = Renderer::new(&gpu, FORMAT, Preset::High, &setup)?;
        session.begin(|_| unreachable!());
        capture(&gpu, &mut renderer, &scene, SceneOverlays::default())?;
        renderer.profile_submitted(&gpu);
        device.poll(PollType::Wait {
            submission_index: None,
            timeout: Some(Duration::from_secs(5)),
        })?;
        session.finish(&[], Default::default());
        // Both begin and finish can send late pass timings before the frame.
        let mut packets = lines.by_ref().take(3).map(|line| {
            let line = line.unwrap();
            eprintln!("{line}");
            serde_json::from_str::<serde_json::Value>(&line).unwrap()
        });
        let data = packets
            .find(|packet| packet["type"] != "passes")
            .expect("missing profile frame");
        assert_eq!(data["type"], "frame");
        let passes = data["data"]["passes"].as_array().unwrap();
        for name in ["Shadow", "Opaque", "Post"] {
            assert!(passes.iter().any(|p| p["source"] == source
                && p["name"] == name
                && p["ms"].as_f64().unwrap() > 0.));
        }
    }
    Ok(())
}

#[test]
fn camera_effect_images() -> Result<(), Error> {
    use amper_render::{CameraEffects, DepthOfField};
    let (device, queue) = device()?;
    let gpu = GpuCx::new(&device, &queue);
    let (mut setup, _) = corner();
    setup.post.ao = amper_render::Ao::Off;
    setup.post.ssao = None;
    let scene = |x| {
        let mut scene = Scene::default();
        scene.mesh(
            ModelId(0xff01),
            Affine3A::from_scale_rotation_translation(
                Vec3::splat(0.55),
                glam::Quat::from_rotation_z(0.25),
                Vec3::new(x, 0., 0.),
            ),
            &Look::default(),
        );
        scene
    };
    let left = scene(-0.28);
    let right = scene(0.28);
    for (preset, mobile_msaa) in [
        (Preset::High, false),
        (Preset::Medium, false),
        (Preset::Mobile, false),
        (Preset::Mobile, true),
    ] {
        setup.mobile_msaa = mobile_msaa;
        let mut r = Renderer::new(&gpu, FORMAT, preset, &setup)?;
        let shot = |r: &mut Renderer, s| capture(&gpu, r, s, SceneOverlays::default());
        let reference = shot(&mut r, &right)?;
        assert_eq!(r.camera_texture_bytes(), 0);
        let edge = |im: &[u8]| {
            (16..30)
                .map(|x| pixel(im, x, 32)[1].abs_diff(pixel(im, x + 1, 32)[1]))
                .max()
                .unwrap()
        };
        let mut images = vec![reference.clone()];
        for focus_distance in [0.4, 12.] {
            r.set_camera_effects(CameraEffects {
                dof: Some(DepthOfField {
                    focus_distance,
                    aperture_f_number: 0.7,
                    focal_length_mm: 150.,
                    ..Default::default()
                }),
                ..Default::default()
            });
            let blurred = shot(&mut r, &right)?;
            assert!(edge(&blurred) < edge(&reference), "defocus on {preset:?}");
            assert!(pixel(&blurred, 25, 32)[1] > 70);

            images.push(blurred);
        }
        r.set_camera_effects(CameraEffects {
            shutter_angle: 360.,
            ..Default::default()
        });
        shot(&mut r, &left)?;
        let moving = shot(&mut r, &right)?;
        let still = shot(&mut r, &right)?;
        assert!(
            edge(&moving) < edge(&still),
            "object velocity on {preset:?} {mobile_msaa}"
        );
        assert!(
            pixel(&moving, 20, 32)[1] > pixel(&still, 20, 32)[1] + 8,
            "external shutter on {preset:?} {mobile_msaa}"
        );
        images.push(moving);
        let pan = capture_camera::<false>(
            &gpu,
            &mut r,
            &right,
            SceneOverlays::default(),
            1.,
            [SIDE; 2],
            Vec3::X * 0.2,
        )?;
        let settled = capture_camera::<false>(
            &gpu,
            &mut r,
            &right,
            SceneOverlays::default(),
            2.,
            [SIDE; 2],
            Vec3::X * 0.2,
        )?;
        assert!(edge(&pan) < edge(&settled), "pan blur on {preset:?}");
        images.push(pan);
        // The object crosses the image as the camera moves the other way.
        shot(&mut r, &left)?;
        let combined = capture_camera::<false>(
            &gpu,
            &mut r,
            &right,
            SceneOverlays::default(),
            3.,
            [SIDE; 2],
            Vec3::X * 0.125,
        )?;
        assert!(
            pixel(&combined, 16, 32)[1] > 14,
            "pan and object motion {preset:?}"
        );

        r.set_camera_effects(CameraEffects {
            taa: true,
            sharpening: 0.3,
            ..Default::default()
        });
        for _ in 0..8 {
            shot(&mut r, &left)?;
        }
        let revealed = shot(&mut r, &right)?;
        for y in 24..40 {
            for x in 10..18 {
                assert_eq!(
                    pixel(&revealed, x, y),
                    pixel(&reference, x, y),
                    "ghost at {x}"
                );
            }
        }
        for _ in 0..14 {
            shot(&mut r, &right)?;
        }
        let accumulated = shot(&mut r, &right)?;
        assert_ne!(accumulated, revealed);
        for _ in 0..7 {
            let next = shot(&mut r, &right)?;
            let change: u32 = next
                .iter()
                .zip(&accumulated)
                .map(|(a, b)| u32::from(a.abs_diff(*b)))
                .sum();
            assert!(
                change < 64 * 64 * 12,
                "jitter instability {preset:?} {change}"
            );
        }
        let repeated = shot(&mut r, &right)?;
        let drift: u32 = accumulated
            .iter()
            .zip(repeated)
            .map(|(a, b)| u32::from(a.abs_diff(b)))
            .sum();
        assert!(drift < 64 * 64 * 4);
        images.push(accumulated);
        r.set_camera_effects(Default::default());
        let reduced = |r: &mut Renderer| {
            capture_scaled::<false>(
                &gpu,
                r,
                &right,
                SceneOverlays::default(),
                0.,
                [SIDE; 2],
                (Vec3::ZERO, 0.625),
            )
        };
        let bilinear = reduced(&mut r)?;
        r.set_camera_effects(CameraEffects {
            spatial_upscale: true,
            sharpening: 0.4,
            ..Default::default()
        });
        let scaled = reduced(&mut r)?;
        assert!(scaled != bilinear && edge(&scaled) > 45);
        assert!(pixel(&scaled, 45, 32)[0].abs_diff(pixel(&reference, 45, 32)[0]) < 3);
        images.push(scaled);
        if let Ok(dir) = std::env::var("AMPER_LENS_CAPTURE") {
            std::fs::write(
                format!("{dir}/{preset:?}-{mobile_msaa}.rgba"),
                images.concat(),
            )?;
        }
    }
    Ok(())
}

#[test]
fn camera_effects_compile_once_across_sizes_and_switches() -> Result<(), Error> {
    use amper_render::CameraEffects;
    let (device, queue) = device()?;
    let gpu = GpuCx::new(&device, &queue);
    let mut setup = RenderSetup::default();
    unlit(
        &mut setup,
        "@fragment fn bar(v: Fragment) -> @location(0) vec4<f32> { return vec4(1.0); }",
    );
    let scene = bars(0.);
    let shot = |r: &mut Renderer, size| {
        capture_scaled::<false>(
            &gpu,
            r,
            &scene,
            SceneOverlays::default(),
            0.,
            size,
            (Vec3::ZERO, 0.625),
        )
    };
    let focus = CameraEffects {
        dof: Some(Default::default()),
        ..Default::default()
    };
    let all = CameraEffects {
        taa: true,
        shutter_angle: 180.,
        spatial_upscale: true,
        sharpening: 0.3,
        ..focus
    };
    for preset in [Preset::High, Preset::Medium, Preset::Mobile] {
        let build = || -> Result<_, Error> {
            let mut r = Renderer::new(&gpu, FORMAT, preset, &setup)?;
            r.set_camera_effects(all);
            Ok(r)
        };
        let mut r = build()?;
        shot(&mut r, [SIDE; 2])?;
        let counts = r.pipeline_counts();
        let wide = [2 * SIDE, SIDE];
        let resized = shot(&mut r, wide)?;
        assert_eq!(r.pipeline_counts(), counts, "resize on {preset:?}");
        assert!(
            resized == shot(&mut build()?, wide)?,
            "a resized view draws what a new one draws on {preset:?}"
        );
        for effects in [CameraEffects::default(), focus, Default::default(), all] {
            r.set_camera_effects(effects);
            shot(&mut r, wide)?;
            assert_eq!(
                r.camera_texture_bytes() == 0,
                effects == Default::default(),
                "only a switch off frees the textures"
            );
            assert_eq!(r.pipeline_counts(), counts, "switch on {preset:?}");
        }
    }
    Ok(())
}

// Software Vulkan shares CPU time with concurrent builds. Report the
// median but check the lower quartile to separate contention from sustained
// regressions. Hardware must meet the median 60 Hz frame budget.
fn check_post_budget(device: &Device, times: &mut [f64]) {
    times.sort_by(f64::total_cmp);
    let median = times[times.len() / 2];
    let lower = times[times.len() / 4];
    println!("GPU post median {median:.4} ms, lower quartile {lower:.4} ms");
    assert!(times.iter().all(|t| t.is_finite() && *t >= 0.));
    if device.adapter_info().device_type == DeviceType::Cpu {
        assert!(lower < 33.34, "software post {lower} ms");
    } else {
        assert!(median < 16.67, "hardware post {median} ms");
    }
}

#[test]
fn camera_effect_cost() -> Result<(), Error> {
    let (device, queue) = device_with(Features::TIMESTAMP_QUERY)?;
    let gpu = GpuCx::new(&device, &queue);
    let (mut setup, scene) = corner();
    setup.profile_passes = true;
    setup.post.ao = amper_render::Ao::Off;
    for preset in [Preset::High, Preset::Medium, Preset::Mobile] {
        let mut r = Renderer::new(&gpu, FORMAT, preset, &setup)?;
        for enabled in [false, true] {
            if enabled {
                r.set_camera_effects(amper_render::CameraEffects {
                    taa: true,
                    shutter_angle: 180.,
                    dof: Some(Default::default()),
                    spatial_upscale: true,
                    sharpening: 0.3,
                    ..Default::default()
                });
            }
            let mut times = Vec::new();
            for i in 0..15 {
                capture_camera::<false>(
                    &gpu,
                    &mut r,
                    &scene,
                    SceneOverlays::default(),
                    i as f64,
                    [320, 180],
                    Vec3::X * i as f32 * 0.02,
                )?;
                if i >= 3 {
                    times.push(
                        r.read_timings(&gpu)?
                            .into_iter()
                            .find(|(name, _)| *name == "Post")
                            .unwrap()
                            .1,
                    );
                }
            }
            let bytes = r.camera_texture_bytes();
            assert!(bytes <= 48 * 320 * 180);
            print!("{preset:?} effects={enabled}, textures {bytes} bytes, ");
            check_post_budget(&device, &mut times);
        }
    }
    Ok(())
}

#[test]
fn camera_effect_webgl_shaders() {
    use naga::{back::glsl, valid};
    let module = naga::front::wgsl::parse_str(concat!(
        include_str!("../shaders/fullscreen.wgsl"),
        include_str!("../shaders/lens.wgsl")
    ))
    .unwrap();
    let info = valid::Validator::new(valid::ValidationFlags::all(), valid::Capabilities::empty())
        .validate(&module)
        .unwrap();
    for entry in module.entry_points.iter().filter(|e| e.name != "temporal") {
        let options = glsl::Options {
            version: glsl::Version::new_gles(300),
            ..Default::default()
        };
        let pipeline = glsl::PipelineOptions {
            shader_stage: entry.stage,
            entry_point: entry.name.clone(),
            multiview: None,
        };
        let mut source = String::new();
        glsl::Writer::new(
            &mut source,
            &module,
            &info,
            &options,
            &pipeline,
            Default::default(),
        )
        .unwrap()
        .write()
        .unwrap();
        if let Ok(dir) = std::env::var("AMPER_LENS_CAPTURE") {
            std::fs::write(format!("{dir}/{}.glsl", entry.name), source).unwrap();
        }
    }
}

#[test]
fn camera_effect_focus_plane() -> Result<(), Error> {
    let (device, queue) = device()?;
    let gpu = GpuCx::new(&device, &queue);
    let (mut setup, _) = corner();
    setup.post.ao = amper_render::Ao::Off;
    let mut scene = Scene::default();
    for (x, z) in [(-0.65, 2.), (0., 0.), (0.65, -4.)] {
        scene.mesh(
            ModelId(0xff01),
            Affine3A::from_scale_rotation_translation(
                Vec3::new(0.21, 0.55, 0.001),
                glam::Quat::IDENTITY,
                Vec3::new(x, 0., z),
            ),
            &Look::default(),
        );
    }
    let mut r = Renderer::new(&gpu, FORMAT, Preset::High, &setup)?;
    let mut images = Vec::new();
    for focus in [2., 4., 8.] {
        r.set_camera_effects(amper_render::CameraEffects {
            dof: Some(amper_render::DepthOfField {
                focus_distance: focus,
                focal_length_mm: 110.,
                aperture_f_number: 0.8,
                ..Default::default()
            }),
            ..Default::default()
        });
        let image = capture(&gpu, &mut r, &scene, SceneOverlays::default())?;
        images.push(image);
    }
    for (i, start) in [4, 25, 46].into_iter().enumerate() {
        let contrast = |im: &Vec<u8>| {
            (start - 3..start + 3)
                .map(|x| pixel(im, x, 32)[0].abs_diff(pixel(im, x + 1, 32)[0]))
                .max()
                .unwrap()
        };
        let focused = contrast(&images[i]);
        for (j, other) in images.iter().enumerate() {
            if i != j {
                assert!(
                    focused > contrast(other) + 10,
                    "subject {i} focus {j} {focused} {}",
                    contrast(other)
                );
            }
        }
    }
    if let Ok(dir) = std::env::var("AMPER_LENS_CAPTURE") {
        std::fs::write(format!("{dir}/focus.rgba"), images.concat())?;
    }
    Ok(())
}

#[test]
fn reflections_moving_door_swaps_complete_probe() -> Result<(), Error> {
    moving_door_swaps_complete_probe(false)
}

fn moving_door_swaps_complete_probe(measure: bool) -> Result<(), Error> {
    use amper_render::{ProbeBox, ReflectionProbe, Reflections};
    let (device, queue) = device()?;
    let gpu = GpuCx::new(&device, &queue);
    let bounds = ProbeBox {
        center: Vec3::ZERO,
        half_extent: Vec3::splat(2.),
        blend: 0.,
        resolution: 4,
    };
    let red = [0, 60, 0, 0, 0, 0, 0, 60];
    let green = [0, 0, 0, 60, 0, 0, 0, 60];
    let probe = ReflectionProbe::decode(&bounds.encode(&red.repeat(6 * 21)).unwrap()).unwrap();
    let mut cfg = Reflections {
        strength: 0.8,
        roughness: 1.,
        ..Default::default()
    };
    cfg.add_probe(probe.clone()).unwrap();
    let mut setup = RenderSetup::default();
    setup.post.ssao = None;
    setup.reflections = Some(cfg.clone());
    let id = ModelId(0xff22);
    setup.register_model(id, crease());
    setup.set_material_module(id,MaterialModule{
        label:"door receiver".into(),
        source:"@fragment fn black(v: Fragment) -> @location(0) vec4<f32> {return vec4(0.,0.,0.,1.);}".into(),
        passes:vec![MaterialPass::new(MaterialPhase::Opaque,"mesh_vertex",Some("black"))],
        textures:vec![],
    });
    let mut scene = Scene::default();
    scene.mesh(id, Affine3A::IDENTITY, &Look::default());
    let mut renderer = Renderer::new(&gpu, FORMAT, Preset::Medium, &setup)?;
    let mut draw = || capture(&gpu, &mut renderer, &scene, SceneOverlays::default());
    probe.invalidate(Vec3::splat(3.), Vec3::splat(4.));
    assert_eq!(
        cfg.refresh_probes(&device, 6, |_, _| unreachable!())
            .unwrap(),
        0
    );
    let closed = draw()?;
    assert!(pixel(&closed, 24, 32)[0] > 80);
    // A sliding door covers a green wall. Move again during the first refresh.
    let mut door_x = 0.5;
    probe.invalidate(Vec3::ZERO, Vec3::new(door_x, 1., 0.1));
    assert_eq!(
        cfg.refresh_probes(&device, 2, |_, _| Ok(red.repeat(21)))
            .unwrap(),
        2
    );
    probe.invalidate(Vec3::new(door_x, 0., 0.), Vec3::new(2.5, 1., 0.1));
    // Keep the first snapshot fixed. A moving door queues another capture
    // without starving this one, even with invalidation on every frame.
    for expected in 2..6 {
        probe.invalidate(Vec3::ZERO, Vec3::ONE);
        cfg.refresh_probes(&device, 1, |_, face| {
            assert_eq!(face, expected);
            Ok(red.repeat(21))
        })
        .unwrap();
        assert_eq!(draw()?, closed);
    }
    door_x = 2.5;
    for frame in 0..6 {
        #[allow(
            clippy::disallowed_methods,
            reason = "measure probe frame with readback"
        )]
        // wall-clock: real time for the ignored reflection cost benchmark.
        let start = measure.then(std::time::Instant::now);
        let count = cfg
            .refresh_probes(&device, 1, |b, face| {
                assert_eq!(face, frame);
                Ok(if door_x > b.half_extent.x { green } else { red }.repeat(21))
            })
            .unwrap();
        assert_eq!(count, 1);
        let image = draw()?;
        if let Some(start) = start {
            eprintln!("probe frame {frame} with readback {:?}", start.elapsed());
        }
        if frame < 5 {
            assert_eq!(image, closed);
        } else {
            let p = pixel(&image, 24, 32);
            assert!(p[1] > 80 && p[0] < 10, "{p:?}");
        }
    }
    assert_eq!(
        cfg.refresh_probes(&device, 1, |_, _| unreachable!())
            .unwrap(),
        0
    );
    Ok(())
}

#[test]
fn camera_effect_animated_character() -> Result<(), Error> {
    use amper_client_core::RigId;
    use amper_render::{CameraEffects, Lod};
    let (device, queue) = device()?;
    let gpu = GpuCx::new(&device, &queue);
    let mut model = crease();
    model.meshes[0].skinned = true;
    let part = &mut model.meshes[0].primitives[0];
    part.vertices.clear();
    let mut indices = Vec::new();
    // Torso, head, legs, stationary arm, swinging forearm and morphing glove.
    for (x, y, w, h, bone) in [
        (26, 18, 12, 22, 0),
        (27, 7, 10, 11, 0),
        (26, 40, 5, 17, 0),
        (33, 40, 5, 17, 0),
        (20, 19, 6, 18, 0),
        (38, 19, 7, 5, 0),
        (43, 19, 5, 15, 1),
        (43, 34, 5, 5, 1),
    ] {
        let start = part.vertices.len() as u16;
        for (u, v) in [(x, y + h), (x + w, y + h), (x, y), (x + w, y)] {
            part.vertices.push(Vertex::new(
                Vec3::new(u as f32 / 32. - 1., 1. - v as f32 / 32., 0.),
                Vec3::Z,
                glam::Vec2::ZERO,
                [if start == 20 && u == x + w { 1 } else { bone }, 0, 0, 0],
                [255, 0, 0, 0],
            ));
        }
        indices.extend([0, 1, 2, 2, 1, 3].map(|i| start + i));
    }
    part.indices = Indices::U16(indices);
    let original = part.vertices.clone();
    let mut blended = original.clone();
    for v in &mut blended[28..30] {
        v.position[1] -= 6. / 32.;
    }
    let id = ModelId(0xff00);
    let mut setup = RenderSetup::default();
    setup.register_model(id, model);
    setup.set_material_module(
        id,
        MaterialModule {
            label: "character".into(),
            source:
                "@fragment fn unlit(v: Fragment) -> @location(0) vec4<f32> { return vec4(1.0); }"
                    .into(),
            passes: vec![MaterialPass::new(
                MaterialPhase::Opaque,
                "mesh_vertex",
                Some("unlit"),
            )],
            textures: vec![],
        },
    );
    let mut r = Renderer::new(&gpu, FORMAT, Preset::High, &setup)?;
    let mut scene = Scene::default();
    let rig = RigId(1);
    scene.with_motion_id(42, |s| s.skinned(id, Lod::Lod0, rig, &Look::default()));
    let mut reordered = Scene::default();
    reordered.with_motion_id(99, |s| s.skinned(id, Lod::Lod0, RigId(0), &Look::default()));
    reordered.with_motion_id(42, |s| s.skinned(id, Lod::Lod0, rig, &Look::default()));
    let shot = |r: &mut Renderer, moved: bool| {
        let mut poses = PaletteArena::new(2, 2);
        if moved {
            poses
                .write_rig(RigId(0))
                .unwrap()
                .fill(Mat4::from_translation(Vec3::Y * 4.));
        }
        poses.write_rig(rig).unwrap()[1] =
            Mat4::from_translation(Vec3::X * if moved { 10. / 32. } else { 0. });
        assert!(r.set_morph_vertices(&device, id, 0, 0, if moved { &blended } else { &original }));
        capture_pose::<false, 10>(
            &gpu,
            r,
            if moved { &reordered } else { &scene },
            SceneOverlays::default(),
            0.,
            [SIDE; 2],
            (Vec3::ZERO, 1.),
            &poses,
        )
    };
    let before = shot(&mut r, false)?;
    let after = shot(&mut r, true)?;
    r.set_camera_effects(CameraEffects {
        shutter_angle: 360.,
        ..Default::default()
    });
    shot(&mut r, false)?;
    let blur = shot(&mut r, true)?;
    // Poses of a larger crowd stay behind in the pose texture. None of them may show.
    let mut crowd = PaletteArena::new(600, 2);
    for i in 0..600 {
        let pose = Mat4::from_translation(Vec3::ONE);
        crowd.write_rig(RigId(i)).unwrap().fill(pose);
    }
    for _ in 0..2 {
        capture_pose::<false, 10>(
            &gpu,
            &mut r,
            &scene,
            SceneOverlays::default(),
            0.,
            [SIDE; 2],
            (Vec3::ZERO, 1.),
            &crowd,
        )?;
    }
    r.reset_camera_history();
    shot(&mut r, false)?;
    assert!(shot(&mut r, true)? == blur, "old poses left a trace");
    r.set_camera_effects(CameraEffects {
        taa: true,
        ..Default::default()
    });
    for _ in 0..8 {
        shot(&mut r, false)?;
    }
    let taa = shot(&mut r, true)?;
    if let Ok(dir) = std::env::var("AMPER_LENS_CAPTURE") {
        std::fs::write(
            format!("{dir}/character.rgba"),
            [&before[..], &after, &blur, &taa].concat(),
        )?;
    }
    let value = |im: &[u8], x, y| pixel(im, x, y)[0];
    assert!(value(&before, 45, 29) > 200 && value(&after, 55, 29) > 200);
    for (x, y) in [(45, 29), (45, 36)] {
        assert!(
            value(&taa, x, y).abs_diff(value(&after, x, y)) < 5,
            "ghost at {x},{y}"
        );
    }
    for (x, y) in [(51, 30), (51, 33), (51, 35), (51, 39)] {
        assert!(
            value(&blur, x, y) > value(&after, x, y) + 20,
            "missing streak at {x},{y}"
        );
    }
    for (x, y) in [(32, 30), (24, 31), (50, 15), (50, 46)] {
        assert!(value(&blur, x, y).abs_diff(value(&after, x, y)) < 4);
    }
    Ok(())
}

/// Two unlit bars: the left one stands still, the right one can move.
fn bars(step: f32) -> Scene {
    let mut scene = Scene::default();
    for (id, x) in [(1, -0.5), (2, 0.3 + step)] {
        scene.with_motion_id(id, |s| {
            s.mesh(
                ModelId(0xfe00),
                glam::Affine3A::from_scale_rotation_translation(
                    Vec3::new(0.25, 1.2, 0.1),
                    glam::Quat::IDENTITY,
                    // A cuboid stands on its origin. Centre it on the view.
                    Vec3::new(x, -0.6, 0.),
                ),
                &Look::default(),
            );
        });
    }
    scene
}

fn unlit(setup: &mut RenderSetup, source: &'static str) {
    let id = ModelId(0xfe00);
    setup.register_model(id, amper_render::primitives::cuboid());
    setup.set_material_module(
        id,
        MaterialModule {
            label: "bar".into(),
            source: source.into(),
            passes: vec![MaterialPass::new(
                MaterialPhase::Opaque,
                "mesh_vertex",
                Some("bar"),
            )],
            textures: vec![],
        },
    );
}

#[test]
fn object_blur_ignores_the_camera_and_a_cut_clears_it() -> Result<(), Error> {
    let (device, queue) = device()?;
    let gpu = GpuCx::new(&device, &queue);
    let mut setup = RenderSetup::default();
    unlit(
        &mut setup,
        "@fragment fn bar(v: Fragment) -> @location(0) vec4<f32> { return vec4(1.0); }",
    );
    let poses = PaletteArena::new(0, 0);
    let shot = |r: &mut Renderer, scene: &Scene, pan: f32| {
        capture_pose::<false, 10>(
            &gpu,
            r,
            scene,
            SceneOverlays::default(),
            0.,
            [SIDE; 2],
            (Vec3::X * pan, 1.),
            &poses,
        )
    };
    // The camera pans by four pixels while the right bar moves by eight.
    let run = |object_blur_only: bool, shutter_angle: f32, cut: bool| -> Result<_, Error> {
        let mut r = Renderer::new(&gpu, FORMAT, Preset::High, &setup)?;
        let effects = amper_render::CameraEffects {
            shutter_angle,
            object_blur_only,
            ..Default::default()
        };
        let mut from = bars(0.);
        let mut to = bars(8. / 32.);
        from.set_camera_effects(effects);
        to.set_camera_effects(effects);
        if cut {
            to.cut_camera();
        }
        shot(&mut r, &from, 0.)?;
        shot(&mut r, &to, 4. / 32.)
    };
    let plain = run(false, 0., false)?;
    let all = run(false, 360., false)?;
    let objects = run(true, 360., false)?;
    let after_cut = run(true, 360., true)?;
    let changed = |image: &[u8], columns: std::ops::Range<u32>| {
        columns
            .filter(|&x| pixel(image, x, 32)[0].abs_diff(pixel(&plain, x, 32)[0]) > 20)
            .count()
    };
    assert!(changed(&all, 0..28) > 0, "a camera pan blurs by default");
    assert_eq!(changed(&objects, 0..28), 0, "the still bar stays sharp");
    assert!(changed(&objects, 28..SIDE) > 0, "the moving bar blurs");
    assert_eq!(changed(&after_cut, 0..SIDE), 0, "a cut has no blur");
    Ok(())
}

#[test]
fn a_cut_in_a_debug_view_clears_object_blur() -> Result<(), Error> {
    use amper_render::DebugView;

    let (device, queue) = device()?;
    let gpu = GpuCx::new(&device, &queue);
    let mut setup = RenderSetup::default();
    unlit(
        &mut setup,
        "@fragment fn bar(v: Fragment) -> @location(0) vec4<f32> { return vec4(1.0); }",
    );
    let mut renderer = Renderer::new(&gpu, FORMAT, Preset::High, &setup)?;
    renderer.set_camera_effects(amper_render::CameraEffects {
        shutter_angle: 360.,
        object_blur_only: true,
        ..Default::default()
    });
    let mut shot = |scene: &Scene| capture(&gpu, &mut renderer, scene, SceneOverlays::default());
    let from = bars(0.);
    let to = bars(8. / 32.);
    let sharp = shot(&to)?;
    shot(&from)?;
    assert!(
        shot(&to)? != sharp,
        "the moving bar should blur without a cut"
    );
    for view in [DebugView::Albedo, DebugView::ShadowMap0] {
        shot(&from)?;
        let mut debug = bars(0.);
        debug.set_debug_view(view);
        debug.cut_camera();
        shot(&debug)?;
        assert!(shot(&to)? == sharp, "blur survived a cut in {view:?}");
    }
    Ok(())
}

/// Unnamed draws of one model: another one comes first in the list, then goes again.
#[test]
fn still_objects_have_no_blur_when_another_joins_or_leaves() -> Result<(), Error> {
    let (device, queue) = device()?;
    let gpu = GpuCx::new(&device, &queue);
    let mut setup = RenderSetup::default();
    unlit(
        &mut setup,
        "@fragment fn bar(v: Fragment) -> @location(0) vec4<f32> { return vec4(1.0); }",
    );
    let poses = PaletteArena::new(0, 0);
    let scene = |columns: &[f32], effects| {
        let mut scene = Scene::default();
        for &x in columns {
            scene.mesh(
                ModelId(0xfe00),
                glam::Affine3A::from_scale_rotation_translation(
                    Vec3::new(0.2, 1.2, 0.1),
                    glam::Quat::IDENTITY,
                    Vec3::new(x, -0.6, 0.),
                ),
                &Look::default(),
            );
        }
        scene.set_camera_effects(effects);
        scene
    };
    let run = |from: &[f32], to: &[f32], effects| -> Result<_, Error> {
        let mut r = Renderer::new(&gpu, FORMAT, Preset::High, &setup)?;
        let mut last = Vec::new();
        for columns in [from, to] {
            last = capture_pose::<false, 10>(
                &gpu,
                &mut r,
                &scene(columns, effects),
                SceneOverlays::default(),
                0.,
                [SIDE; 2],
                (Vec3::ZERO, 1.),
                &poses,
            )?;
        }
        Ok(last)
    };
    let effects = |shutter_angle, object_blur_only, taa| amper_render::CameraEffects {
        shutter_angle,
        object_blur_only,
        taa,
        ..Default::default()
    };
    let still = [0., 0.5];
    let with_another = [-0.5, 0., 0.5];
    for (name, from, to) in [
        ("joins", &still[..], &with_another[..]),
        ("leaves", &with_another[..], &still[..]),
    ] {
        let sharp = run(from, to, effects(0., false, false))?;
        assert!(pixel(&sharp, 32, 32)[0] > 200, "the still bar is in view");
        for object_blur_only in [false, true] {
            assert!(
                run(from, to, effects(360., object_blur_only, false))? == sharp,
                "a still bar blurs when another {name}"
            );
        }
    }
    let moved = [0., 0.75];
    let step = |effects| run(&still, &moved, effects);
    assert!(
        step(effects(360., false, false))? != step(effects(0., false, false))?,
        "an unnamed bar that moves still blurs"
    );
    assert!(
        step(effects(360., true, false))? == step(effects(0., false, false))?,
        "object-only blur leaves an unnamed bar sharp"
    );
    assert!(
        step(effects(0., true, true))? == step(effects(0., false, true))?,
        "object-only blur takes nothing from anti-aliasing"
    );
    Ok(())
}

/// Draws unnamed skinned bars, each `(rig, x)` posed at `x` by its own rig, for two frames and
/// returns the second. World-space rigs all share one root, so only the rig tells them apart.
fn skinned_bars(from: &[(u32, f32)], to: &[(u32, f32)], shutter: f32) -> Result<Vec<u8>, Error> {
    use amper_client_core::RigId;
    let (device, queue) = device()?;
    let gpu = GpuCx::new(&device, &queue);
    let mut model = crease();
    model.meshes[0].skinned = true;
    let part = &mut model.meshes[0].primitives[0];
    part.vertices = [(-0.1, -0.6), (0.1, -0.6), (-0.1, 0.6), (0.1, 0.6)]
        .map(|(x, y)| {
            Vertex::new(
                Vec3::new(x, y, 0.),
                Vec3::Z,
                glam::Vec2::ZERO,
                [0; 4],
                [255, 0, 0, 0],
            )
        })
        .to_vec();
    part.indices = Indices::U16(vec![0, 1, 2, 2, 1, 3]);
    let id = ModelId(0xff00);
    let mut setup = RenderSetup::default();
    setup.register_model(id, model);
    setup.set_material_module(
        id,
        MaterialModule {
            label: "skinned bar".into(),
            source: "@fragment fn bar(v: Fragment) -> @location(0) vec4<f32> { return vec4(1.0); }"
                .into(),
            passes: vec![MaterialPass::new(
                MaterialPhase::Opaque,
                "mesh_vertex",
                Some("bar"),
            )],
            textures: vec![],
        },
    );
    let mut r = Renderer::new(&gpu, FORMAT, Preset::High, &setup)?;
    let mut last = Vec::new();
    for bars in [from, to] {
        let mut poses = PaletteArena::new(bars.len(), 1);
        let mut scene = Scene::default();
        for &(rig, x) in bars {
            let rig = RigId(rig);
            poses
                .write_rig(rig)
                .unwrap()
                .fill(Mat4::from_translation(Vec3::X * x));
            scene.skinned(id, amper_render::Lod::Lod0, rig, &Look::default());
        }
        scene.set_camera_effects(amper_render::CameraEffects {
            shutter_angle: shutter,
            ..Default::default()
        });
        last = capture_pose::<false, 10>(
            &gpu,
            &mut r,
            &scene,
            SceneOverlays::default(),
            0.,
            [SIDE; 2],
            (Vec3::ZERO, 1.),
            &poses,
        )?;
    }
    Ok(last)
}

#[test]
fn still_skinned_objects_have_no_blur_when_another_joins_or_leaves() -> Result<(), Error> {
    let still = [(4, 0.), (5, 0.5)];
    let with_another = [(3, -0.5), (4, 0.), (5, 0.5)];
    for (name, from, to) in [
        ("joins", &still[..], &with_another[..]),
        ("leaves", &with_another[..], &still[..]),
    ] {
        let sharp = skinned_bars(from, to, 0.)?;
        assert!(pixel(&sharp, 32, 32)[0] > 200, "the still bar is in view");
        assert!(
            skinned_bars(from, to, 360.)? == sharp,
            "a still skinned bar blurs when another {name}"
        );
    }
    let moved = [(4, 0.), (5, 0.75)];
    assert!(
        skinned_bars(&still, &moved, 360.)? != skinned_bars(&still, &moved, 0.)?,
        "a skinned bar that moves still blurs"
    );
    Ok(())
}

/// The number of draws holds, so their count says nothing about who is who.
#[test]
fn a_still_skinned_object_has_no_blur_when_one_leaves_as_another_joins() -> Result<(), Error> {
    let (from, to) = ([(3, -0.5), (4, 0.)], [(4, 0.), (5, 0.5)]);
    let sharp = skinned_bars(&from, &to, 0.)?;
    assert!(pixel(&sharp, 32, 32)[0] > 200, "the still bar is in view");
    assert!(
        skinned_bars(&from, &to, 360.)? == sharp,
        "a still skinned bar takes the place of the one that left as its own last one"
    );
    Ok(())
}

#[test]
fn custom_materials_reflect_the_scene_sky() -> Result<(), Error> {
    let (device, queue) = device()?;
    let gpu = GpuCx::new(&device, &queue);
    let sky = amper_render::sky::Sky::Procedural {
        zenith: Vec3::new(0., 0., 0.8),
        horizon: Vec3::new(0., 0.2, 0.),
        ground: Vec3::new(0.8, 0., 0.),
        radius_degrees: 0.01,
    }
    .load(|_| unreachable!())?;
    for preset in [Preset::High, Preset::Medium, Preset::Mobile] {
        let colour = |source: &'static str| -> Result<[u8; 4], Error> {
            let mut setup = RenderSetup::default();
            setup.post.ssao = None;
            unlit(&mut setup, source);
            let mut r = Renderer::new(&gpu, FORMAT, preset, &setup)?;
            let mut scene = bars(0.);
            scene.set_sky(&sky);
            let image = capture(&gpu, &mut r, &scene, SceneOverlays::default())?;
            Ok(pixel(&image, 16, 32))
        };
        let up = colour(
            "@fragment fn bar(v: Fragment) -> @location(0) vec4<f32> { return vec4(image_reflection(vec3(0., 1., 0.), 0.), 1.); }",
        )?;
        let down = colour(
            "@fragment fn bar(v: Fragment) -> @location(0) vec4<f32> { return vec4(image_reflection(vec3(0., -1., 0.), 0.), 1.); }",
        )?;
        assert!(up[2] > up[0] + 60, "{preset:?} up {up:?}");
        assert!(down[0] > down[2] + 60, "{preset:?} down {down:?}");
        let paint = colour(
            "@fragment fn bar(v: Fragment) -> @location(0) vec4<f32> { return vec4(image_specular(vec3(0., 1., 0.), vec3(0., 1., 0.), vec3(0.04), 0.), 1.); }",
        )?;
        let metal = colour(
            "@fragment fn bar(v: Fragment) -> @location(0) vec4<f32> { return vec4(image_specular(vec3(0., 1., 0.), vec3(0., 1., 0.), vec3(1.), 0.), 1.); }",
        )?;
        assert!(metal[2] > paint[2] + 60, "{preset:?} {metal:?} {paint:?}");
    }
    Ok(())
}

#[test]
fn a_preview_preserves_the_main_sky_and_pending_bake() -> Result<(), Error> {
    use amper_render::{FrameInputs, LightingFrame, TargetFrame, TargetView, sky};
    let (device, queue) = device()?;
    let gpu = GpuCx::new(&device, &queue);
    let mut setup = RenderSetup::default();
    setup.post.ssao = None;
    unlit(
        &mut setup,
        "@fragment fn bar(v: Fragment) -> @location(0) vec4<f32> { return vec4(image_reflection(vec3(0., 1., 0.), 0.), 1.); }",
    );
    let mut r = Renderer::new(&gpu, FORMAT, Preset::Medium, &setup)?;
    let mut scene = bars(0.);
    scene.set_sky(
        &sky::Sky::Procedural {
            zenith: Vec3::ONE,
            horizon: Vec3::ONE,
            ground: Vec3::ONE,
            radius_degrees: 0.01,
        }
        .load(|_| unreachable!())?,
    );
    let mut light = LightingFrame::default();
    for frame in 0..=6 {
        light.sun.color = if frame == 0 { Vec3::X } else { Vec3::Z };
        scene.set_frame_inputs(FrameInputs {
            lighting: Some(light),
            ..Default::default()
        });
        if frame == 2 {
            let mut target = r.create_target(&gpu, [SIDE; 2])?;
            let mut encoder = device.create_command_encoder(&Default::default());
            r.encode_target(
                &gpu,
                &mut encoder,
                &mut target,
                &TargetFrame {
                    view: TargetView {
                        view: Mat4::IDENTITY,
                        projection: Mat4::IDENTITY,
                        eye: Vec3::ZERO,
                        clear: Color::TRANSPARENT,
                        lighting: None,
                    },
                    time: Default::default(),
                    scene: &scene,
                    palettes: &PaletteArena::new(0, 0),
                },
                &Assets::default(),
            )?;
            queue.submit([encoder.finish()]);
        }
        let image = capture(&gpu, &mut r, &scene, SceneOverlays::default())?;
        let [red, _, blue, _] = pixel(&image, 16, 32);
        if frame < 6 {
            assert!(red > blue, "frame {frame}");
        } else {
            assert!(blue > red);
        }
    }
    Ok(())
}

#[test]
fn a_model_copy_has_its_own_morph() -> Result<(), Error> {
    let (device, queue) = device()?;
    let gpu = GpuCx::new(&device, &queue);
    let mut setup = RenderSetup::default();
    unlit(
        &mut setup,
        "@fragment fn bar(v: Fragment) -> @location(0) vec4<f32> { return vec4(1.0); }",
    );
    let (model, copy) = (ModelId(0xfe00), ModelId(0xfe01));
    let mut scene = Scene::default();
    for (id, x) in [(model, -0.5), (copy, 0.5)] {
        let place = Affine3A::from_scale_rotation_translation(
            Vec3::new(0.25, 1.2, 0.1),
            glam::Quat::IDENTITY,
            Vec3::new(x, -0.6, 0.),
        );
        scene.mesh(id, place, &Look::default());
    }
    let shape = amper_render::primitives::cuboid().meshes[0].primitives[0]
        .vertices
        .clone();
    let mut away = shape.clone();
    for vertex in &mut away {
        vertex.position[1] += 5.;
    }
    let shown = |r: &mut Renderer| -> Result<[bool; 2], Error> {
        let image = capture(&gpu, r, &scene, SceneOverlays::default())?;
        Ok([16, 48].map(|x| pixel(&image, x, 32)[0] > 200))
    };
    let mut r = Renderer::new(&gpu, FORMAT, Preset::Medium, &setup)?;
    assert!(!r.copy_model(ModelId(0xfe02), copy) && !r.copy_model(model, model));
    assert_eq!(shown(&mut r)?, [true, false]);
    assert!(r.copy_model(model, copy) && !r.copy_model(copy, model));
    assert_eq!(shown(&mut r)?, [true, true]);
    assert!(r.set_morph_vertices(&device, copy, 0, 0, &away));
    assert_eq!(shown(&mut r)?, [true, false]);
    assert!(r.set_morph_vertices(&device, copy, 0, 0, &shape));
    assert!(r.set_morph_vertices(&device, model, 0, 0, &away));
    assert_eq!(shown(&mut r)?, [false, true]);
    // A renderer rebuilt for new settings keeps the copy.
    let mut rebuilt = Renderer::new(&gpu, FORMAT, Preset::High, &setup)?;
    rebuilt.take_models(&gpu, &mut r);
    assert_eq!(shown(&mut rebuilt)?, [true, true]);
    assert!(rebuilt.remove_model_copy(copy) && !rebuilt.remove_model_copy(model));
    assert_eq!(shown(&mut rebuilt)?, [true, false]);
    Ok(())
}

#[test]
fn replacing_a_copy_discards_its_motion() -> Result<(), Error> {
    let (device, queue) = device()?;
    let gpu = GpuCx::new(&device, &queue);
    let mut setup = RenderSetup::default();
    unlit(
        &mut setup,
        "@fragment fn bar(v: Fragment) -> @location(0) vec4<f32> { return vec4(1.0); }",
    );
    let mut r = Renderer::new(&gpu, FORMAT, Preset::High, &setup)?;
    capture(&gpu, &mut r, &bars(0.), SceneOverlays::default())?;
    let (model, copy) = (ModelId(0xfe00), ModelId(0xfe01));
    let shot = |r: &mut Renderer, x| {
        let mut scene = Scene::default();
        scene.with_motion_id(1, |s| {
            s.mesh(
                copy,
                Affine3A::from_scale_rotation_translation(
                    Vec3::new(0.25, 1.2, 0.1),
                    glam::Quat::IDENTITY,
                    Vec3::new(x, -0.6, 0.),
                ),
                &Look::default(),
            );
        });
        scene.set_camera_effects(amper_render::CameraEffects {
            shutter_angle: 360.,
            object_blur_only: true,
            ..Default::default()
        });
        capture(&gpu, r, &scene, SceneOverlays::default())
    };
    assert!(r.copy_model(model, copy));
    let sharp = shot(&mut r, 0.)?;
    shot(&mut r, 0.25)?;
    assert!(shot(&mut r, 0.)? != sharp);
    for remove in [false, true] {
        shot(&mut r, 0.25)?;
        if remove {
            assert!(r.remove_model_copy(copy));
        }
        assert!(r.copy_model(model, copy));
        assert!(shot(&mut r, 0.)? == sharp);
    }
    Ok(())
}

#[test]
fn a_still_draw_stays_sharp_when_another_joins_before_it() -> Result<(), Error> {
    let (device, queue) = device()?;
    let gpu = GpuCx::new(&device, &queue);
    let mut setup = RenderSetup::default();
    unlit(
        &mut setup,
        "@fragment fn bar(v: Fragment) -> @location(0) vec4<f32> { return vec4(1.0); }",
    );
    // No identities: these draws are only known by their place in the list.
    let bars = |places: &[f32], shutter_angle: f32| {
        let mut scene = Scene::default();
        for &x in places {
            scene.mesh(
                ModelId(0xfe00),
                glam::Affine3A::from_scale_rotation_translation(
                    Vec3::new(0.25, 1.2, 0.1),
                    glam::Quat::IDENTITY,
                    Vec3::new(x, -0.6, 0.),
                ),
                &Look::default(),
            );
        }
        scene.set_camera_effects(amper_render::CameraEffects {
            shutter_angle,
            object_blur_only: true,
            ..Default::default()
        });
        scene
    };
    let run = |shutter_angle: f32| -> Result<_, Error> {
        let mut r = Renderer::new(&gpu, FORMAT, Preset::High, &setup)?;
        let before = bars(&[0.3], shutter_angle);
        let after = bars(&[-0.1, 0.3], shutter_angle);
        capture(&gpu, &mut r, &before, SceneOverlays::default())?;
        capture(&gpu, &mut r, &after, SceneOverlays::default())
    };
    assert!(run(0.)? == run(360.)?, "nothing moved, so nothing blurs");
    Ok(())
}

#[test]
fn a_reflection_sky_changes_only_what_surfaces_mirror() -> Result<(), Error> {
    let (device, queue) = device()?;
    let gpu = GpuCx::new(&device, &queue);
    let sky = amper_render::sky::Sky::default().load(|_| unreachable!())?;
    for preset in [Preset::High, Preset::Medium, Preset::Mobile] {
        let image = |source: &'static str, reflect: bool| -> Result<_, Error> {
            let mut setup = RenderSetup::default();
            setup.post.ssao = None;
            unlit(&mut setup, source);
            let mut r = Renderer::new(&gpu, FORMAT, preset, &setup)?;
            let mut scene = bars(0.);
            if reflect {
                scene.set_reflection_sky(&sky);
            }
            capture(&gpu, &mut r, &scene, SceneOverlays::default())
        };
        let ambient = "@fragment fn bar(v: Fragment) -> @location(0) vec4<f32> { return vec4(sample_sh(vec3(0., 1., 0.)), 1.); }";
        assert!(
            image(ambient, false)? == image(ambient, true)?,
            "{preset:?}: the ambient light and the background stay"
        );
        let mirror = "@fragment fn bar(v: Fragment) -> @location(0) vec4<f32> { return vec4(image_reflection(vec3(0., 1., 0.), 0.), 1.); }";
        assert!(
            image(mirror, false)? != image(mirror, true)?,
            "{preset:?}: surfaces mirror the sky"
        );
    }
    Ok(())
}

#[test]
fn transparent_multimesh_sorts_an_offset_mesh_like_an_individual_draw() -> Result<(), Error> {
    use amper_render::multimesh::{MultiMesh, Placement};
    let (device, queue) = device()?;
    let gpu = GpuCx::new(&device, &queue);
    let mut setup = RenderSetup::default();
    setup.post.ssao = None;
    let back = ModelId(42);
    let front = ModelId(43);
    for (id, z, color) in [
        (back, -4., [1., 0., 0., 0.6]),
        (front, 0., [0., 1., 0., 0.6]),
    ] {
        let mut model = amper_render::primitives::cuboid();
        model.meshes[0].transform = Mat4::from_translation(Vec3::Z * z);
        model.meshes[0].primitives[0].material = Some(0);
        model.materials = vec![amper_assets::Material {
            alpha: amper_assets::AlphaMode::Blend,
            base_color: color,
            ..Default::default()
        }];
        setup.register_model(id, model);
    }
    let mut renderer = Renderer::new(&gpu, FORMAT, Preset::Medium, &setup)?;
    let pivot = Affine3A::from_translation(Vec3::Z * 2.);
    let mut scene = Scene::default();
    scene.mesh(front, Affine3A::IDENTITY, &Look::default());
    let single = capture(&gpu, &mut renderer, &scene, SceneOverlays::default())?;
    scene.mesh(back, pivot, &Look::default());
    let expected = capture(&gpu, &mut renderer, &scene, SceneOverlays::default())?;
    assert!(expected != single);
    scene.clear();
    scene.mesh(front, Affine3A::IDENTITY, &Look::default());
    std::sync::Arc::new(MultiMesh::new(
        [Placement::new(pivot, [1.; 4], [0.; 4])],
        8.,
        6.,
        0.,
    ))
    .submit(&mut scene, back, [0.; 3], None);
    assert!(capture(&gpu, &mut renderer, &scene, SceneOverlays::default())? == expected);
    Ok(())
}

#[test]
fn transparent_multimesh_matches_individual_draws() -> Result<(), Error> {
    use amper_render::multimesh::{MultiMesh, Placement};
    let (device, queue) = device()?;
    let gpu = GpuCx::new(&device, &queue);
    let mut setup = RenderSetup::default();
    setup.post.ssao = None;
    let id = ModelId(42);
    let mut model = amper_render::primitives::cuboid();
    model.meshes[0].primitives[0].material = Some(0);
    model.materials = vec![amper_assets::Material {
        alpha: amper_assets::AlphaMode::Blend,
        base_color: [1., 0., 0., 0.6],
        ..Default::default()
    }];
    setup.register_model(id, model);
    let mut renderer = Renderer::new(&gpu, FORMAT, Preset::Medium, &setup)?;
    let transforms = [0.25, 0.75].map(|x| {
        Affine3A::from_scale_rotation_translation(
            Vec3::splat(0.35),
            glam::Quat::IDENTITY,
            Vec3::new(x, 0.25, 1. - x),
        )
    });
    let render = |renderer: &mut Renderer, mode| {
        let mut scene = Scene::default();
        let submit = |scene: &mut Scene, items: &[Affine3A]| {
            std::sync::Arc::new(MultiMesh::new(
                items.iter().map(|&t| Placement::new(t, [1.; 4], [0.; 4])),
                4.,
                1.,
                0.,
            ))
            .submit(scene, id, [0.; 3], None);
        };
        if mode == 1 {
            submit(&mut scene, &transforms);
        } else {
            for (i, t) in transforms.into_iter().enumerate() {
                if mode == 2 || (mode == 3 && i == 1) {
                    submit(&mut scene, &[t]);
                } else {
                    scene.mesh(id, t, &Look::default());
                }
            }
        }
        capture(&gpu, renderer, &scene, SceneOverlays::default())
    };
    let expected = render(&mut renderer, 0)?;
    for x in [40, 56] {
        assert_ne!(pixel(&expected, x, 18), pixel(&expected, 0, 0));
    }
    for mode in 1..=3 {
        assert!(render(&mut renderer, mode)? == expected, "mode {mode}");
    }
    Ok(())
}

#[test]
fn reflections_diffused_tiles() -> Result<(), Error> {
    reflection_tiles(false, true, true)
}

#[test]
fn reflections_split_coverage() -> Result<(), Error> {
    reflection_tiles(false, false, true)
}

#[test]
fn reflections_polished_and_matte_tiles() -> Result<(), Error> {
    polished_and_matte_tiles(false)
}

fn polished_and_matte_tiles(measure: bool) -> Result<(), Error> {
    reflection_tiles(measure, false, false)
}

fn reflection_tiles(measure: bool, scattering: bool, split: bool) -> Result<(), Error> {
    use amper_assets::{Material, Shading};
    use amper_render::{ProbeBox, ReflectionProbe, Reflections};
    let (device, queue) = device()?;
    let gpu = GpuCx::new(&device, &queue);
    let mut setup = RenderSetup::default();
    setup.post.ssao = None;

    let mut scene = Scene::default();
    // Split the near slope into adjacent strips facing the same green wall.
    let mut model = crease();
    let mesh = &mut model.meshes[0];
    let fold = mesh.primitives.pop().unwrap();
    for (i, roughness) in [0., 1., 0.5].into_iter().enumerate() {
        let mut tile = fold.clone();
        tile.material = Some(i as _);
        tile.indices = Indices::U16(if i == 2 {
            vec![1, 2, 4, 4, 2, 5]
        } else {
            vec![0, 1, 3, 3, 1, 4]
        });
        if i < 2 {
            for v in &mut tile.vertices {
                v.position[1] = v.position[1] * 0.5 + 0.5 - i as f32;
                if split {
                    v.position[1] -= 1. / 64.;
                    // Half coverage at row 32. Separate the surfaces enough
                    // for diffusion to reject this silhouette.
                    v.position[2] += (1. - i as f32) * 0.03;
                }
            }
        }
        mesh.primitives.push(tile);
        model.materials.push(Material {
            shading: Shading::Pbr,
            roughness,
            lobes: amper_assets::Lobes {
                scattering: if scattering && i < 2 { 1. } else { 0. },
                ..Default::default()
            },
            base_color: [0., 0., 0., if i == 1 { 0.6 } else { 1. }],
            alpha: if i == 1 {
                amper_assets::AlphaMode::Mask(0.5)
            } else {
                amper_assets::AlphaMode::Opaque
            },
            emissive: if i == 2 { [0., 1., 0.] } else { [0.; 3] },
            ..Default::default()
        });
    }
    let id = ModelId(0xff23);
    setup.register_model(id, model);
    scene.mesh(id, Affine3A::IDENTITY, &Look::default());
    let b = ProbeBox {
        center: Vec3::ZERO,
        half_extent: Vec3::splat(2.),
        blend: 0.,
        resolution: 2,
    };
    let mut faces = [0, 0, 0, 0, 0, 60, 0, 60].repeat(24);
    faces.extend([0, 60, 0, 0, 0, 0, 0, 60].repeat(6));
    let probe = ReflectionProbe::decode(&b.encode(&faces).unwrap()).unwrap();
    for preset in [Preset::Medium, Preset::High] {
        for screen_space in [false, true] {
            setup.reflections = Some(Reflections {
                screen_space,
                probes: [Some(probe.clone()), None, None, None],
                strength: 0.8,
                roughness: 0.,
                ..Default::default()
            });
            if split && (!screen_space || preset != Preset::High) {
                continue;
            }
            if preset == Preset::High {
                setup.reflections.as_mut().unwrap().screen_space = false;
                amper_render::environment::Effects {
                    ssr: screen_space,
                    ..Default::default()
                }
                .configure(&mut setup);
            }
            let mut renderer = Renderer::new(&gpu, FORMAT, preset, &setup)?;
            let image = capture(&gpu, &mut renderer, &scene, SceneOverlays::default())?;
            // One color snapshot, R32F depth chain, and High's four receiver tags.
            let side = (SIDE as f32 * preset.scale()).round_ties_even() as u32;
            let depth_bytes: u64 = (0..=side.ilog2())
                .map(|i| u64::from(side >> i).pow(2) * 4)
                .sum();
            let color_bytes = if preset == Preset::High { 12 } else { 4 };
            assert_eq!(
                renderer.ssr_texture_bytes(),
                if screen_space {
                    depth_bytes + u64::from(side).pow(2) * color_bytes
                } else {
                    0
                }
            );
            let sharp = pixel(&image, 24, 20);
            let matte = pixel(&image, 24, 44);
            assert_eq!((sharp[3], matte[3]), (255, 255));
            if screen_space {
                assert!(
                    sharp[1] > 80 && sharp[0] < 15 && matte[0] > 80 && matte[1] < 15,
                    "{preset:?} {sharp:?} {matte:?}"
                );
            } else {
                assert!(
                    sharp[2] > 80 && matte[2] > 80,
                    "{preset:?} {sharp:?} {matte:?}"
                );
            }
            if split {
                let edge = pixel(&image, 24, 32);
                assert!(
                    edge[0].abs_diff(matte[0] / 2) < 20 && edge[1].abs_diff(sharp[1] / 2) < 20,
                    "split {edge:?}, sharp {sharp:?}, matte {matte:?}"
                );
                // Farther left the glossy ray misses the wall and sees the blue mip.
                let miss = pixel(&image, 8, 32);
                assert!(
                    miss[0] > 75 && miss[2] > 75 && miss[1] < 15,
                    "fallback {miss:?}"
                );
                return Ok(());
            }
            if !measure {
                continue;
            }
            let mut times = Vec::new();
            for _ in 0..9 {
                #[allow(clippy::disallowed_methods, reason = "measure SSR frame with readback")]
                // wall-clock: real time for the ignored reflection cost benchmark.
                let start = std::time::Instant::now();
                capture(&gpu, &mut renderer, &scene, SceneOverlays::default())?;
                times.push(start.elapsed());
            }
            times.sort();
            eprintln!(
                "{:?} {preset:?} SSR={screen_space} 64x64 median with readback {:?}",
                device.adapter_info().name,
                times[4]
            );
        }
    }
    if !measure {
        // Override both tiles with a matte graph. The probe's rough mip is red.
        use amper_render::shader_graph::{Graph, Node, Op};
        let mut white = Node::new(Op::Color, [0; 2]);
        white.value = [1.; 3];
        let mut output = Node::new(Op::Pbr, [0; 2]);
        output.inputs[2] = Some(1);
        let graph = Graph {
            version: 1,
            nodes: [(1, white), (2, output)].into(),
        };
        setup.set_material_module(id, graph.material()?);
        let mut renderer = Renderer::new(&gpu, FORMAT, Preset::Medium, &setup)?;
        let image = capture(&gpu, &mut renderer, &scene, SceneOverlays::default())?;
        for y in [20, 44] {
            let tile = pixel(&image, 24, y);
            assert!(
                tile[0].saturating_sub(tile[1].max(tile[2])) > 150,
                "graph {tile:?}"
            );
        }
    }
    Ok(())
}

#[test]
fn reflection_cone_spreads_a_narrow_highlight() -> Result<(), Error> {
    let (device, queue) = device()?;
    let gpu = GpuCx::new(&device, &queue);
    let mut setup = RenderSetup::default();
    setup.post.ssao = None;
    setup.reflections = Some(amper_render::Reflections {
        screen_space: true,
        sky: [0.; 3],
        strength: 1.,
        ..Default::default()
    });
    let id = ModelId(0xff24);
    setup.register_model(id, crease());
    let mut scene = Scene::default();
    scene.mesh(id, Affine3A::IDENTITY, &Look::default());
    let mut stripe = |tag: f32| -> Result<Vec<u8>, Error> {
        setup.set_material_module(
            id,
            MaterialModule {
                label: "thin green stripe".into(),
                source: format!(
                    "@fragment fn stripe(v: Fragment) -> @location(0) vec4<f32> {{
                let lit = v.world.x > 0.0 && abs(v.world.y) < 0.03;
                return vec4(0.0,select(0.0,1.0,lit),0.0,{tag:.4});
            }}"
                )
                .into(),
                passes: vec![MaterialPass::new(
                    MaterialPhase::Opaque,
                    "mesh_vertex",
                    Some("stripe"),
                )],
                textures: vec![],
            },
        );
        let mut renderer = Renderer::new(&gpu, FORMAT, Preset::Medium, &setup)?;
        let image = capture(&gpu, &mut renderer, &scene, SceneOverlays::default())?;
        Ok((24..40).map(|y| pixel(&image, 24, y)[1]).collect())
    };
    let sharp = stripe(0.)?;
    let rough = stripe(0.6)?;
    assert!(sharp[8] > rough[8] && rough[8] > 10, "{sharp:?} {rough:?}");
    let first = rough.iter().position(|&c| c > 10).unwrap();
    let last = rough.iter().rposition(|&c| c > 10).unwrap();
    assert!(rough[first..=last].iter().all(|&c| c > 10), "{rough:?}");
    let width = |pixels: &[u8]| pixels.iter().filter(|&&c| c > 10).count();
    assert!(width(&rough) > width(&sharp), "{sharp:?} {rough:?}");
    Ok(())
}

#[test]
#[ignore = "real time, run on an idle adapter"]
fn reflection_frame_time() -> Result<(), Error> {
    moving_door_swaps_complete_probe(true)?;
    polished_and_matte_tiles(true)
}

#[test]
fn camera_effect_perspective_shutter() -> Result<(), Error> {
    use amper_render::CameraEffects;
    let (device, queue) = device_with(Features::TIMESTAMP_QUERY)?;
    let gpu = GpuCx::new(&device, &queue);
    let mut setup = RenderSetup::default();
    setup.profile_passes = true;
    for (id, colour) in [(1, "0.0"), (2, "1.0")] {
        let mut plane = crease();
        for v in &mut plane.meshes[0].primitives[0].vertices {
            v.position[2] = 0.;
        }
        setup.register_model(ModelId(id), plane);
        setup.set_material_module(ModelId(id),MaterialModule{
            label:"depth layers".into(),
            source: format!("@fragment fn layer(v: Fragment) -> @location(0) vec4<f32> {{ return vec4(vec3({colour}),1.0); }}").into(),
            passes:vec![MaterialPass::new(MaterialPhase::Opaque,"mesh_vertex",Some("layer"))],textures:vec![],
        });
    }
    let mut renderer = Renderer::new(&gpu, FORMAT, Preset::High, &setup)?;
    let shot = |r: &mut Renderer, d: f32, x: f32, pan: f32, size| {
        let mut scene = Scene::default();
        for (id, z, s, offset) in [(1, d + 1., 1., 0.), (2, d, 0.045, x)] {
            scene.mesh(
                ModelId(id),
                Affine3A::from_scale_rotation_translation(
                    Vec3::splat(z * s),
                    glam::Quat::IDENTITY,
                    Vec3::new(offset * z, 0., 4. - z),
                ),
                &Look::default(),
            );
        }
        capture_pose::<true, 200>(
            &gpu,
            r,
            &scene,
            SceneOverlays::default(),
            0.,
            size,
            (Vec3::X * pan * d, 1.),
            &PaletteArena::new(0, 0),
        )
    };
    let mut images = Vec::new();
    for d in [4., 40., 100.] {
        renderer.set_camera_effects(CameraEffects {
            shutter_angle: 360.,
            ..Default::default()
        });
        shot(&mut renderer, d, -0.10, 0., [SIDE; 2])?;
        let streak = shot(&mut renderer, d, 0., 0., [SIDE; 2])?;
        let still = shot(&mut renderer, d, 0., 0., [SIDE; 2])?;
        assert!(
            pixel(&streak, 23, 32)[0] > pixel(&still, 23, 32)[0] + 20,
            "clipped shutter at {d}m"
        );
        renderer.set_camera_effects(CameraEffects {
            taa: true,
            ..Default::default()
        });
        for pan in [0., 0., 0.01, 0.03] {
            shot(&mut renderer, d, 0., pan, [SIDE; 2])?;
        }
        let revealed = shot(&mut renderer, d, 0., 0.15, [SIDE; 2])?;
        assert!(pixel(&revealed, 30, 32)[0] < 10, "pan ghost at {d}m");
        images.extend([still, streak, revealed]);
    }
    if let Ok(dir) = std::env::var("AMPER_LENS_CAPTURE") {
        std::fs::write(format!("{dir}/perspective.rgba"), images.concat())?;
    }
    renderer.set_camera_effects(CameraEffects {
        taa: true,
        shutter_angle: 360.,
        ..Default::default()
    });
    let mut times = Vec::new();
    for i in 0..15 {
        shot(
            &mut renderer,
            40.,
            if i % 2 == 0 { 0. } else { 0.08 },
            i as f32 * 0.002,
            [320, 180],
        )?;
        if i >= 3 {
            times.push(
                renderer
                    .read_timings(&gpu)?
                    .into_iter()
                    .find(|(name, _)| *name == "Post")
                    .unwrap()
                    .1,
            );
        }
    }
    print!("Perspective moving foreground, ");
    check_post_budget(&device, &mut times);
    Ok(())
}

/// Mean absolute step between neighbours on the left plane, where the light changes slowly.
fn roughness(image: &[u8], side: u32) -> f64 {
    let at = |x, y| image[((y * side + x) * 4) as usize];
    let (mut sum, mut count) = (0u32, 0u32);
    for y in side / 4..side * 3 / 4 {
        for x in side / 5..side * 7 / 16 {
            sum += u32::from(at(x, y).abs_diff(at(x, y + 1)));
            count += 1;
        }
    }
    f64::from(sum) / f64::from(count)
}

fn smoothed_corner(
    preset: Preset,
    ao: amper_render::Ao,
    smooth: bool,
    side: u32,
) -> Result<Vec<u8>, Error> {
    let (device, queue) = device()?;
    let gpu = GpuCx::new(&device, &queue);
    let (mut setup, scene) = corner();
    setup.post.ao = ao;
    setup.post.smooth_ao = smooth;
    let mut renderer = Renderer::new(&gpu, FORMAT, preset, &setup)?;
    capture_camera::<true>(
        &gpu,
        &mut renderer,
        &scene,
        SceneOverlays::default(),
        0.,
        [side; 2],
        Vec3::ZERO,
    )
}

#[test]
fn smoothing_takes_the_noise_out_of_occlusion_and_keeps_its_depth() -> Result<(), Error> {
    // Large enough for the filter to be small beside the crease, as in a real frame.
    const LARGE: u32 = 256;
    for preset in [Preset::High, Preset::Medium] {
        for ao in [amper_render::Ao::Ssao, amper_render::Ao::Gtao] {
            let raw = smoothed_corner(preset, ao, false, LARGE)?;
            let smooth = smoothed_corner(preset, ao, true, LARGE)?;
            let (before, after) = (roughness(&raw, LARGE), roughness(&smooth, LARGE));
            // The horizon search is nearly free of noise on an open plane. What is left there
            // comes from rounding, far below one 8-bit step.
            assert!(
                after < (0.6 * before).max(0.05),
                "{preset:?}/{ao:?} roughness {before} to {after}"
            );
            let mean = |image: &[u8], columns: std::ops::Range<u32>| {
                let count = f64::from(128 * columns.len() as u32);
                (64..192)
                    .flat_map(|y| columns.clone().map(move |x| (y * LARGE + x) * 4))
                    .map(|at| f64::from(image[at as usize]))
                    .sum::<f64>()
                    / count
            };
            let (wide, wide_smooth) = (mean(&raw, 100..156), mean(&smooth, 100..156));
            assert!(
                (wide - wide_smooth).abs() < 1.5,
                "{preset:?}/{ao:?} around the crease {wide} to {wide_smooth}"
            );
            // The filter rounds the bottom of the dip by a few percent of its depth.
            let clear = smoothed_corner(preset, amper_render::Ao::Off, false, LARGE)?;
            let depth = |image: &[u8]| mean(&clear, 122..126) - mean(image, 122..126);
            assert!(
                depth(&smooth) > 0.94 * depth(&raw),
                "{preset:?}/{ao:?} crease depth {} to {}",
                depth(&raw),
                depth(&smooth)
            );
        }
    }
    Ok(())
}

#[test]
fn smoothed_occlusion_stays_off_a_foreground_plane() -> Result<(), Error> {
    let (device, queue) = device()?;
    let gpu = GpuCx::new(&device, &queue);
    let (mut setup, mut scene) = corner();
    setup.post.smooth_ao = true;
    scene.mesh(
        ModelId(0xff01),
        Affine3A::from_translation(Vec3::new(0.0, 1.0, 1.5))
            * Affine3A::from_scale(Vec3::new(1.0, 1.0, 0.001)),
        &Look::default(),
    );
    for method in [amper_render::Ao::Ssao, amper_render::Ao::Gtao] {
        let mut draw = |ao| {
            setup.post.ao = ao;
            let mut renderer = Renderer::new(&gpu, FORMAT, Preset::High, &setup)?;
            capture(&gpu, &mut renderer, &scene, SceneOverlays::default())
        };
        let off = draw(amper_render::Ao::Off)?;
        let on = draw(method)?;
        let delta = |y| pixel(&off, 30, y)[0].abs_diff(pixel(&on, 30, y)[0]);
        assert!(
            delta(31) <= 1 && delta(33) > 5,
            "{method:?} {} {}",
            delta(31),
            delta(33)
        );
    }
    Ok(())
}

fn smoothed_contact(smooth: bool) -> Result<Vec<u8>, Error> {
    let (device, queue) = device()?;
    let gpu = GpuCx::new(&device, &queue);
    let (mut setup, scene) = corner();
    setup.contacts = Some(amper_render::ContactSettings::for_preset(Preset::High, 0.4));
    setup.post.smooth_ao = smooth;
    let mut renderer = Renderer::new(&gpu, FORMAT, Preset::High, &setup)?;
    capture(&gpu, &mut renderer, &scene, SceneOverlays::default())
}

#[test]
fn smoothing_keeps_the_weight_of_contact_shading() -> Result<(), Error> {
    let (raw, smooth) = (smoothed_contact(false)?, smoothed_contact(true)?);
    assert!(raw != smooth, "the filter did not run");
    let (before, after) = (moments(&raw).0, moments(&smooth).0);
    assert!((before - after).abs() < 1., "{before} became {after}");
    Ok(())
}

/// White above a shallow slope, black below it.
fn slope() -> (RenderSetup, Scene) {
    let id = ModelId(0xff02);
    let mut setup = RenderSetup::default();
    setup.set_clear_color([0., 0., 0., 1.]);
    setup.register_model(id, amper_render::primitives::cuboid());
    setup.set_material_module(
        id,
        MaterialModule {
            label: "slope".into(),
            source:
                "@fragment fn slope(v: Fragment) -> @location(0) vec4<f32> { return vec4(1.0); }"
                    .into(),
            passes: vec![MaterialPass::new(
                MaterialPhase::Opaque,
                "mesh_vertex",
                Some("slope"),
            )],
            textures: vec![],
        },
    );
    let mut scene = Scene::default();
    scene.mesh(
        id,
        Affine3A::from_scale_rotation_translation(
            Vec3::new(6., 4., 0.2),
            glam::Quat::from_rotation_z(0.18),
            Vec3::ZERO,
        ),
        &Look::default(),
    );
    (setup, scene)
}

fn smoothed_slope(preset: Preset, smooth: bool, scale: f32) -> Result<Vec<u8>, Error> {
    let (device, queue) = device()?;
    let gpu = GpuCx::new(&device, &queue);
    let (mut setup, scene) = slope();
    setup.post.smooth_edges = smooth;
    let mut renderer = Renderer::new(&gpu, FORMAT, preset, &setup)?;
    capture_scaled::<false>(
        &gpu,
        &mut renderer,
        &scene,
        SceneOverlays::default(),
        0.,
        [SIDE; 2],
        (Vec3::ZERO, scale),
    )
}

#[test]
fn smoothing_grades_a_slanted_edge_and_leaves_flat_colour_alone() -> Result<(), Error> {
    for preset in [Preset::Medium, Preset::Mobile] {
        let raw = smoothed_slope(preset, false, preset.scale())?;
        let smooth = smoothed_slope(preset, true, preset.scale())?;
        // Height of the edge in each column, from the light the column holds, and how far
        // those heights stray from the straight line through them.
        let stray = |image: &[u8]| {
            let height = |x| -> f64 {
                (0..SIDE)
                    .map(|y| f64::from(pixel(image, x, y)[0]) / 255.)
                    .sum()
            };
            let points: Vec<_> = (10..50).map(|x| (f64::from(x) - 29.5, height(x))).collect();
            let count = points.len() as f64;
            let mean = points.iter().map(|p| p.1).sum::<f64>() / count;
            let rise = points.iter().map(|p| p.0 * (p.1 - mean)).sum::<f64>()
                / points.iter().map(|p| p.0 * p.0).sum::<f64>();
            let error = |p: &(f64, f64)| (p.1 - mean - rise * p.0).powi(2);
            (points.iter().map(error).sum::<f64>() / count).sqrt()
        };
        let (before, after) = (stray(&raw), stray(&smooth));
        assert!(after < 0.65 * before, "{preset:?} {before} to {after}");
        for (x, y) in [(4, 4), (60, 4), (4, 60), (60, 60)] {
            assert_eq!(
                pixel(&raw, x, y),
                pixel(&smooth, x, y),
                "{preset:?} {x} {y}"
            );
        }
    }
    Ok(())
}

fn flat_grey(preset: Preset, grey: f64, dither: bool) -> Result<Vec<u8>, Error> {
    let (device, queue) = device()?;
    let gpu = GpuCx::new(&device, &queue);
    let mut setup = RenderSetup::default();
    setup.set_clear_color([grey, grey, grey, 1.]);
    setup.post.dither = dither;
    let mut renderer = Renderer::new(&gpu, FORMAT, preset, &setup)?;
    capture(
        &gpu,
        &mut renderer,
        &Scene::default(),
        SceneOverlays::default(),
    )
}

#[test]
fn dither_shows_values_between_two_steps_and_keeps_black_and_white() -> Result<(), Error> {
    for step in [40.25, 100.5, 200.75] {
        let (rounded, variance) = moments(&flat_grey(Preset::High, step / 255., false)?);
        assert!((rounded - step).abs() >= 0.2 && variance == 0.);
        let image = flat_grey(Preset::High, step / 255., true)?;
        let (mean, _) = moments(&image);
        assert!((mean - step).abs() < 0.06, "{step} became {mean}");
        assert!(
            image
                .as_chunks::<4>()
                .0
                .iter()
                .all(|p| (f64::from(p[0]) - step).abs() <= 1.5)
        );
    }
    for preset in PRESETS {
        for end in [0., 1.] {
            assert!(flat_grey(preset, end, true)? == flat_grey(preset, end, false)?);
        }
    }
    Ok(())
}

/// A card that faces the camera. Its opacity rises across a slanted line, or stays full.
fn card(
    preset: Preset,
    slanted: bool,
    smooth: bool,
    lobes: amper_assets::Lobes,
) -> Result<Vec<u8>, Error> {
    turned_card(preset, slanted, smooth, lobes, (0., false))
}

fn turned_card(
    preset: Preset,
    slanted: bool,
    smooth: bool,
    lobes: amper_assets::Lobes,
    (turn, sun): (f32, bool),
) -> Result<Vec<u8>, Error> {
    use amper_assets::{
        AlphaMode, Material, Mip, Shading, Texture, TextureRef, TextureUsage, Wrap,
    };
    let (device, queue) = device()?;
    let gpu = GpuCx::new(&device, &queue);
    let id = ModelId(0xff03);
    let corner = |x: f32, y: f32| {
        Vertex::with_tangent(
            Vec3::new(4. * x - 2., 4. * y - 2., 0.),
            Vec3::Z,
            Vec3::X.extend(1.),
            glam::Vec2::new(x, 1. - y),
            [0; 4],
            [0; 4],
        )
    };
    let mut model = amper_render::primitives::model(
        vec![
            corner(0., 0.),
            corner(1., 0.),
            corner(1., 1.),
            corner(0., 1.),
        ],
        vec![0, 1, 2, 0, 2, 3],
    );
    let mut bytes = Vec::new();
    for y in 0..64 {
        for x in 0..64 {
            let rise = (x as f32 - 32. + 0.3 * (y as f32 - 32.)) * 0.25 + 0.5;
            let alpha = if slanted { rise } else { 1. };
            // The cast keeps it between 0 and 255.
            bytes.extend([255, 255, 255, (alpha * 255.) as u8]);
        }
    }
    model.textures.push(Texture {
        name: "card".into(),
        usage: TextureUsage::Color,
        format: amper_assets::TextureFormat::Rgba8Srgb,
        mips: vec![Mip {
            width: 64,
            height: 64,
            bytes,
        }],
    });
    model.materials.push(Material {
        shading: Shading::Pbr,
        base_color: [0.5, 0.5, 0.5, 1.],
        base_color_texture: Some(TextureRef {
            texture: 0,
            uv_set: 0,
            wrap: [Wrap::Clamp; 2],
            min_filter: None,
            mag_filter: None,
        }),
        alpha: if slanted {
            AlphaMode::Mask(0.5)
        } else {
            AlphaMode::Opaque
        },
        double_sided: true,
        metallic: 0.,
        roughness: 0.9,
        lobes,
        ..Default::default()
    });
    model.meshes[0].primitives[0].material = Some(0);
    let mut setup = RenderSetup::default();
    setup.set_clear_color([0., 0., 0., 1.]);
    setup.smooth_cutouts = smooth;
    setup.register_model(id, model);
    let mut scene = Scene::default();
    scene.mesh(id, Affine3A::from_rotation_y(turn), &Look::default());
    if sun {
        scene.set_frame_inputs(amper_render::FrameInputs {
            lighting: Some(amper_render::LightingFrame {
                sun: amper_render::DirectionalLight {
                    direction: Vec3::new(0.9, 0.2, 0.4).normalize(),
                    color: Vec3::splat(0.6),
                },
                ..Default::default()
            }),
            ..Default::default()
        });
    }
    let mut renderer = Renderer::new(&gpu, FORMAT, preset, &setup)?;
    capture(&gpu, &mut renderer, &scene, SceneOverlays::default())
}

#[test]
fn smooth_cutouts_grade_the_edge_on_high_and_change_nothing_else() -> Result<(), Error> {
    let plain = amper_assets::Lobes::default();
    // Pixels along the middle rows that are neither the card nor what is behind it.
    let between = |image: &[u8]| {
        let full = (0..SIDE).map(|x| pixel(image, x, 32)[1]).max().unwrap();
        assert!(full > 40, "the card is lit: {full}");
        (20..44)
            .flat_map(|y| (24..40).map(move |x| (x, y)))
            .filter(|(x, y)| {
                let v = u32::from(pixel(image, *x, *y)[1]) * 100 / u32::from(full);
                (12..88).contains(&v)
            })
            .count()
    };
    let hard = card(Preset::High, true, false, plain)?;
    let soft = card(Preset::High, true, true, plain)?;
    let (before, after) = (between(&hard), between(&soft));
    assert!(before <= 2 && after >= 12, "{before} to {after}");
    // The edge stays where it was.
    let light = |image: &[u8]| -> f64 { image.iter().map(|v| f64::from(*v)).sum() };
    let moved = light(&soft) / light(&hard);
    assert!((moved - 1.).abs() < 0.01, "{moved}");
    for (preset, slanted) in [
        (Preset::High, false),
        (Preset::Medium, true),
        (Preset::Mobile, true),
    ] {
        assert!(
            card(preset, slanted, true, plain)? == card(preset, slanted, false, plain)?,
            "{preset:?} {slanted}"
        );
    }
    Ok(())
}

/// Pixels on the border of a tilted card that are neither the card nor what is behind it.
fn blended_edge(preset: Preset, mobile_msaa: bool) -> Result<usize, Error> {
    let (device, queue) = device()?;
    let gpu = GpuCx::new(&device, &queue);
    let id = ModelId(0xff04);
    let corner = |x: f32, y: f32| {
        Vertex::with_tangent(
            Vec3::new(x, y, 0.),
            Vec3::Z,
            Vec3::X.extend(1.),
            glam::Vec2::ZERO,
            [0; 4],
            [0; 4],
        )
    };
    let mut model = amper_render::primitives::model(
        vec![
            corner(-0.5, -0.5),
            corner(0.5, -0.5),
            corner(0.5, 0.5),
            corner(-0.5, 0.5),
        ],
        vec![0, 1, 2, 0, 2, 3],
    );
    model.materials.push(amper_assets::Material {
        shading: amper_assets::Shading::Pbr,
        base_color: [0.8, 0.8, 0.8, 1.],
        double_sided: true,
        metallic: 0.,
        roughness: 0.9,
        ..Default::default()
    });
    model.meshes[0].primitives[0].material = Some(0);
    let mut setup = RenderSetup::default();
    setup.set_clear_color([0., 0., 0., 1.]);
    setup.mobile_msaa = mobile_msaa;
    setup.register_model(id, model);
    let mut scene = Scene::default();
    scene.mesh(id, Affine3A::from_rotation_z(0.3), &Look::default());
    let mut renderer = Renderer::new(&gpu, FORMAT, preset, &setup)?;
    // Scaling a smaller scene up would blend its edges too.
    renderer.set_main_view_scale(Some(1.));
    let image = capture(&gpu, &mut renderer, &scene, SceneOverlays::default())?;
    let value = |i: usize| u32::from(image[i * 4 + 1]);
    let count = image.len() / 4;
    let full = (0..count).map(value).max().unwrap();
    assert!(full > 40, "the card is lit: {full}");
    Ok((0..count)
        .filter(|&i| (15..85).contains(&(value(i) * 100 / full)))
        .count())
}

#[test]
fn mobile_blends_its_edges_only_when_the_game_asks_for_four_samples() -> Result<(), Error> {
    let (before, after) = (
        blended_edge(Preset::Mobile, false)?,
        blended_edge(Preset::Mobile, true)?,
    );
    assert!(before == 0 && after >= 12, "{before} to {after}");
    for preset in [Preset::Medium, Preset::High] {
        assert_eq!(blended_edge(preset, false)?, blended_edge(preset, true)?);
    }
    Ok(())
}

/// The size limit of Mobile is for one sample. With four, the size the settings ask for counts.
#[test]
fn mobile_with_four_samples_draws_as_large_as_the_settings_ask() -> Result<(), Error> {
    let (device, queue) = device()?;
    let gpu = GpuCx::new(&device, &queue);
    let (mut setup, scene) = corner();
    // It builds up over several pictures.
    setup.post.ao = amper_render::Ao::Off;
    setup.post.ssao = None;
    for (preset, mobile_msaa, limit) in [
        (Preset::Mobile, false, 0.7),
        (Preset::Mobile, true, 1.0),
        (Preset::Medium, true, 0.85),
    ] {
        setup.mobile_msaa = mobile_msaa;
        let mut renderer = Renderer::new(&gpu, FORMAT, preset, &setup)?;
        let mut draw = |asked: f32, exact: Option<f32>| {
            renderer.set_main_view_scale(exact);
            let overlays = SceneOverlays::default();
            let view = (Vec3::ZERO, asked);
            capture_scaled::<false>(&gpu, &mut renderer, &scene, overlays, 0., [SIDE; 2], view)
        };
        for asked in [0.6, 0.7, 0.85, 1.0_f32] {
            let expected = draw(1.0, Some(if asked < limit { asked } else { limit }))?;
            let drawn = draw(asked, None)?;
            assert!(drawn == expected, "{preset:?} {mobile_msaa} at {asked}");
        }
        assert!(
            draw(1.0, Some(0.6))? != draw(1.0, Some(limit))?,
            "size shows"
        );
    }
    Ok(())
}

/// What reads the scene depth sees the same distances with one sample and with four.
#[test]
fn mobile_with_four_samples_reads_the_depth_it_reads_with_one() -> Result<(), Error> {
    let (device, queue) = device()?;
    let gpu = GpuCx::new(&device, &queue);
    let sky = amper_render::sky::Sky::default().load(|_| unreachable!())?;
    let reader = ModelId(0xff05);
    let draw = |name: &str, mobile_msaa: bool| {
        let (mut setup, mut scene) = corner();
        setup.post.ao = amper_render::Ao::Off;
        setup.post.ssao = None;
        setup.mobile_msaa = mobile_msaa;
        setup.volumetric_fog = false;
        setup.fog = Some(Default::default());
        setup.register_model(reader, crease());
        // As much of it shows as there is room behind it, as a soft edge does.
        let near = "@fragment fn near(v: Fragment) -> @location(0) vec4<f32> {
            let behind = reconstruct_world(v.clip.xy, load_scene_depth(vec2<i32>(v.clip.xy)));
            return vec4(0., 0., 1., 1.) * saturate(distance(behind, v.world) * 0.5);
        }";
        setup.set_material_module(
            reader,
            MaterialModule {
                label: "near".into(),
                source: near.into(),
                passes: vec![MaterialPass::new(
                    MaterialPhase::Transparent,
                    "mesh_vertex",
                    Some("near"),
                )],
                textures: vec![],
            },
        );
        if name == "reflections" {
            let reflections = amper_render::Reflections {
                screen_space: true,
                ..Default::default()
            };
            setup.stock_material = reflections.stock_material(&device);
            setup.reflections = Some(reflections);
        }
        let mut renderer = Renderer::new(&gpu, FORMAT, Preset::Mobile, &setup)?;
        renderer.set_main_view_scale(Some(1.));
        if !matches!(name, "fog" | "reflections") {
            scene.skip_fog();
        }
        match name {
            "fog" => scene.set_fog_medium(0.12, [0., 0., 1.]),
            "reader" => scene.mesh(
                reader,
                Affine3A::from_translation(Vec3::Z),
                &Look::default(),
            ),
            "reflections" => {
                // Smaller, so that the sky shows round it.
                scene.clear();
                let half = Affine3A::from_scale(Vec3::splat(0.5));
                scene.mesh(ModelId(0xff01), half, &Look::default());
                scene.set_sky(&sky);
                scene.set_fog_medium(0.12, [0., 0., 1.]);
            }
            "lens" => renderer.set_camera_effects(amper_render::CameraEffects {
                dof: Some(amper_render::DepthOfField {
                    focus_distance: 3.6,
                    focal_length_mm: 150.,
                    aperture_f_number: 0.7,
                    ..Default::default()
                }),
                ..Default::default()
            }),
            _ => {}
        }
        capture_camera::<true>(
            &gpu,
            &mut renderer,
            &scene,
            SceneOverlays::default(),
            0.,
            [SIDE; 2],
            Vec3::ZERO,
        )
    };
    let bare = draw("bare", false)?;
    let mut wrong = Vec::new();
    for name in ["fog", "reader", "reflections", "lens"] {
        let (one, four) = (draw(name, false)?, draw(name, true)?);
        assert!(one != bare, "{name} changes the picture");
        // Edges may differ: they are what the samples are for.
        let apart = (0..SIDE * SIDE)
            .map(|i| {
                (
                    pixel(&one, i % SIDE, i / SIDE),
                    pixel(&four, i % SIDE, i / SIDE),
                )
            })
            .filter(|(a, b)| a.iter().zip(b).any(|(a, b)| a.abs_diff(*b) > 4))
            .count();
        wrong.extend((apart >= 200).then_some((name, apart)));
    }
    assert!(wrong.is_empty(), "pixels that differ: {wrong:?}");
    Ok(())
}

fn woven(threads: f32) -> amper_assets::Lobes {
    amper_assets::Lobes {
        weave: 1.,
        weave_threads: threads,
        ..Default::default()
    }
}

#[test]
fn a_weave_shows_near_and_fades_before_its_threads_are_too_small() -> Result<(), Error> {
    // Mean and spread of the green channel over the middle of the card.
    let middle = |image: &[u8]| {
        let values: Vec<f64> = (24..40)
            .flat_map(|y| (24..40).map(move |x| (x, y)))
            .map(|(x, y)| f64::from(pixel(image, x, y)[1]))
            .collect();
        let mean = values.iter().sum::<f64>() / values.len() as f64;
        let spread = values.iter().map(|v| (v - mean).powi(2)).sum::<f64>() / values.len() as f64;
        (mean, spread.sqrt())
    };
    for preset in [Preset::High, Preset::Medium] {
        let (flat, still) = middle(&card(preset, false, false, Default::default())?);
        let (_, near) = middle(&card(preset, false, false, woven(4.))?);
        let (far, calm) = middle(&card(preset, false, false, woven(400.))?);
        assert!(near > still + 3., "{preset:?} {still} to {near}");
        assert!(calm < still + 0.5, "{preset:?} {still} to {calm}");
        assert!((far / flat - 1.).abs() < 0.12, "{preset:?} {flat} to {far}");
    }
    assert!(
        card(Preset::Mobile, false, false, woven(4.))?
            == card(Preset::Mobile, false, false, Default::default())?
    );
    let sheen = amper_assets::Lobes {
        sheen: 1.,
        ..Default::default()
    };
    // Fibres light up where the cloth turns away from the camera.
    let gain = |at| -> Result<f64, Error> {
        let (flat, _) = middle(&turned_card(
            Preset::High,
            false,
            false,
            Default::default(),
            at,
        )?);
        let (lit, _) = middle(&turned_card(Preset::High, false, false, sheen, at)?);
        Ok(lit - flat)
    };
    let gains = [gain((0., false))?, gain((1.1, false))?, gain((1.1, true))?];
    let [front, side, sunny] = gains;
    assert!(side > front + 2. && sunny > side + 2., "{gains:?}");
    Ok(())
}

/// A ball, or a flat face whose map lets the sun in further towards +X.
fn drawn(
    preset: Preset,
    style: Option<amper_render::Stylised>,
    flat: bool,
    sun: Vec3,
) -> Result<Vec<u8>, Error> {
    drawn_as(preset, style, flat, sun, Drawn::Once)
}

#[derive(Clone, Copy, PartialEq)]
enum Drawn {
    Once,
    /// With a smaller copy in front.
    Twice,
    /// A few pixels wide.
    Thin,
    /// Skinned to a joint that rests, beside a second one in this pose.
    Skinned(Mat4),
}

fn drawn_as(
    preset: Preset,
    style: Option<amper_render::Stylised>,
    flat: bool,
    sun: Vec3,
    how: Drawn,
) -> Result<Vec<u8>, Error> {
    use amper_assets::{Material, Mip, Shading, Texture, TextureRef, TextureUsage, Wrap};
    use amper_client_core::RigId;
    use amper_render::Lod;
    let (device, queue) = device()?;
    let gpu = GpuCx::new(&device, &queue);
    let id = ModelId(0xff04);
    let mut model = if flat {
        let corner = |x: f32, y: f32| {
            Vertex::with_tangent(
                Vec3::new(2. * x - 1., 2. * y - 1., 0.),
                Vec3::Z,
                Vec3::X.extend(1.),
                glam::Vec2::new(x, 1. - y),
                [0; 4],
                [0; 4],
            )
        };
        amper_render::primitives::model(
            vec![
                corner(0., 0.),
                corner(1., 0.),
                corner(1., 1.),
                corner(0., 1.),
            ],
            vec![0, 1, 2, 0, 2, 3],
        )
    } else {
        amper_render::primitives::sphere_radius(0.8, 64, 32)
    };
    model.textures.push(Texture {
        name: "map".into(),
        usage: TextureUsage::Data,
        format: amper_assets::TextureFormat::Rgba8,
        mips: vec![Mip {
            width: 256,
            height: 1,
            bytes: (0..=255).flat_map(|x| [x, 0, 0, 255]).collect(),
        }],
    });
    model.materials.push(Material {
        name: "skin".into(),
        shading: Shading::Pbr,
        base_color: [0.5, 0.5, 0.5, 1.],
        metallic: 0.,
        roughness: 0.8,
        occlusion_texture: flat.then_some(TextureRef {
            texture: 0,
            uv_set: 0,
            wrap: [Wrap::Clamp; 2],
            min_filter: None,
            mag_filter: None,
        }),
        ..Default::default()
    });
    if let Drawn::Skinned(_) = how {
        model.meshes[0].skinned = true;
        for vertex in &mut model.meshes[0].primitives[0].vertices {
            vertex.weights = [255, 0, 0, 0];
        }
    }
    model.meshes[0].primitives[0].material = Some(0);
    let mut setup = RenderSetup::default();
    setup.set_clear_color([0., 0., 0., 1.]);
    setup.register_model(id, model);
    if let Some(style) = style {
        // The name picks the material's own settings over the ones of the model.
        setup.set_stylised(id, Default::default());
        setup.set_stylised_material(id, "skin", style);
    }
    let mut scene = Scene::default();
    let down = if flat { 0. } else { -0.8 };
    let size = Vec3::splat(if how == Drawn::Thin { 0.12 } else { 1. });
    if let Drawn::Skinned(_) = how {
        scene.skinned(id, Lod::Lod0, RigId(0), &Look::default());
    } else {
        scene.mesh(
            id,
            Affine3A::from_translation(Vec3::new(0., down, 0.)) * Affine3A::from_scale(size),
            &Look::default(),
        );
    }
    if how == Drawn::Twice {
        let half = Affine3A::from_scale(Vec3::splat(0.4));
        scene.mesh(
            id,
            Affine3A::from_translation(Vec3::new(0., 0.4 * down, 0.7)) * half,
            &Look::default(),
        );
    }
    scene.set_frame_inputs(amper_render::FrameInputs {
        lighting: Some(amper_render::LightingFrame {
            sun: amper_render::DirectionalLight {
                direction: sun.normalize(),
                color: Vec3::ONE,
            },
            ..Default::default()
        }),
        ..Default::default()
    });
    let mut renderer = Renderer::new(&gpu, FORMAT, preset, &setup)?;
    let mut poses = PaletteArena::new(1, 2);
    if let Drawn::Skinned(head) = how {
        poses.write_rig(RigId(0)).unwrap()[1] = head;
    }
    capture_pose::<false, 10>(
        &gpu,
        &mut renderer,
        &scene,
        SceneOverlays::default(),
        0.,
        [SIDE; 2],
        (Vec3::ZERO, 1.),
        &poses,
    )
}

#[test]
fn a_stylised_model_has_one_step_into_its_painted_shadow() -> Result<(), Error> {
    let style = amper_render::Stylised {
        shadow: [0.8, 0.3, 0.3],
        ..Default::default()
    };
    for preset in PRESETS {
        let image = drawn(preset, Some(style), false, Vec3::new(1., 0.1, 0.2))?;
        let (light, dark) = (pixel(&image, 48, 32), pixel(&image, 16, 32));
        assert_eq!(light[0], light[1], "{preset:?} neutral light {light:?}");
        assert!(dark[0] > dark[1] + 20, "{preset:?} painted shadow {dark:?}");
        // Only a narrow edge lies between the two flat tones.
        let between = (16..48)
            .filter(|x| {
                let green = pixel(&image, *x, 32)[1];
                green > dark[1] + 4 && green + 4 < light[1]
            })
            .count();
        assert!(between <= 4, "{preset:?} {between} pixels of edge");
    }
    Ok(())
}

#[test]
fn a_face_map_follows_the_sun_and_mirrors_with_it() -> Result<(), Error> {
    let style = amper_render::Stylised {
        face: Some(amper_render::FaceShadow {
            right: Vec3::X,
            ..Default::default()
        }),
        ..Default::default()
    };
    // Lit pixels along the middle row.
    let row = |x: f32, z: f32| -> Result<Vec<bool>, Error> {
        let image = drawn(Preset::High, Some(style), true, Vec3::new(x, 0.2, z))?;
        let brightest = (0..SIDE).map(|x| pixel(&image, x, 32)[1]).max().unwrap();
        Ok((8..56)
            .map(|x| pixel(&image, x, 32)[1] + 20 > brightest)
            .collect())
    };
    let count = |row: &[bool]| row.iter().filter(|lit| **lit).count();
    let right = row(1., 0.3)?;
    let left = row(-1., 0.3)?;
    assert!(right[40] && !right[4] && left[4] && !left[40]);
    let moved = (0..48).filter(|x| right[*x] != left[47 - x]).count();
    assert!(moved <= 2, "{moved} pixels are not mirrored");
    // The light closes in evenly as the sun goes round, without a jump at the centre.
    let front = count(&row(0.01, 1.)?);
    assert!(front.abs_diff(count(&row(-0.01, 1.)?)) <= 1);
    assert!(front > count(&row(1., 1.)?));
    assert!(count(&row(1., 1.)?) > count(&right));
    assert!(count(&right) > count(&row(1., -1.)?));
    Ok(())
}

#[test]
fn a_rim_fades_out_on_a_thin_form() -> Result<(), Error> {
    let render = |preset, rim_pixels, how| {
        let style = amper_render::Stylised {
            rim: [2.; 3],
            rim_pixels,
            ..Default::default()
        };
        drawn_as(preset, Some(style), false, Vec3::new(1., 0.2, 0.3), how)
    };
    for preset in PRESETS {
        let lit = |how| -> Result<usize, Error> {
            let (bare, rimmed) = (render(preset, 0., how)?, render(preset, 1., how)?);
            let brighter = |i: &usize| rimmed[*i] > bare[*i].saturating_add(48);
            Ok((0..bare.len()).filter(brighter).count())
        };
        assert!(lit(Drawn::Once)? > 20, "{preset:?}");
        assert_eq!(lit(Drawn::Thin)?, 0, "{preset:?}");
    }
    Ok(())
}

#[test]
fn a_face_map_follows_the_head_joint() -> Result<(), Error> {
    let style = amper_render::Stylised {
        face: Some(amper_render::FaceShadow {
            right: Vec3::X,
            joint: Some(1),
            ..Default::default()
        }),
        ..Default::default()
    };
    // The face itself stays. Turning the head's axes is the same as turning the sun back.
    let sun = Vec3::new(1., 0.2, 0.3);
    let shot = |turn: f32, sun: Vec3| {
        let head = Drawn::Skinned(Mat4::from_rotation_y(turn));
        drawn_as(Preset::High, Some(style), true, sun, head)
    };
    let still = shot(0., sun)?;
    let turned = shot(1.2, sun)?;
    let instead = shot(0., glam::Quat::from_rotation_y(-1.2) * sun)?;
    let apart = |a: &[u8], b: &[u8]| {
        (0..SIDE)
            .filter(|x| pixel(a, *x, 32)[1].abs_diff(pixel(b, *x, 32)[1]) > 12)
            .count()
    };
    assert!(apart(&still, &turned) > 4);
    assert!(apart(&turned, &instead) <= 1);
    Ok(())
}

#[test]
fn unlit_materials_ignore_the_sun_and_other_models_stay_as_they_are() -> Result<(), Error> {
    let unlit = amper_render::Stylised {
        unlit: true,
        rim_pixels: 3.,
        ..Default::default()
    };
    let from = |sun| drawn(Preset::High, Some(unlit), false, sun);
    assert!(from(Vec3::X)? == from(Vec3::new(-1., 0.2, 1.))?);
    let rim = |pixels| {
        let style = amper_render::Stylised {
            rim_pixels: pixels,
            rim: [1.; 3],
            ..Default::default()
        };
        drawn(Preset::High, Some(style), false, Vec3::new(1., 0.1, 0.5))
    };
    let (bare, lined) = (rim(0.)?, rim(2.)?);
    let gain: Vec<_> = (32..SIDE)
        .map(|x| pixel(&lined, x, 32)[1] - pixel(&bare, x, 32)[1])
        .collect();
    let most = *gain.iter().max().unwrap();
    assert!(most > 40);
    let brighter = gain.iter().filter(|g| **g > most / 2).count();
    assert!((1..=3).contains(&brighter), "a rim of {brighter} pixels");
    assert_eq!(pixel(&lined, 48, 32), pixel(&bare, 48, 32));
    Ok(())
}

#[test]
fn ink_lies_where_forms_overlap_and_not_round_the_figure() -> Result<(), Error> {
    let render = |preset, ink_pixels| {
        let style = amper_render::Stylised {
            ink: [0.; 3],
            ink_pixels,
            ..Default::default()
        };
        drawn_as(
            preset,
            Some(style),
            false,
            Vec3::new(0.1, 0.2, 1.),
            Drawn::Twice,
        )
    };
    for preset in PRESETS {
        let (bare, inked) = (render(preset, 0.)?, render(preset, 1.5)?);
        let dark: Vec<u32> = (0..SIDE)
            .filter(|x| pixel(&inked, *x, 32)[1] + 30 < pixel(&bare, *x, 32)[1])
            .collect();
        // One line on each side of the ball in front, and none at the edge of the one behind.
        let left = dark.iter().filter(|x| (12..24).contains(*x)).count();
        let right = dark.iter().filter(|x| (40..52).contains(*x)).count();
        assert!(
            (1..=4).contains(&left) && (1..=4).contains(&right) && left + right == dark.len(),
            "{preset:?} {dark:?}"
        );
    }
    Ok(())
}

/// Bless with `AMPER_BLESS=1` after looking at the change.
#[test]
fn look_switches_match_their_golden_pictures() -> Result<(), Error> {
    let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/golden/look");
    for (name, image) in [
        (
            "smooth-ssao",
            smoothed_corner(Preset::High, amper_render::Ao::Ssao, true, SIDE)?,
        ),
        (
            "smooth-gtao",
            smoothed_corner(Preset::High, amper_render::Ao::Gtao, true, SIDE)?,
        ),
        ("smooth-contact", smoothed_contact(true)?),
        ("smooth-edges", smoothed_slope(Preset::Medium, true, 0.85)?),
        ("dither", flat_grey(Preset::High, 100.5 / 255., true)?),
        (
            "smooth-cutouts",
            card(Preset::High, true, true, Default::default())?,
        ),
        ("weave", card(Preset::High, false, false, woven(6.))?),
        (
            "stylised",
            drawn(
                Preset::High,
                Some(amper_render::Stylised {
                    rim_pixels: 1.5,
                    band_width: 0.1,
                    ..Default::default()
                }),
                false,
                Vec3::new(1., 0.6, 0.6),
            )?,
        ),
        (
            "stylised-ink",
            drawn_as(
                Preset::High,
                Some(amper_render::Stylised {
                    ink_pixels: 1.5,
                    ..Default::default()
                }),
                false,
                Vec3::new(1., 0.6, 0.6),
                Drawn::Twice,
            )?,
        ),
    ] {
        let file = path.join(format!("{name}.rgba"));
        if std::env::var_os("AMPER_BLESS").is_some() {
            std::fs::create_dir_all(&path)?;
            std::fs::write(&file, &image)?;
        }
        let golden = std::fs::read(&file)?;
        assert_eq!(golden.len(), image.len(), "{name}");
        let off = golden
            .iter()
            .zip(&image)
            .filter(|(a, b)| a.abs_diff(**b) > 3)
            .count();
        assert!(off * 100 <= image.len(), "{name}: {off} channels differ");
    }
    Ok(())
}

#[test]
fn ink_respects_the_material_cutoff() -> Result<(), Error> {
    use amper_render::{Stylised, primitives};
    let (device, queue) = device()?;
    let gpu = GpuCx::new(&device, &queue);
    let mut setup = RenderSetup::default();
    setup.set_clear_color([1.; 4]);
    let behind = ModelId(1);
    let front = ModelId(2);
    let mut card = primitives::quad();
    card.materials.push(amper_assets::Material {
        alpha: amper_assets::AlphaMode::Mask(0.5),
        base_color: [1., 1., 1., 0.],
        ..Default::default()
    });
    card.meshes[0].primitives[0].material = Some(0);
    setup.register_model(behind, card);
    setup.set_stylised(
        behind,
        Stylised {
            ink_pixels: 1.5,
            ink: [0.; 3],
            ..Default::default()
        },
    );
    setup.register_model(front, primitives::quad());
    let mut scene = Scene::default();
    scene.mesh(
        front,
        Affine3A::from_translation(Vec3::Z * 0.1),
        &Look::default(),
    );
    let mut renderer = Renderer::new(&gpu, FORMAT, Preset::High, &setup)?;
    let bare = capture(&gpu, &mut renderer, &scene, SceneOverlays::default())?;
    // A fully cut out card provides no surface for ink around the square in front.
    scene.mesh(
        behind,
        Affine3A::from_scale(Vec3::splat(2.)),
        &Look::default(),
    );
    let masked = capture(&gpu, &mut renderer, &scene, SceneOverlays::default())?;
    let changed = masked.iter().zip(&bare).filter(|(a, b)| a != b).count();
    assert_eq!(changed, 0);
    Ok(())
}

#[test]
fn bloom_clears_on_an_empty_frame_after_resize() -> Result<(), Error> {
    let (device, queue) = device()?;
    let gpu = GpuCx::new(&device, &queue);
    let mut setup = RenderSetup::default();
    setup.set_clear_color([0., 0., 0., 1.]);
    setup.post.bloom = Some(amper_render::BloomSettings {
        intensity: 1.,
        iterations: 8,
        ..Default::default()
    });
    let mut bright = Scene::default();
    bright.set_background([8., 0., 4.]);
    let dark = Scene::default();
    for preset in [Preset::High, Preset::Medium] {
        let mut renderer = Renderer::new(&gpu, FORMAT, preset, &setup)?;
        for size in [[SIDE; 2], [2 * SIDE, 33], [SIDE, 1], [SIDE; 2]] {
            let mut draw = |scene| {
                capture_size(
                    &gpu,
                    &mut renderer,
                    scene,
                    SceneOverlays::default(),
                    0.,
                    size,
                )
            };
            let empty = draw(&dark)?;
            assert_eq!(empty.len(), (size[0] * size[1] * 4) as usize);
            assert!(
                empty
                    .as_chunks::<4>()
                    .0
                    .iter()
                    .all(|p| *p == [0, 0, 0, 255])
            );
            assert!(draw(&bright)?[0] > 0);
            assert!(draw(&dark)? == empty);
            assert!(draw(&bright)?[0] > 0);
        }
    }
    Ok(())
}
