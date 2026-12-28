#![cfg(target_os = "linux")]

use amper_assets::{Assets, Bounds, Indices, Mesh, Model, Primitive, Vertex};
use amper_client_core::{Error, PaletteArena};
use amper_render::{
    FrameGpu, FrameInputs, GpuCx, Lighting, Look, MaterialModule, MaterialPass, MaterialPhase,
    ModelId, Preset, RenderSetup, Renderer, Scene, SceneOverlays, ShadowFrame, ShadowSettings,
    wgpu::*,
};
use glam::{Affine3A, Mat4, Vec3, camera::rh};
use pollster::block_on;

const SIDE: u32 = 256;
const FORMAT: TextureFormat = TextureFormat::Rgba8Unorm;
const VIEW: f32 = 0.8;
/// The camera looks straight down from here, so the floor is 20 m from the eye.
const EYE: Vec3 = Vec3::new(0.0, 20.0, 0.0);
const GROUND: ModelId = ModelId(0xff50);
const SLAB: ModelId = ModelId(0xff51);

fn device(limits: Limits) -> Result<(Device, Queue), Error> {
    let mut descriptor = InstanceDescriptor::new_without_display_handle_from_env();
    descriptor.backends = Backends::VULKAN;
    let instance = Instance::new(descriptor);
    let adapter = block_on(instance.request_adapter(&RequestAdapterOptions {
        force_fallback_adapter: true,
        ..Default::default()
    }))?;
    Ok(block_on(adapter.request_device(&DeviceDescriptor {
        required_limits: limits,
        ..Default::default()
    }))?)
}

fn plane(half: f32, y: f32) -> Mesh {
    let vertices = [
        [-half, y, -half],
        [half, y, -half],
        [half, y, half],
        [-half, y, half],
    ]
    .into_iter()
    .map(|position| Vertex {
        position,
        normal: [0, 32767],
        tangent: [32766, 0],
        uv: [0; 2],
        joints: [0; 4],
        weights: [255, 0, 0, 0],
    })
    .collect();
    Mesh {
        name: format!("plane {y}"),
        lod: 0,
        transform: Mat4::IDENTITY,
        skinned: false,
        primitives: vec![Primitive {
            material: None,
            bounds: Bounds {
                min: Vec3::new(-half, y, -half),
                max: Vec3::new(half, y, half),
            },
            vertices,
            indices: Indices::U16(vec![0, 1, 2, 0, 2, 3]),
            uv_scale: [1.0; 2],
            uv_offset: [0.0; 2],
            uv1: None,
            colors: vec![],
        }],
    }
}

/// A floor that shows its shadow term and a slab half a metre above it that only casts.
fn setup() -> (RenderSetup, Scene) {
    let mut probe = MaterialPass::new(MaterialPhase::Opaque, "mesh_vertex", Some("probe"));
    probe.cull = None;
    let mut shadow = MaterialPass::new(MaterialPhase::Shadow, "shadow_vertex", None);
    shadow.cull = None;
    let mut setup = RenderSetup::default();
    setup.post.ssao = None;
    setup.set_lighting(&Lighting {
        sun_direction: Vec3::new(0.2, -1.0, 0.0).normalize(),
        ..Lighting::default()
    });
    setup.register_model(
        GROUND,
        Model {
            meshes: vec![plane(4.0, 0.0)],
            ..Default::default()
        },
    );
    setup.set_material_module(
        GROUND,
        MaterialModule {
            label: "shadow settings ground".into(),
            source: r#"
                @fragment fn probe(v: Fragment) -> @location(0) vec4<f32> {
                    return vec4(vec3(shadow_visibility(v.world)), 1.0);
                }
            "#
            .into(),
            passes: vec![shadow.clone(), probe],
            textures: vec![],
        },
    );
    setup.register_model(
        SLAB,
        Model {
            meshes: vec![plane(0.5, 0.5)],
            ..Default::default()
        },
    );
    setup.set_material_module(
        SLAB,
        MaterialModule {
            label: "shadow settings caster".into(),
            source: "".into(),
            passes: vec![shadow],
            textures: vec![],
        },
    );
    let mut scene = Scene::default();
    scene.mesh(GROUND, Affine3A::IDENTITY, &Look::default());
    scene.mesh(SLAB, Affine3A::IDENTITY, &Look::default());
    (setup, scene)
}

fn view() -> Mat4 {
    rh::view::look_at_mat4(EYE, Vec3::ZERO, Vec3::Z)
}

/// One to 21 m deep, so the floor lies in the far cascade of a two-cascade fit.
fn projection() -> Mat4 {
    rh::proj::directx::orthographic(-VIEW, VIEW, -VIEW, VIEW, 1.0, 21.0)
}

fn capture(
    gpu: &GpuCx<'_>,
    renderer: &mut Renderer,
    scene: &Scene,
    view: Mat4,
    eye: Vec3,
) -> Result<Vec<u8>, Error> {
    let view_projection = projection() * view;
    let size = Extent3d {
        width: SIDE,
        height: SIDE,
        depth_or_array_layers: 1,
    };
    let image = gpu.device.create_texture(&TextureDescriptor {
        label: Some("shadow settings readback"),
        size,
        mip_level_count: 1,
        sample_count: 1,
        dimension: TextureDimension::D2,
        format: FORMAT,
        usage: TextureUsages::RENDER_ATTACHMENT | TextureUsages::COPY_SRC,
        view_formats: &[],
    });
    let buffer = gpu.device.create_buffer(&BufferDescriptor {
        label: Some("shadow settings readback"),
        size: (SIDE * SIDE * 4).into(),
        usage: BufferUsages::MAP_READ | BufferUsages::COPY_DST,
        mapped_at_creation: false,
    });
    let mut encoder = gpu
        .device
        .create_command_encoder(&CommandEncoderDescriptor::default());
    renderer.encode(
        gpu,
        &mut encoder,
        &image.create_view(&TextureViewDescriptor::default()),
        &FrameGpu {
            time: Default::default(),
            size: [SIDE; 2],
            scene,
            palettes: &PaletteArena::new(0, 0),
            view_projection,
            view: Some(view),
            eye: Some(eye),
            render_scale: 1.0,
        },
        &Assets::default(),
        SceneOverlays::default(),
    )?;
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
        timeout: None,
    })?;
    rx.recv()??;
    Ok(slice.get_mapped_range()?.to_vec())
}

/// Averages brightness over pixels whose world position falls in the given box.
fn average(image: &[u8], view_projection: Mat4, x: [f32; 2], z: [f32; 2]) -> f32 {
    let inverse = view_projection.inverse();
    let (mut sum, mut count) = (0.0, 0);
    for py in 0..SIDE {
        for px in 0..SIDE {
            let ndc = Vec3::new(
                (px as f32 + 0.5) / SIDE as f32 * 2.0 - 1.0,
                1.0 - (py as f32 + 0.5) / SIDE as f32 * 2.0,
                0.5,
            );
            let world = inverse.project_point3(ndc);
            if (x[0]..=x[1]).contains(&world.x) && (z[0]..=z[1]).contains(&world.z) {
                let i = ((py * SIDE + px) * 4) as usize;
                sum += f32::from(image[i]);
                count += 1;
            }
        }
    }
    sum / count as f32
}

/// Brightness of the floor under the slab: 255 unshadowed, about 51 in full shadow.
fn under_slab(gpu: &GpuCx<'_>, renderer: &mut Renderer, scene: &Scene) -> Result<f32, Error> {
    let image = capture(gpu, renderer, scene, view(), EYE)?;
    Ok(average(
        &image,
        projection() * view(),
        [-0.1, 0.3],
        [-0.2, 0.2],
    ))
}

#[test]
fn game_shadow_distance_moves_the_fade() -> Result<(), Error> {
    let (device, queue) = device(Limits::downlevel_defaults())?;
    let gpu = GpuCx::new(&device, &queue);
    let (mut setup, scene) = setup();
    let mut measure = |distance: Option<f32>| -> Result<(f32, ShadowSettings), Error> {
        if let Some(distance) = distance {
            setup.set_shadow_settings(
                Preset::High,
                ShadowSettings {
                    distance,
                    ..ShadowSettings::for_preset(Preset::High)
                },
            );
        }
        let mut renderer = Renderer::new(&gpu, FORMAT, Preset::High, &setup)?;
        Ok((
            under_slab(&gpu, &mut renderer, &scene)?,
            renderer.shadow_settings(),
        ))
    };

    // The floor is 20 m from the eye. The preset's 38 m fades from 30.4 m, so it is in full
    // shadow. At 22 m the fade starts at 17.6 m and is about half done; at 20.5 m it is
    // nearly complete.
    let (preset, settings) = measure(None)?;
    assert_eq!(settings.distance, 38.0);
    let (half, settings) = measure(Some(22.0))?;
    assert_eq!(
        settings.distance, 22.0,
        "the renderer reports the game's distance"
    );
    let (most, _) = measure(Some(20.5))?;
    assert!(
        preset < 70.0,
        "38 m should leave the floor in full shadow: {preset}"
    );
    assert!(
        half > preset + 60.0 && half < 200.0,
        "22 m should fade the shadow about halfway: {preset} -> {half}"
    );
    assert!(
        most > half + 40.0,
        "20.5 m should fade the shadow almost out: {half} -> {most}"
    );
    Ok(())
}

/// One quad reaches far up towards a low sun. Its shadow must not open under its middle.
#[test]
fn a_wide_roof_shadows_the_floor_under_its_middle() -> Result<(), Error> {
    const ROOF: ModelId = ModelId(0xff52);
    let (device, queue) = device(Limits::downlevel_defaults())?;
    let gpu = GpuCx::new(&device, &queue);
    let (mut setup, _) = setup();
    setup.set_lighting(&Lighting {
        // 30 degrees above the horizon.
        sun_direction: Vec3::new(0.75_f32.sqrt(), -0.5, 0.0),
        ..Lighting::default()
    });
    setup.register_model(
        ROOF,
        Model {
            meshes: vec![plane(100.0, 10.0)],
            ..Default::default()
        },
    );
    let mut shadow = MaterialPass::new(MaterialPhase::Shadow, "shadow_vertex", None);
    shadow.cull = None;
    setup.set_material_module(
        ROOF,
        MaterialModule {
            label: "wide roof".into(),
            source: "".into(),
            passes: vec![shadow],
            textures: vec![],
        },
    );
    for preset in [Preset::High, Preset::Medium] {
        let mut renderer = Renderer::new(&gpu, FORMAT, preset, &setup)?;
        let mut scene = Scene::default();
        scene.mesh(GROUND, Affine3A::IDENTITY, &Look::default());
        let open = under_slab(&gpu, &mut renderer, &scene)?;
        scene.mesh(ROOF, Affine3A::IDENTITY, &Look::default());
        let shaded = under_slab(&gpu, &mut renderer, &scene)?;
        assert!(open > 240.0, "{preset:?}: the open floor is dark: {open}");
        assert!(shaded < 70.0, "{preset:?}: sun under the roof: {shaded}");
    }
    Ok(())
}

#[test]
fn high_cascades_on_a_medium_renderer_still_shadow_the_far_floor() -> Result<(), Error> {
    let (device, queue) = device(Limits::downlevel_defaults())?;
    let gpu = GpuCx::new(&device, &queue);
    let (setup, scene) = setup();
    let mut renderer = Renderer::new(&gpu, FORMAT, Preset::Medium, &setup)?;
    assert_eq!(renderer.shadow_settings().count, 1);
    let own = under_slab(&gpu, &mut renderer, &scene)?;

    // A game that believes it runs High fits two cascades; the floor is in the second,
    // which a one-cascade renderer has no tile for.
    let high = ShadowFrame::fit(
        projection() * view(),
        view(),
        Vec3::new(-0.2, 1.0, 0.0),
        ShadowSettings::for_preset(Preset::High),
    );
    let floor = Vec3::ZERO;
    let inside = |index: usize| {
        let sphere = high.cascades[index].sphere;
        sphere.truncate().distance(floor) < sphere.w
    };
    assert!(
        !inside(0) && inside(1),
        "the floor should need the far cascade"
    );
    renderer.set_frame_inputs(FrameInputs {
        shadows: Some(high),
        ..FrameInputs::default()
    })?;
    let supplied = under_slab(&gpu, &mut renderer, &scene)?;
    assert!(
        own < 70.0,
        "the renderer's own fit should shadow the floor: {own}"
    );
    assert!(
        (supplied - own).abs() < 2.0,
        "a High fit left the far floor unshadowed on Medium: {own} -> {supplied}"
    );
    Ok(())
}

#[test]
fn a_renderer_forced_to_medium_reports_it_and_uses_the_medium_settings() -> Result<(), Error> {
    // No storage buffers, as on WebGL2 and GL fallbacks: the renderer drops to Medium.
    let (device, queue) = device(Limits::downlevel_webgl2_defaults())?;
    let gpu = GpuCx::new(&device, &queue);
    let (mut setup, scene) = setup();
    for (preset, distance) in [(Preset::High, 50.0), (Preset::Medium, 24.0)] {
        setup.set_shadow_settings(
            preset,
            ShadowSettings {
                distance,
                ..ShadowSettings::for_preset(preset)
            },
        );
    }
    let mut renderer = Renderer::new(&gpu, FORMAT, Preset::High, &setup)?;
    assert_eq!(renderer.preset(), Preset::Medium);
    let settings = renderer.shadow_settings();
    assert_eq!((settings.count, settings.distance), (1, 24.0));
    // Fitted, faded and sampled with those: 24 m fades from 19.2 m, so the floor at 20 m
    // keeps most of its shadow.
    let shadowed = under_slab(&gpu, &mut renderer, &scene)?;
    assert!(
        (60.0..130.0).contains(&shadowed),
        "the Medium settings should shadow the floor with a slight fade: {shadowed}"
    );
    Ok(())
}

#[test]
fn fourth_tile_receives_the_far_slab() -> Result<(), Error> {
    let (device, queue) = device(Limits::downlevel_defaults())?;
    let gpu = GpuCx::new(&device, &queue);
    let (mut setup, scene) = setup();
    setup.set_shadow_settings(
        Preset::High,
        ShadowSettings {
            count: 4,
            ..ShadowSettings::for_preset(Preset::High)
        },
    );
    let mut renderer = Renderer::new(&gpu, FORMAT, Preset::High, &setup)?;
    assert_eq!(renderer.shadow_settings().count, 4);
    assert!(under_slab(&gpu, &mut renderer, &scene)? < 70.);
    Ok(())
}

#[test]
fn contact_ray_finds_an_opaque_step_without_a_shadow_pass_or_ao() -> Result<(), Error> {
    let (device, queue) = device(Limits::downlevel_defaults())?;
    let gpu = GpuCx::new(&device, &queue);
    let (mut setup, scene) = setup();
    setup.register_model(
        SLAB,
        Model {
            meshes: vec![plane(0.5, 0.06)],
            ..Default::default()
        },
    );
    let mut opaque = MaterialPass::new(MaterialPhase::Opaque, "mesh_vertex", Some("solid"));
    opaque.cull = None;
    setup.set_material_module(
        SLAB,
        MaterialModule {
            label: "opaque step".into(),
            source: "@fragment fn solid() -> @location(0) vec4<f32> { return vec4(1.0); }".into(),
            passes: vec![opaque],
            textures: vec![],
        },
    );
    let mut strip = |contact_length, sun_intensity, ao: bool| -> Result<f32, Error> {
        setup.ssao_normals = amper_render::SsaoNormals::DepthLow;
        setup.post.ssao = ao.then_some(amper_render::SsaoSettings {
            intensity: 0.,
            ..Default::default()
        });
        setup.set_lighting(&Lighting {
            sun_direction: Vec3::new(1., -0.45, 0.).normalize(),
            sun_intensity,
            ..Lighting::default()
        });
        setup.set_shadow_settings(
            Preset::High,
            ShadowSettings {
                contact_length,
                ..ShadowSettings::for_preset(Preset::High)
            },
        );
        let mut renderer = Renderer::new(&gpu, FORMAT, Preset::High, &setup)?;
        let pixels = capture(&gpu, &mut renderer, &scene, view(), EYE)?;
        Ok(average(
            &pixels,
            projection() * view(),
            [0.52, 0.57],
            [-0.2, 0.2],
        ))
    };
    let off = strip(0., 1., false)?;
    let on = strip(0.24, 1., false)?;
    assert_eq!(strip(0.24, 0., false)?, off);
    assert!(strip(0.24, 1., true)? < off - 15.);
    assert!(off > 245. && on < off - 15., "contact strip {off} -> {on}");

    // Keep the receiver fixed and remove the caster. With AO intensity
    // zero, only a stale contact could darken the second frame.
    setup.post.ao = amper_render::Ao::Gtao;
    let mut renderer = Renderer::new(&gpu, FORMAT, Preset::High, &setup)?;
    let mut sample = |scene| -> Result<f32, Error> {
        let pixels = capture(&gpu, &mut renderer, scene, view(), EYE)?;
        Ok(average(
            &pixels,
            projection() * view(),
            [0.52, 0.57],
            [-0.2, 0.2],
        ))
    };
    let mut empty = Scene::default();
    empty.mesh(GROUND, Affine3A::IDENTITY, &Look::default());
    assert!(sample(&scene)? < off - 10.);
    assert!(sample(&empty)? >= off - 1.);
    Ok(())
}

#[test]
fn entering_a_second_sphere_partway_through_a_blend_is_continuous() -> Result<(), Error> {
    let (device, queue) = device(Limits::downlevel_defaults())?;
    let gpu = GpuCx::new(&device, &queue);
    let (mut setup, scene) = setup();
    let settings = ShadowSettings {
        blend: 0.5,
        contact_length: 0.,
        ..ShadowSettings::for_preset(Preset::High)
    };
    setup.set_shadow_settings(Preset::High, settings);
    let mut renderer = Renderer::new(&gpu, FORMAT, Preset::High, &setup)?;
    let mut frame = ShadowFrame::fit(
        projection() * view(),
        view(),
        Vec3::new(-0.2, 1., 0.),
        settings,
    );
    // Make the first tile fully shadowed and the next fully lit. The second
    // sphere enters at x=0.1, inside the first sphere's band ending at x=0.3.
    frame.cascades[0] = frame.cascades[1];
    frame.cascades[0].sphere = Vec3::new(-0.3, 0., 0.).extend(0.6);
    frame.cascades[1].sphere = Vec3::new(0.7, 0., 0.).extend(0.6);
    frame.cascades[1].clip.w_axis.x += 4.;
    renderer.set_frame_inputs(FrameInputs {
        shadows: Some(frame),
        ..Default::default()
    })?;
    let image = capture(&gpu, &mut renderer, &scene, view(), EYE)?;
    let line: Vec<_> = (80..120)
        .map(|x| image[((SIDE / 2 * SIDE + x) * 4) as usize])
        .collect();
    assert!(
        line.iter().min() < Some(&70) && line.iter().max() > Some(&240),
        "{line:?}"
    );
    assert!(
        line.windows(2).all(|p| p[0].abs_diff(p[1]) < 20),
        "{line:?}"
    );
    Ok(())
}

#[test]
fn blocker_height_widens_the_penumbra_only_for_pcss() -> Result<(), Error> {
    let (device, queue) = device(Limits::downlevel_defaults())?;
    let gpu = GpuCx::new(&device, &queue);
    let (mut setup, scene) = setup();
    setup.set_lighting(&Lighting::default());
    let mut width = |height, sun_radius| -> Result<usize, Error> {
        setup.register_model(
            SLAB,
            Model {
                meshes: vec![plane(0.5, height)],
                ..Default::default()
            },
        );
        setup.set_shadow_settings(
            Preset::High,
            ShadowSettings {
                sun_radius,
                contact_length: 0.,
                atlas_size: 512,
                ..ShadowSettings::for_preset(Preset::High)
            },
        );
        let mut renderer = Renderer::new(&gpu, FORMAT, Preset::High, &setup)?;
        let image = capture(&gpu, &mut renderer, &scene, view(), EYE)?;
        Ok((0..SIDE)
            .filter(|x| (65..240).contains(&image[((SIDE / 2 * SIDE + x) * 4) as usize]))
            .count())
    };
    let near = width(0.1, 0.08)?;
    let far = width(1.5, 0.08)?;
    assert!(far > near + 4, "penumbra pixels {near} -> {far}");
    assert_eq!(width(0.1, 0.)?, width(1.5, 0.)?);
    Ok(())
}

#[test]
fn window_quality_reserves_blockers_and_contacts_for_high() -> Result<(), Error> {
    let (device, queue) = device(Limits::downlevel_defaults())?;
    let gpu = GpuCx::new(&device, &queue);
    let (mut setup, _) = setup();
    setup.set_shadow_settings(
        Preset::High,
        ShadowSettings {
            sun_radius: 0.055,
            contact_length: 0.24,
            ..ShadowSettings::for_preset(Preset::High)
        },
    );
    for (shadow_size, soft_shadows, enabled) in [
        (2048, true, true),
        (1024, true, false),
        (1024, false, false),
    ] {
        let quality = amper_render::RenderQuality {
            shadow_size,
            soft_shadows,
            point_lights: 8,
            bloom: false,
            ao: None,
            ssgi: false,
        };
        let renderer =
            Renderer::new_with_quality(&gpu, FORMAT, Preset::High, &setup, Some(quality))?;
        let settings = renderer.shadow_settings();
        assert_eq!(settings.sun_radius > 0., enabled);
        assert_eq!(settings.contact_length > 0., enabled);
        assert_eq!(settings.soft, soft_shadows);
    }
    Ok(())
}

/// How far the edge of the slab's shadow strays from a straight line, in pixels, with the darkest
/// and brightest floor and the mean place of the edge. The slab stands askew to the map.
fn shadow_edge(preset: Preset, soft: bool, round_edges: bool) -> Result<(f64, u8, u8, f64), Error> {
    let (device, queue) = device(Limits::default())?;
    let gpu = GpuCx::new(&device, &queue);
    let (mut setup, _) = setup();
    setup.set_shadow_settings(
        preset,
        ShadowSettings {
            // Three centimetres to a texel, which is five pixels here.
            atlas_size: 128,
            strength: 0.8,
            soft,
            round_edges,
            world_box: Some([Vec3::new(-2.0, -0.5, -2.0), Vec3::new(2.0, 1.0, 2.0)]),
            ..ShadowSettings::for_preset(preset)
        },
    );
    let mut scene = Scene::default();
    scene.mesh(GROUND, Affine3A::IDENTITY, &Look::default());
    scene.mesh(SLAB, Affine3A::from_rotation_y(0.3), &Look::default());
    let mut renderer = Renderer::new(&gpu, FORMAT, preset, &setup)?;
    let image = capture(&gpu, &mut renderer, &scene, view(), EYE)?;
    let at = |x: u32, y: u32| image[((y * SIDE + x) * 4) as usize];
    let dark = image.iter().step_by(4).copied().min().unwrap();
    let light = image.iter().step_by(4).copied().max().unwrap();
    // Shadow along each column from the middle of the slab down past its edge.
    let points: Vec<(f64, f64)> = (96..160)
        .map(|x| {
            let edge: f64 = (SIDE / 2..SIDE)
                .map(|y| f64::from(light - at(x, y)) / f64::from(light - dark))
                .sum();
            (f64::from(x) - 127.5, edge)
        })
        .collect();
    let count = points.len() as f64;
    let mean = points.iter().map(|p| p.1).sum::<f64>() / count;
    let rise = points.iter().map(|p| p.0 * (p.1 - mean)).sum::<f64>()
        / points.iter().map(|p| p.0 * p.0).sum::<f64>();
    let error = |p: &(f64, f64)| (p.1 - mean - rise * p.0).powi(2);
    let stray = (points.iter().map(error).sum::<f64>() / count).sqrt();
    Ok((stray, dark, light, mean))
}

#[test]
fn round_edges_hide_the_squares_of_the_shadow_map() -> Result<(), Error> {
    for (preset, soft) in [
        (Preset::High, true),
        (Preset::Medium, true),
        (Preset::Medium, false),
        (Preset::Mobile, false),
    ] {
        let plain = shadow_edge(preset, soft, false)?;
        let round = shadow_edge(preset, soft, true)?;
        assert!(
            round.0 < 0.5 * plain.0,
            "{preset:?}/{soft} strays {} then {}",
            plain.0,
            round.0
        );
        assert_eq!((plain.1, plain.2), (round.1, round.2), "{preset:?}/{soft}");
        assert!(
            (plain.3 - round.3).abs() < 2.5,
            "{preset:?}/{soft} the edge moved from {} to {}",
            plain.3,
            round.3
        );
    }
    Ok(())
}
