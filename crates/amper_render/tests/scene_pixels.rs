//! What the primitive materials, billboards and per-instance LODs put on the screen, read back
//! from Metal or software Vulkan.
#![cfg(any(target_os = "linux", target_os = "macos"))]

use amper_assets::{Assets, Model};
use amper_client_core::{Error, FrameTime, PaletteArena, RigId};
use amper_render::{
    Billboard, FrameGpu, GpuCx, Lighting, Lod, Look, MaterialModule, MaterialPass, MaterialPhase,
    ModelId, Preset, RenderSetup, Renderer, Scene, SceneOverlays, SkinnedInstance,
    primitives::{self, Accents},
    wgpu::*,
};
use glam::{Affine3A, Quat, Vec3, camera::rh};
use pollster::block_on;

// A row of 64 RGBA pixels meets the 256-byte readback row alignment.
const SIDE: u32 = 64;
const FORMAT: TextureFormat = TextureFormat::Rgba8Unorm;
const GROUND: ModelId = ModelId(0xff40);
const BALL: ModelId = ModelId(0xff41);
const CARD: ModelId = ModelId(0xff42);
const UNIT: ModelId = ModelId(0xff43);
/// The surfaces are red, the dissolve edge green, and the rim and the cleared frame blue.
const RED: [f32; 3] = [1.0, 0.0, 0.0];

fn device() -> Result<(Device, Queue), Error> {
    device_with_limits(Limits::downlevel_defaults())
}

fn device_with_limits(required_limits: Limits) -> Result<(Device, Queue), Error> {
    scene_device(required_limits, false)
}

fn scene_device(required_limits: Limits, gl: bool) -> Result<(Device, Queue), Error> {
    let backends = if gl {
        Backends::GL
    } else if cfg!(target_os = "macos") {
        Backends::METAL
    } else {
        Backends::VULKAN
    };
    backend_device(backends, required_limits)
}

fn backend_device(backends: Backends, required_limits: Limits) -> Result<(Device, Queue), Error> {
    let mut descriptor = InstanceDescriptor::new_without_display_handle_from_env();
    descriptor.backends = backends;
    let instance = Instance::new(descriptor);
    let adapter = block_on(instance.request_adapter(&RequestAdapterOptions {
        force_fallback_adapter: cfg!(target_os = "linux") && backends == Backends::VULKAN,
        ..Default::default()
    }))?;
    eprintln!("scene adapter {:?}", adapter.get_info());
    Ok(block_on(adapter.request_device(&DeviceDescriptor {
        required_limits,
        ..Default::default()
    }))?)
}

fn setup() -> RenderSetup {
    let accents = Accents {
        flash: [1.0; 3],
        rim: [0.0, 0.0, 1.0],
        dissolve_edge: [0.0, 1.0, 0.0],
    };
    let mut setup = RenderSetup::default();
    setup.preset = Preset::Medium;
    setup.set_clear_color([0.0, 0.0, 1.0, 1.0]);
    setup.set_lighting(&Lighting {
        sun_intensity: 0.0,
        ambient: [0.5; 3],
        ..Lighting::default()
    });
    setup.register_model(GROUND, primitives::plane());
    setup.set_material_module(GROUND, primitives::lit_material_with(accents));
    setup.register_model(BALL, primitives::sphere(32, 16));
    setup.set_material_module(BALL, primitives::lit_material_with(accents));
    setup.register_model(CARD, primitives::quad());
    setup.set_material_module(CARD, primitives::unlit_material_with(accents));
    setup.register_model(UNIT, unit());
    setup.set_material_module(UNIT, primitives::unlit_material_with(accents));
    setup
}

/// A skinned model with two LODs that cannot be mistaken for each other from above: a square
/// a metre across, and for LOD 1 one 0.3 m across. Both hang from one joint.
fn unit() -> Model {
    let mut model = primitives::plane();
    let mut coarse = primitives::plane().meshes.remove(0);
    coarse.lod = 1;
    for vertex in &mut coarse.primitives[0].vertices {
        vertex.position = vertex.position.map(|part| part * 0.3);
    }
    model.meshes.push(coarse);
    for mesh in &mut model.meshes {
        mesh.skinned = true;
        for vertex in &mut mesh.primitives[0].vertices {
            vertex.weights = [255, 0, 0, 0];
        }
    }
    model
}

/// Renders `scene` at `now` seconds from straight above: the frame is 2 m across, +X to the
/// right, centred on the origin. Returns its pixels row by row.
fn frame(
    gpu: &GpuCx<'_>,
    renderer: &mut Renderer,
    scene: &Scene,
    now: f64,
) -> Result<Vec<[u8; 4]>, Error> {
    frame_with(gpu, renderer, scene, now, &PaletteArena::new(0, 0))
}

/// [`frame`] with the poses its skinned instances draw from.
fn frame_with(
    gpu: &GpuCx<'_>,
    renderer: &mut Renderer,
    scene: &Scene,
    now: f64,
    palettes: &PaletteArena,
) -> Result<Vec<[u8; 4]>, Error> {
    let projection = rh::proj::directx::orthographic(-1.0, 1.0, -1.0, 1.0, 1.0, 12.0);
    projected_frame::<SIDE>(gpu, renderer, scene, now, palettes, projection)
}

fn projected_frame<const SIDE: u32>(
    gpu: &GpuCx<'_>,
    renderer: &mut Renderer,
    scene: &Scene,
    now: f64,
    palettes: &PaletteArena,
    projection: glam::Mat4,
) -> Result<Vec<[u8; 4]>, Error> {
    sized_frame(gpu, renderer, scene, now, palettes, projection, [SIDE; 2])
}

fn sized_frame(
    gpu: &GpuCx<'_>,
    renderer: &mut Renderer,
    scene: &Scene,
    now: f64,
    palettes: &PaletteArena,
    projection: glam::Mat4,
    [width, height]: [u32; 2],
) -> Result<Vec<[u8; 4]>, Error> {
    read_scene(
        gpu,
        renderer,
        scene,
        now,
        palettes,
        projection,
        ([width, height], SceneOverlays::default()),
    )
}

fn read_scene(
    gpu: &GpuCx<'_>,
    renderer: &mut Renderer,
    scene: &Scene,
    now: f64,
    palettes: &PaletteArena,
    projection: glam::Mat4,
    ([width, height], overlays): ([u32; 2], SceneOverlays<'_>),
) -> Result<Vec<[u8; 4]>, Error> {
    let size = Extent3d {
        width,
        height,
        depth_or_array_layers: 1,
    };
    let image = gpu.device.create_texture(&TextureDescriptor {
        label: Some("scene pixels readback"),
        size,
        mip_level_count: 1,
        sample_count: 1,
        dimension: TextureDimension::D2,
        format: FORMAT,
        usage: TextureUsages::RENDER_ATTACHMENT | TextureUsages::COPY_SRC,
        view_formats: &[],
    });
    let buffer = gpu.device.create_buffer(&BufferDescriptor {
        label: Some("scene pixels readback"),
        size: (width * height * 4).into(),
        usage: BufferUsages::MAP_READ | BufferUsages::COPY_DST,
        mapped_at_creation: false,
    });
    let eye = Vec3::new(0.0, 10.0, 0.0);
    let view = rh::view::look_at_mat4(eye, Vec3::ZERO, Vec3::NEG_Z);
    let mut encoder = gpu
        .device
        .create_command_encoder(&CommandEncoderDescriptor::default());
    renderer.encode(
        gpu,
        &mut encoder,
        &image.create_view(&TextureViewDescriptor::default()),
        &FrameGpu {
            time: FrameTime {
                now,
                ..Default::default()
            },
            size: [width, height],
            scene,
            palettes,
            view_projection: projection * view,
            view: Some(view),
            eye: Some(eye),
            render_scale: 1.0,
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
    let data = slice.get_mapped_range()?;
    Ok(data.as_chunks::<4>().0.to_vec())
}

/// The pixel `right` and `down` pixels from the middle of the frame.
fn at(pixels: &[[u8; 4]], right: i32, down: i32) -> [i32; 4] {
    let half = SIDE as i32 / 2;
    pixels[((half + down) * SIDE as i32 + half + right) as usize].map(i32::from)
}

/// Whether the cleared frame shows through here.
fn clear(pixel: [i32; 4]) -> bool {
    pixel[2] > 200 && pixel[0] < 30
}

fn ground(look: Look) -> Scene {
    let mut scene = Scene::default();
    scene.mesh(GROUND, Affine3A::from_scale(Vec3::splat(8.0)), &look);
    scene
}

#[test]
fn renderer_lighting_fills_in_for_the_scene_and_clears_to_setup() -> Result<(), Error> {
    use amper_render::{FrameInputs, LightingFrame};

    let (device, queue) = device()?;
    let gpu = GpuCx::new(&device, &queue);
    let inputs = |color| {
        let mut lighting = LightingFrame::default();
        lighting.sun.color = color;
        FrameInputs {
            lighting: Some(lighting),
            ..Default::default()
        }
    };
    let mut setup = setup();
    setup.frame_inputs = inputs(Vec3::X);
    let mut renderer = Renderer::new(&gpu, FORMAT, Preset::Medium, &setup)?;
    let mut scene = ground(Look::default());
    let center = |renderer: &mut Renderer, scene: &Scene| -> Result<_, Error> {
        Ok(at(&frame(&gpu, renderer, scene, 0.)?, 0, 0))
    };
    let original = center(&mut renderer, &scene)?;
    assert!(original[0] > original[1]);
    renderer.set_frame_inputs(inputs(Vec3::Y))?;
    let updated = center(&mut renderer, &scene)?;
    assert!(updated[1] > updated[0]);
    scene.set_frame_inputs(inputs(Vec3::Z));
    let own = center(&mut renderer, &scene)?;
    assert!(own[2] > own[1]);
    scene.set_frame_inputs(FrameInputs::default());
    assert_eq!(center(&mut renderer, &scene)?, updated);
    renderer.set_frame_inputs(FrameInputs::default())?;
    assert_eq!(center(&mut renderer, &scene)?, original);
    Ok(())
}

#[test]
fn sun_toward_y_lights_an_upward_quad() -> Result<(), Error> {
    let (device, queue) = device()?;
    let gpu = GpuCx::new(&device, &queue);
    let mut setup = setup();
    let scene = ground(Look {
        color: [0.4; 3],
        ..Look::default()
    });
    let light = Lighting::default().sun_toward(Vec3::Y);
    let render = |setup: &RenderSetup| {
        let mut renderer = Renderer::new(&gpu, FORMAT, Preset::Medium, setup)?;
        frame(&gpu, &mut renderer, &scene, 0.0)
    };
    setup.set_lighting(&Lighting {
        sun_intensity: 0.0,
        ..light
    });
    let ambient = render(&setup)?;
    setup.set_lighting(&light);
    let lit = render(&setup)?;
    setup.set_lighting(&light.sun_toward(Vec3::NEG_Y));
    let unlit = render(&setup)?;
    let unlit = at(&unlit, 0, 0)[0];
    let ambient = at(&ambient, 0, 0)[0];
    let lit = at(&lit, 0, 0)[0];
    assert!(
        ambient > 10 && lit > ambient + 30,
        "ambient {ambient}, lit {lit}"
    );
    assert!(
        (unlit - ambient).abs() <= 2,
        "ambient {ambient}, sun below {unlit}"
    );
    Ok(())
}

fn shadow_receiver() -> MaterialModule {
    MaterialModule {
        label: "shadow receiver".into(),
        source: r#"
            @fragment fn receive(v: Fragment) -> @location(0) vec4<f32> {
                return vec4(vec3(shadow_visibility(v.world)), 1.0);
            }
        "#
        .into(),
        passes: vec![MaterialPass::new(
            MaterialPhase::Opaque,
            "mesh_vertex",
            Some("receive"),
        )],
        textures: vec![],
    }
}

#[test]
fn static_and_dynamic_sun_shadows_webgpu() -> Result<(), Error> {
    let (device, queue) = device()?;
    terrain_sun_shadows(&GpuCx::new(&device, &queue))
}

#[cfg(target_os = "linux")]
#[test]
fn static_and_dynamic_sun_shadows_webgl2() -> Result<(), Error> {
    let (device, queue) = backend_device(Backends::GL, Limits::downlevel_webgl2_defaults())?;
    terrain_sun_shadows(&GpuCx::new(&device, &queue))
}

fn terrain_sun_shadows(gpu: &GpuCx<'_>) -> Result<(), Error> {
    let cube = ModelId(0xff44);
    let texture = std::sync::Arc::new(amper_assets::Texture {
        name: "terrain".into(),
        usage: amper_assets::TextureUsage::Color,
        format: amper_assets::TextureFormat::Rgba8Srgb,
        mips: vec![amper_assets::Mip {
            width: 1,
            height: 1,
            bytes: vec![255; 4],
        }],
    });
    let mut setup = RenderSetup::default();
    setup.set_lighting(&Lighting::default().sun_toward(Vec3::new(-1.0, 1.0, 0.0)));

    setup.register_model(cube, primitives::cuboid());
    setup.set_material_module(cube, primitives::lit_material_shadowed([1.0; 3]));
    let column = |z| {
        Affine3A::from_scale_rotation_translation(
            Vec3::new(0.3, 0.8, 0.3),
            Quat::IDENTITY,
            Vec3::new(-0.25, 0.4, z),
        )
    };
    let world = setup.build_static_world(&amper_render::StaticWorldDesc {
        meshes: vec![
            (
                GROUND,
                Affine3A::from_scale(Vec3::splat(8.0)),
                Look::default(),
            ),
            (cube, column(-0.5), Look::default()),
            (cube, column(0.0), Look::default()),
        ],
    });
    let mut scene = Scene::default();
    scene.set_world(world);
    scene.mesh(cube, column(0.5), &Look::default());
    // The client keeps HDR and MSAA on Medium. Both desktop settings use
    // Preset::High, with different atlas sizes and light budgets.
    for (name, preset, shadow_size, point_lights, maps) in [
        ("Medium", Preset::High, 1024, 16, 6),
        ("High", Preset::High, 2048, 32, 9),
        ("Low", Preset::Medium, 1024, 8, 6),
        ("Mobile", Preset::Mobile, 512, 4, 6),
    ] {
        setup.preset = preset;
        // A detailed terrain receiver fills all 16 fragment slots on High.
        // Even unused maps count against the limit in an explicit layout.
        setup.register_static_model(
            GROUND,
            primitives::plane(),
            shadow_receiver(),
            vec![texture.clone(); maps],
        );
        let quality = amper_render::RenderQuality {
            shadow_size,
            point_lights,
            soft_shadows: preset.is_high(),
            bloom: preset.is_high(),
            ao: None,
            ssgi: false,
        };
        let mut renderer = Renderer::new_with_quality(gpu, FORMAT, preset, &setup, Some(quality))?;
        let pixels = frame(gpu, &mut renderer, &scene, 0.0)?;
        // Two static columns and one dynamic control cast towards +X.
        for z in [-16, 0, 16] {
            let lit = at(&pixels, -22, z)[0];
            let shadow = at(&pixels, 7, z)[0];
            assert!(
                lit - shadow > 40,
                "{name} at z={z}: lit {lit}, shadow {shadow}"
            );
        }
    }
    Ok(())
}

#[test]
fn a_new_light_budget_draws_what_a_new_renderer_draws() -> Result<(), Error> {
    let (device, queue) = device()?;
    let gpu = GpuCx::new(&device, &queue);
    let mut setup = setup();
    setup.set_material_module(GROUND, primitives::lit_material([1.; 3]));
    let mut scene = ground(Look::default());
    for x in [-0.6, 0., 0.6] {
        scene.light(amper_render::PointLight {
            position: Vec3::new(x, 0.3, 0.),
            color: [1., 0.2, 0.2],
            intensity: 1.,
            radius: 0.5,
        });
    }
    let build = |point_lights| {
        let quality = amper_render::RenderQuality {
            shadow_size: 512,
            point_lights,
            soft_shadows: false,
            bloom: false,
            ao: None,
            ssgi: false,
        };
        Renderer::new_with_quality(&gpu, FORMAT, Preset::Medium, &setup, Some(quality))
    };
    let mut live = build(1)?;
    let one = frame(&gpu, &mut live, &scene, 0.)?;
    live.set_point_lights(3);
    let three = frame(&gpu, &mut live, &scene, 0.)?;
    assert!(three != one);
    assert!(three == frame(&gpu, &mut build(3)?, &scene, 0.)?);
    live.set_point_lights(1);
    assert!(one == frame(&gpu, &mut live, &scene, 0.)?);
    Ok(())
}

#[test]
fn lit_cube_casts_a_shadow_only_with_the_opt_in_material() -> Result<(), Error> {
    let (device, queue) = device()?;
    let gpu = GpuCx::new(&device, &queue);
    let cube = ModelId(0xff44);
    let mut setup = setup();
    setup.set_lighting(&Lighting::default().sun_toward(Vec3::new(-1.0, 1.0, 0.0)));
    setup.set_material_module(GROUND, shadow_receiver());
    setup.register_model(cube, primitives::cuboid());

    let mut scene = ground(Look::default());
    scene.mesh(
        cube,
        Affine3A::from_scale_rotation_translation(Vec3::splat(0.3), Quat::IDENTITY, Vec3::Y * 0.4),
        &Look::default(),
    );
    let mut render = |material| {
        setup.set_material_module(cube, material);
        let mut renderer = Renderer::new(&gpu, FORMAT, Preset::Medium, &setup)?;
        frame(&gpu, &mut renderer, &scene, 0.0)
    };
    let off = render(primitives::lit_material([1.0; 3]))?;
    let on = render(primitives::lit_material_shadowed([1.0; 3]))?;

    // The sun is to the left, so the shadow falls on ground visible to the right of the cube.
    let exposed = at(&off, 16, 0)[0];
    let shadowed = at(&on, 16, 0)[0];
    assert!(
        exposed > 220 && shadowed < exposed - 50,
        "off {exposed}, on {shadowed}"
    );
    assert!(
        at(&on, -16, 0)[0] > 220,
        "the ground outside the shadow stays lit"
    );
    Ok(())
}

#[test]
fn a_primitive_dissolves_rims_and_pulses_by_its_look() -> Result<(), Error> {
    let (device, queue) = device()?;
    let gpu = GpuCx::new(&device, &queue);
    let mut renderer = Renderer::new(&gpu, FORMAT, Preset::Medium, &setup())?;
    let red = Look {
        color: RED,
        ..Look::default()
    };

    // Dissolve eats holes from none at 0 to everything at 1, glowing along their edges.
    let mut holes = Vec::new();
    for dissolve in [0.0, 0.5, 1.0] {
        let pixels = frame(&gpu, &mut renderer, &ground(Look { dissolve, ..red }), 0.0)?;
        let eaten = pixels.iter().filter(|p| clear(p.map(i32::from))).count();
        let edges = pixels.iter().filter(|p| p[1] > 100).count();
        holes.push((eaten, edges));
    }
    let all = (SIDE * SIDE) as usize;
    assert_eq!(holes[0], (0, 0), "a whole surface has no holes and no edge");
    assert!(
        (all / 4..all * 3 / 4).contains(&holes[1].0) && holes[1].1 > 20,
        "half dissolved: {:?} of {all}",
        holes[1]
    );
    assert_eq!(holes[2].0, all, "a dissolved surface is gone");

    // Rim lights the edge of a ball seen from above, and leaves the top of it alone.
    let ball = |rim: f32| {
        let mut scene = Scene::default();
        let xf = Affine3A::from_scale(Vec3::splat(1.5));
        scene.mesh(BALL, xf, &Look { rim, ..red });
        scene
    };
    let plain = frame(&gpu, &mut renderer, &ball(0.0), 0.0)?;
    let rimmed = frame(&gpu, &mut renderer, &ball(1.0), 0.0)?;
    // The ball is 24 pixels in radius: 21 out is on its side, facing mostly away.
    assert!(!clear(at(&plain, 21, 0)) && clear(at(&plain, 28, 0)));
    assert!(
        at(&rimmed, 21, 0)[2] > at(&plain, 21, 0)[2] + 20,
        "{:?} then {:?}",
        at(&plain, 21, 0),
        at(&rimmed, 21, 0)
    );
    assert!((at(&rimmed, 0, 0)[2] - at(&plain, 0, 0)[2]).abs() <= 2);

    // Pulse breathes once a second: dark at the second, brightest half way through it.
    let dim = Look {
        color: [0.2; 3],
        ..Look::default()
    };
    let pulsing = ground(Look { pulse: 1.0, ..dim });
    let still = frame(&gpu, &mut renderer, &ground(dim), 0.5)?;
    let low = frame(&gpu, &mut renderer, &pulsing, 0.0)?;
    let high = frame(&gpu, &mut renderer, &pulsing, 0.5)?;
    assert!((at(&low, 0, 0)[0] - at(&still, 0, 0)[0]).abs() <= 2);
    assert!(
        at(&high, 0, 0)[0] > at(&low, 0, 0)[0] + 20,
        "{:?} then {:?}",
        at(&low, 0, 0),
        at(&high, 0, 0)
    );
    Ok(())
}

#[test]
fn coincident_opaque_quads_keep_submission_order_across_windings() -> Result<(), Error> {
    use amper_render::multimesh::{MultiMesh, Placement};
    let (device, queue) = device()?;
    let gpu = GpuCx::new(&device, &queue);
    let mut setup = RenderSetup::default();
    setup.set_clear_color([0., 0., 0., 1.]);
    setup.register_model(GROUND, primitives::plane());
    setup.set_material_module(GROUND, primitives::unlit_material([1.; 3]));
    let mirror = Affine3A::from_scale(Vec3::new(-1., 1., 1.));
    let red = Look {
        color: RED,
        ..Look::default()
    };
    let blue = Look {
        color: [0., 0., 1.],
        ..Look::default()
    };
    let quads = [(GROUND, mirror, red), (GROUND, Affine3A::IDENTITY, blue)];
    let mut dynamic = Scene::default();
    for (id, transform, look) in quads {
        dynamic.mesh(id, transform, &look);
    }
    let mut world = Scene::default();
    world.set_world(setup.build_static_world(&amper_render::StaticWorldDesc {
        meshes: quads.to_vec(),
    }));
    let mut scatter = Scene::default();
    let placements = quads.map(|(_, transform, look)| {
        let [tint, custom] = look.payload();
        Placement::new(transform, tint, custom)
    });
    let group = std::sync::Arc::new(MultiMesh::new(placements, 4., 1., 0.));
    group.submit(&mut scatter, GROUND, [0.; 3], None);
    let mut renderer = Renderer::new(&gpu, FORMAT, Preset::Medium, &setup)?;
    for (kind, scene) in [("dynamic", dynamic), ("world", world), ("scatter", scatter)] {
        let pixels = frame(&gpu, &mut renderer, &scene, 0.)?;
        let [r, _, b, _] = at(&pixels, 0, 0);
        assert!(b > 150 && r < 30, "{kind}: red {r}, blue {b}");
    }
    Ok(())
}

/// A closed solid with no symmetry, lit from one side. `x` of -1 mirrors its vertices and winds
/// its triangles the other way, so that it is an ordinary model of the mirrored shape.
fn lopsided(x: f32, double_sided: bool) -> Model {
    let [a, b, c, top] = [
        Vec3::new(-0.7, 0.0, -0.5),
        Vec3::new(0.6, 0.0, -0.3),
        Vec3::new(-0.3, 0.0, 0.6),
        Vec3::new(0.2, 0.6, -0.1),
    ];
    let mut vertices = Vec::new();
    for mut face in [[a, b, c], [a, c, top], [c, b, top], [b, a, top]] {
        for point in &mut face {
            point.x *= x;
        }
        if x < 0.0 {
            face.swap(1, 2);
        }
        let normal = (face[1] - face[0]).cross(face[2] - face[0]).normalize();
        vertices.extend(face.map(|point| primitives::vertex(point, normal)));
    }
    let indices = (0..vertices.len() as u16).collect();
    let mut model = primitives::model(vertices, indices);
    model.meshes[0].primitives[0].material = Some(0);
    model.materials.push(amper_assets::Material {
        shading: amper_assets::Shading::Pbr,
        base_color: [1.0; 4],
        metallic: 0.0,
        double_sided,
        ..Default::default()
    });
    model
}

/// [`lopsided`] with a texture whose alpha fades along Z, which a mirror of X leaves alone. A
/// cutoff takes away about half of it.
fn pierced(x: f32, double_sided: bool, alpha: amper_assets::AlphaMode) -> Model {
    use amper_assets::{Mip, Texture, TextureFormat, TextureRef, TextureUsage, Wrap};
    let mut model = lopsided(x, double_sided);
    for vertex in &mut model.meshes[0].primitives[0].vertices {
        let along = (vertex.position[2] + 0.5) / 1.1;
        vertex.uv = [(along * 65535.0) as u16, 0];
    }
    model.textures.push(Texture {
        name: String::new(),
        usage: TextureUsage::Color,
        format: TextureFormat::Rgba8Srgb,
        mips: vec![Mip {
            width: 2,
            height: 2,
            bytes: [[255_u8; 4], [255, 255, 255, 0]].repeat(2).concat(),
        }],
    });
    model.materials[0].alpha = alpha;
    model.materials[0].base_color_texture = Some(TextureRef {
        texture: 0,
        uv_set: 0,
        wrap: [Wrap::Repeat; 2],
        min_filter: None,
        mag_filter: None,
    });
    model
}

/// Materials without an alpha cutoff draw through a program of their own. Whether a draw is
/// mirrored is another matter, so each of the two programs must show and light its outside.
#[test]
fn mirrored_solid_and_cut_out_materials_show_their_outside() -> Result<(), Error> {
    use amper_assets::{AlphaMode, Shading};
    let (device, queue) = device()?;
    let gpu = GpuCx::new(&device, &queue);
    let mut setup = RenderSetup::default();
    setup.set_clear_color([0.0, 0.0, 1.0, 1.0]);
    setup.set_lighting(
        &Lighting {
            ambient: [0.05; 3],
            sun_intensity: 2.0,
            ..Lighting::default()
        }
        .sun_toward(Vec3::new(1.0, 1.0, 0.4)),
    );
    let mut cases = Vec::new();
    for shading in [Shading::Stylized, Shading::Pbr] {
        for double_sided in [false, true] {
            for (glowing, alpha, fragment) in [
                (false, AlphaMode::Opaque, "amper_opaque_forward"),
                (false, AlphaMode::Mask(0.5), "forward"),
                (true, AlphaMode::Opaque, "amper_opaque_emissive"),
                (true, AlphaMode::Mask(0.5), "emissive_forward"),
            ] {
                let first = 0xfe00 + 2 * cases.len() as u32;
                let ids = [ModelId(first), ModelId(first + 1)];
                for (id, x) in ids.into_iter().zip([1.0, -1.0]) {
                    let mut model = pierced(x, double_sided, alpha);
                    model.materials[0].shading = shading;
                    model.materials[0].emissive = [0.0, 0.2, 0.0];
                    setup.register_model(id, model);
                    if glowing {
                        setup.set_emissive_material(id);
                    }
                }
                let name = format!("{shading:?}, double-sided {double_sided}, {fragment}");
                cases.push((ids, fragment, name));
            }
        }
    }
    let mut renderer = Renderer::new(&gpu, FORMAT, Preset::High, &setup)?;
    let mirror = Affine3A::from_scale(Vec3::new(-1.0, 1.0, 1.0));
    let mut shown = Vec::new();
    for ([id, reversed], fragment, name) in cases {
        assert_eq!(renderer.opaque_fragments(id), [fragment], "{name}");
        let mut draw = |id, transform| {
            let mut scene = Scene::default();
            scene.mesh(id, transform, &Look::default());
            frame(&gpu, &mut renderer, &scene, 0.0)
        };
        let expected = draw(reversed, Affine3A::IDENTITY)?;
        let mirrored = draw(id, mirror)?;
        shown.push(
            expected
                .iter()
                .filter(|pixel| !clear(pixel.map(i32::from)))
                .count(),
        );
        let different = mirrored
            .iter()
            .zip(&expected)
            .filter(|(a, b)| a.iter().zip(*b).any(|(a, b)| a.abs_diff(*b) > 3))
            .count();
        // The other winding may round a few pixels on an edge differently.
        assert!(different <= 8, "{name}: {different} pixels differ");
    }
    for pair in shown.as_chunks::<2>().0 {
        let [solid, cut] = *pair;
        assert!(cut > 50 && solid > cut + 50, "holes: {shown:?}");
    }
    Ok(())
}

/// The solid and the cut-out program share the pipeline for off-screen pictures. Whichever is
/// drawn first, a material with holes must keep them.
#[test]
fn an_off_screen_cut_out_keeps_its_holes_whatever_was_drawn_first() -> Result<(), Error> {
    use amper_assets::AlphaMode;
    use amper_render::TargetFrame;
    let (device, queue) = device()?;
    let gpu = GpuCx::new(&device, &queue);
    let [solid, cut] = [ModelId(0xfe00), ModelId(0xfe01)];
    let mut setup = RenderSetup::default();
    let mut whole = pierced(1.0, false, AlphaMode::Opaque);
    whole.materials[0].base_color_texture = None;
    setup.register_model(solid, whole);
    setup.register_model(cut, pierced(1.0, false, AlphaMode::Mask(0.5)));
    let draw = |order: [ModelId; 2], x: f32| -> Result<[Vec<u8>; 2], Error> {
        let mut renderer = Renderer::new(&gpu, FORMAT, Preset::Medium, &setup)?;
        assert_eq!(renderer.opaque_fragments(solid), ["amper_opaque_forward"]);
        assert_eq!(renderer.opaque_fragments(cut), ["forward"]);
        let mut pictures = [vec![], vec![]];
        for id in order {
            let mut target = renderer.create_target(&gpu, [SIDE; 2])?;
            let mut scene = Scene::default();
            let place = Affine3A::from_scale(Vec3::new(x, 1.0, 1.0));
            scene.mesh(id, place, &Look::default());
            let mut encoder = device.create_command_encoder(&Default::default());
            renderer.encode_target(
                &gpu,
                &mut encoder,
                &mut target,
                &TargetFrame {
                    view: preview_camera(),
                    time: Default::default(),
                    scene: &scene,
                    palettes: &PaletteArena::new(0, 0),
                },
                &Assets::default(),
            )?;
            pictures[usize::from(id == cut)] =
                read_targets(&device, &queue, encoder, [target.color().texture()])?;
        }
        Ok(pictures)
    };
    let covered = |picture: &[u8]| {
        let pixels = picture.as_chunks::<4>().0;
        pixels.iter().filter(|pixel| pixel[3] > 0).count()
    };
    for x in [1.0, -1.0] {
        let solid_first = draw([solid, cut], x)?;
        let cut_first = draw([cut, solid], x)?;
        assert!(solid_first == cut_first, "{x}: the order shows");
        let [whole, holes] = solid_first.map(|picture| covered(&picture));
        assert!(holes > 50 && whole > holes + 50, "{x}: {whole}, {holes}");
    }
    Ok(())
}

#[test]
fn a_short_palette_skips_only_the_primitive_that_would_read_the_next_rig() -> Result<(), Error> {
    let (device, queue) = device()?;
    let gpu = GpuCx::new(&device, &queue);
    let mut setup = RenderSetup::default();
    let mut model = unit();
    let parts = &mut model.meshes[0].primitives;
    for v in &mut parts[0].vertices {
        v.joints[1] = 1; // Zero weight, so this part needs only joint 0.
    }
    let mut second = parts[0].clone();
    second.vertices[3].weights = [0, 255, 0, 0];
    parts.push(second);
    // The coarser mesh has no other primitive to draw.
    model.meshes[1].primitives[0].vertices[0].joints[0] = 1;
    setup.register_model(UNIT, model);
    setup.set_material_module(UNIT, primitives::unlit_material([1.; 3]));
    let mut renderer = Renderer::new(&gpu, FORMAT, Preset::Medium, &setup)?;
    let mut scene = Scene::default();
    let rig = RigId(1);
    let root = Affine3A::from_scale(Vec3::new(-1., 1., 1.));
    let look = Look::default();
    scene.skinned_at(UNIT, Lod::Lod0, rig, root, &look, look.payload());
    let mut coarse = Scene::default();
    coarse.skinned_at(UNIT, Lod::Lod1, rig, root, &look, look.payload());
    let mut palettes = PaletteArena::new(2, 2);
    for count in [1, 1, 2] {
        palettes.begin_frame();
        palettes
            .write_model_joints(rig, count)
            .unwrap()
            .fill(glam::Mat4::IDENTITY);
        palettes.write_model_joints(RigId(2), 1).unwrap()[0] = glam::Mat4::IDENTITY;
        frame_with(&gpu, &mut renderer, &scene, 0., &palettes)?;
        assert_eq!(renderer.frame_stats().jobs, count);
        frame_with(&gpu, &mut renderer, &coarse, 0., &palettes)?;
        let stats = renderer.frame_stats();
        assert_eq!(stats.jobs, count - 1);
        assert_eq!(stats.culled_skinned, 0);
    }
    Ok(())
}

#[test]
fn two_primitives_follow_the_winding_of_their_own_joint() -> Result<(), Error> {
    let (device, queue) = device()?;
    let gpu = GpuCx::new(&device, &queue);
    let mut setup = RenderSetup::default();
    setup.set_clear_color([0., 0., 0., 1.]);
    // The squares start on the right. Joint 1 reflects them to the left.
    let mut model = primitives::plane();
    let mesh = &mut model.meshes[0];
    mesh.skinned = true;
    let mut square = mesh.primitives.remove(0);
    for v in &mut square.vertices {
        v.position[0] += 0.5;
        v.joints = [0, 1, 0, 0];
    }
    square.bounds.min.x += 0.5;
    square.bounds.max.x += 0.5;
    // Leave vertex zero unused and give it the opposite winding.
    square.vertices.insert(0, square.vertices[0]);
    square.indices = amper_assets::Indices::U32(square.indices.iter().map(|i| i + 1).collect());
    for weights in [[255, 0, 0, 0], [0, 255, 0, 0], [32, 223, 0, 0]] {
        let mut part = square.clone();
        part.vertices[0].weights = [weights[1], weights[0], 0, 0];
        for v in &mut part.vertices[1..] {
            v.weights = weights;
        }
        // The mixed strip sits below both squares. Its first influence
        // preserves winding but the weighted result reverses it.
        if weights[0] == 32 {
            for v in &mut part.vertices {
                v.position[2] = 0.75 + 0.4 * v.position[2];
            }
            part.bounds.min.z = 0.55;
            part.bounds.max.z = 0.95;
        }
        mesh.primitives.push(part);
    }
    setup.register_model(UNIT, model);
    let mut material = primitives::unlit_material([1.; 3]);
    for pass in &mut material.passes {
        pass.cull = Some(Face::Back);
    }
    setup.set_material_module(UNIT, material);
    let mut renderer = Renderer::new(&gpu, FORMAT, Preset::Medium, &setup)?;
    let mirror = Affine3A::from_scale(Vec3::new(-1., 1., 1.));
    let joints = [glam::Mat4::IDENTITY, mirror.into()];
    let (world, local) = (RigId(1), RigId(2));
    let mut palettes = PaletteArena::new(2, 2);
    palettes.begin_frame();
    palettes.write_rig(world).unwrap().copy_from_slice(&joints);
    palettes.rig_mut(local).unwrap().copy_from_slice(&joints);
    let look = Look {
        color: RED,
        ..Look::default()
    };
    for (rig, root) in [
        (world, Affine3A::IDENTITY),
        (local, Affine3A::IDENTITY),
        (local, mirror),
    ] {
        let mut scene = Scene::default();
        scene.skinned_at(UNIT, Lod::Lod0, rig, root, &look, look.payload());
        let pixels = frame_with(&gpu, &mut renderer, &scene, 0., &palettes)?;
        for x in [-16, 16] {
            assert!(
                at(&pixels, x, 0)[0] > 150,
                "missing square at {x} for {rig:?}, {root:?}"
            );
        }
        let x = if root == mirror { 12 } else { -12 };
        assert!(
            at(&pixels, x, 24)[0] > 150,
            "missing mixed strip for {rig:?}, {root:?}"
        );
    }
    Ok(())
}

/// A negative scale turns the winding of every triangle around. The object must still show and
/// light its outside, however it reaches the frame, and nothing else may pay for it.
#[test]
fn a_mirrored_instance_looks_like_a_model_of_the_mirrored_shape() -> Result<(), Error> {
    use amper_render::multimesh::{MultiMesh, Placement};
    const NODE: ModelId = ModelId(0xff60);
    const SKINNED: ModelId = ModelId(0xff61);
    const REVERSED: ModelId = ModelId(0xff62);
    let (device, queue) = device()?;
    let gpu = GpuCx::new(&device, &queue);
    let mirror = Affine3A::from_scale(Vec3::new(-1.0, 1.0, 1.0));
    let look = Look::default();
    for preset in [Preset::Medium, Preset::High] {
        for double_sided in [false, true] {
            let mut setup = RenderSetup::default();
            setup.set_clear_color([0.0, 0.0, 1.0, 1.0]);
            setup.set_lighting(
                &Lighting {
                    ambient: [0.05; 3],
                    sun_intensity: 2.0,
                    ..Lighting::default()
                }
                .sun_toward(Vec3::new(1.0, 1.0, 0.4)),
            );
            setup.register_model(UNIT, lopsided(1.0, double_sided));
            setup.register_model(REVERSED, lopsided(-1.0, double_sided));
            let mut node = lopsided(1.0, double_sided);
            node.meshes[0].transform = mirror.into();
            setup.register_model(NODE, node);
            let mut skinned = lopsided(1.0, double_sided);
            skinned.meshes[0].skinned = true;
            for vertex in &mut skinned.meshes[0].primitives[0].vertices {
                vertex.weights = [255, 0, 0, 0];
            }
            setup.register_model(SKINNED, skinned);
            let world = setup.build_static_world(&amper_render::StaticWorldDesc {
                meshes: vec![(UNIT, mirror, look)],
            });

            let model_rig = RigId(1);
            let world_rig = RigId(2);
            let mut palettes = PaletteArena::new(2, 1);
            palettes.begin_frame();
            palettes.rig_mut(model_rig).expect("room for the rig")[0] = glam::Mat4::IDENTITY;
            palettes.write_rig(world_rig).expect("room for the rig")[0] = mirror.into();

            let scene = |submit: &dyn Fn(&mut Scene)| {
                let mut scene = Scene::default();
                submit(&mut scene);
                scene
            };
            let reversed = scene(&|s| s.mesh(REVERSED, Affine3A::IDENTITY, &look));
            let mut renderer = Renderer::new(&gpu, FORMAT, preset, &setup)?;
            let expected = frame_with(&gpu, &mut renderer, &reversed, 0.0, &palettes)?;
            let lit = expected
                .iter()
                .filter(|pixel| pixel[0] > 60 && !clear(pixel.map(i32::from)))
                .count();
            assert!(lit > 100, "the sun lights {lit} pixels");
            frame_with(&gpu, &mut renderer, &reversed, 0.0, &palettes)?;
            assert_eq!(renderer.frame_stats().pipelines, 0, "no mirrored draw yet");

            let group = std::sync::Arc::new(MultiMesh::new(
                [Placement::new(mirror, [1.0; 4], [0.0; 4])],
                4.0,
                1.0,
                0.0,
            ));
            let ways = [
                ("instance", scene(&|s| s.mesh(UNIT, mirror, &look))),
                ("node", scene(&|s| s.mesh(NODE, Affine3A::IDENTITY, &look))),
                ("static world", scene(&|s| s.set_world(world))),
                (
                    "instance group",
                    scene(&|s| group.submit(s, UNIT, [0.0; 3], None)),
                ),
                (
                    "model-space pose",
                    scene(&|s| {
                        s.skinned_at(SKINNED, Lod::Lod0, model_rig, mirror, &look, look.payload());
                    }),
                ),
                (
                    "world-space pose",
                    scene(&|s| s.skinned(SKINNED, Lod::Lod0, world_rig, &look)),
                ),
            ];
            for (index, (way, scene)) in ways.iter().enumerate() {
                let pixels = frame_with(&gpu, &mut renderer, scene, 0.0, &palettes)?;
                if index == 0 {
                    assert!(renderer.frame_stats().pipelines > 0, "first mirrored draw");
                    frame_with(&gpu, &mut renderer, scene, 0.0, &palettes)?;
                    assert_eq!(renderer.frame_stats().pipelines, 0, "same mirrored frame");
                }
                let different = pixels
                    .iter()
                    .zip(&expected)
                    .filter(|(a, b)| a.iter().zip(*b).any(|(a, b)| a.abs_diff(*b) > 3))
                    .count();
                // The other winding may round a few pixels on an edge differently.
                assert!(
                    different <= 8,
                    "{way}, {preset:?}, double-sided {double_sided}: {different} pixels differ"
                );
            }
            frame_with(&gpu, &mut renderer, &ways[0].1, 0.0, &palettes)?;
            assert_eq!(renderer.frame_stats().pipelines, 0, "made once");
        }
    }
    Ok(())
}

#[test]
fn a_billboard_turns_a_standing_quad_to_a_camera_overhead() -> Result<(), Error> {
    let (device, queue) = device()?;
    let gpu = GpuCx::new(&device, &queue);
    let mut renderer = Renderer::new(&gpu, FORMAT, Preset::Medium, &setup())?;
    let look = Look {
        color: RED,
        ..Look::default()
    };
    let payload = look.payload();

    // The quad stands in its XY plane: from straight above it is edge on and shows nothing.
    let mut scene = Scene::default();
    scene.mesh(CARD, Affine3A::IDENTITY, &look);
    let standing = frame(&gpu, &mut renderer, &scene, 0.0)?;
    assert!(clear(at(&standing, 0, 0)) && clear(at(&standing, 0, 6)));

    // Facing: a square a metre across, 0.5 m wide and tall in the frame.
    let mut scene = Scene::default();
    let size = Affine3A::from_scale(Vec3::new(1.0, 0.5, 1.0));
    scene.billboard(CARD, Billboard::Facing, size, &look, payload);
    let facing = frame(&gpu, &mut renderer, &scene, 0.0)?;
    for (right, down, covered) in [(0, 0, true), (14, 6, true), (18, 0, false), (0, 10, false)] {
        assert_eq!(!clear(at(&facing, right, down)), covered, "{right}, {down}");
    }

    // Axis: a streak along world +X, 0.2 m wide, from the middle of the frame to its right.
    let mut scene = Scene::default();
    let streak = Affine3A::from_scale_rotation_translation(
        Vec3::new(0.2, 0.8, 1.0),
        Quat::from_rotation_z(-std::f32::consts::FRAC_PI_2),
        Vec3::new(0.4, 0.0, 0.0),
    );
    scene.billboard(CARD, Billboard::Axis, streak, &look, payload);
    let lying = frame(&gpu, &mut renderer, &scene, 0.0)?;
    for (right, down, covered) in [
        (2, 0, true),
        (23, 2, true),
        (-3, 0, false),
        (28, 0, false),
        (12, 5, false),
    ] {
        assert_eq!(!clear(at(&lying, right, down)), covered, "{right}, {down}");
    }
    Ok(())
}

#[test]
fn skinned_instances_each_draw_their_own_lod_and_a_crowd_shares_its_draws() -> Result<(), Error> {
    let (device, queue) = device()?;
    let gpu = GpuCx::new(&device, &queue);
    let mut renderer = Renderer::new(&gpu, FORMAT, Preset::Medium, &setup())?;
    let look = Look {
        color: RED,
        ..Look::default()
    };
    // One pose, in model space, for every instance: each stands at its own root.
    let rig = RigId(1);
    let mut palettes = PaletteArena::new(1, 1);
    palettes.begin_frame();
    palettes.rig_mut(rig).expect("room for the rig")[0] = glam::Mat4::IDENTITY;
    let unit = |scene: &mut Scene, lod, x: f32, z: f32| {
        let root = Affine3A::from_translation(Vec3::new(x, 0.0, z));
        scene.skinned_at(UNIT, lod, rig, root, &look, look.payload());
    };

    // Three instances of one model in one frame, each at the LOD it asked for. The model
    // has no LOD 2, so that instance draws the nearest it has.
    let mut scene = Scene::default();
    unit(&mut scene, Lod::Lod0, -0.45, 0.0);
    unit(&mut scene, Lod::Lod1, 0.5, -0.5);
    unit(&mut scene, Lod::Lod2, 0.5, 0.5);
    let pixels = frame_with(&gpu, &mut renderer, &scene, 0.0, &palettes)?;
    // LOD 0 is 32 pixels across, LOD 1 a little under 10.
    for (right, down, covered) in [
        (-14, 0, true),
        (-26, 12, true),
        (16, -16, true),
        (19, -16, true),
        (23, -16, false),
        (16, -8, false),
        (16, 16, true),
        (23, 16, false),
    ] {
        assert_eq!(!clear(at(&pixels, right, down)), covered, "{right}, {down}");
    }
    let few = renderer.frame_stats();

    // Three hundred more at LOD 1 add instances to the draws that are already there.
    for index in 0..300 {
        let (column, row) = (index % 20, index / 20);
        unit(
            &mut scene,
            Lod::Lod1,
            column as f32 * 0.05 - 0.5,
            row as f32 * 0.05 - 0.4,
        );
    }
    frame_with(&gpu, &mut renderer, &scene, 0.0, &palettes)?;
    let crowd = renderer.frame_stats();
    assert_eq!(crowd.draws, few.draws, "{few:?} then {crowd:?}");
    assert_eq!(crowd.jobs, few.jobs + 300);
    assert!(crowd.uploads.instance_bytes > few.uploads.instance_bytes);
    Ok(())
}

#[test]
fn skinned_part_masks_filter_each_instances_pixels_and_shadows() -> Result<(), Error> {
    let (device, queue) = device()?;
    let gpu = GpuCx::new(&device, &queue);
    let mut setup = setup();
    setup.set_lighting(&Lighting::default().sun_toward(Vec3::new(-1.0, 1.0, 0.0)));
    setup.set_material_module(GROUND, shadow_receiver());

    let cube = primitives::cuboid().meshes.remove(0);
    let mut model = Model::default();
    for (lod, suffix) in [(0, "LOD0"), (1, "LOD1")] {
        for (name, z) in [("front", -0.55), ("middle", 0.0), ("back", 0.55)] {
            let mut mesh = cube.clone();
            mesh.name = format!("{name}_{suffix}");
            mesh.lod = lod;
            mesh.skinned = true;
            let offset = Vec3::new(0.0, 0.4, z);
            for primitive in &mut mesh.primitives {
                primitive.bounds.min = primitive.bounds.min * 0.2 + offset;
                primitive.bounds.max = primitive.bounds.max * 0.2 + offset;
                for vertex in &mut primitive.vertices {
                    vertex.position = (Vec3::from(vertex.position) * 0.2 + offset).to_array();
                    vertex.weights = [255, 0, 0, 0];
                }
            }
            model.meshes.push(mesh);
        }
    }
    let left = model.part_mask(|name| name != "back")?;
    let right = model.part_mask(|name| name != "front")?;
    setup.register_model(UNIT, model);
    let mut material = primitives::lit_material_shadowed([1.0; 3]);
    let mut color = primitives::unlit_material([1.0; 3]);
    color.passes.push(material.passes.pop().unwrap());
    setup.set_material_module(UNIT, color);

    let rig = RigId(1);
    let mut palettes = PaletteArena::new(1, 1);
    palettes.begin_frame();
    palettes.rig_mut(rig).unwrap()[0] = glam::Mat4::IDENTITY;
    let mut renderer = Renderer::new(&gpu, FORMAT, Preset::Medium, &setup)?;
    let look = Look {
        color: RED,
        ..Look::default()
    };
    for (lod, masked) in [(Lod::Lod0, true), (Lod::Lod1, true), (Lod::Lod0, false)] {
        let mut scene = ground(Look::default());
        for (x, mask) in [(-0.45, left), (0.45, right)] {
            let draw = SkinnedInstance {
                model: UNIT,
                lod,
                rig,
                root: Affine3A::from_translation(Vec3::X * x),
                variant: None,
            };
            if masked {
                scene.skinned_parts(draw, &look, look.payload(), mask);
            } else {
                scene.skinned_instance(draw, &look, look.payload());
            }
        }
        let pixels = frame_with(&gpu, &mut renderer, &scene, 0.0, &palettes)?;
        assert_eq!(renderer.frame_stats().jobs, if masked { 5 } else { 7 });
        for (x, shadow_x) in [(-14, -2), (14, 27)] {
            for z in [-17, 0, 17] {
                let visible = !masked || !matches!((x, z), (-14, 17) | (14, -17));
                let [r, g, b, _] = at(&pixels, x, z);
                assert_eq!(r > 220 && g < 30 && b < 30, visible, "{lod:?} {x}, {z}");
                let [r, ..] = at(&pixels, shadow_x, z);
                assert!(
                    if visible { r < 170 } else { r > 220 },
                    "{lod:?} shadow at {shadow_x}, {z}: {r}"
                );
            }
        }
    }
    Ok(())
}

#[test]
fn a_skinned_instance_is_culled_by_where_its_pose_puts_it() -> Result<(), Error> {
    let (device, queue) = device()?;
    let gpu = GpuCx::new(&device, &queue);
    let mut renderer = Renderer::new(&gpu, FORMAT, Preset::Medium, &setup())?;
    let look = Look {
        color: RED,
        ..Look::default()
    };
    // Two shared poses in model space: one at rest, one that throws the body 5 m along X.
    let (rest, thrown) = (RigId(1), RigId(2));
    let mut palettes = PaletteArena::new(2, 1);
    palettes.begin_frame();
    palettes.rig_mut(rest).expect("room")[0] = glam::Mat4::IDENTITY;
    palettes.rig_mut(thrown).expect("room")[0] = glam::Mat4::from_translation(Vec3::X * 5.0);
    let mut scene = Scene::default();
    for (rig, x, z) in [
        // In the frame.
        (rest, 0.0, -0.6),
        // 30 m off to the side.
        (rest, 30.0, 0.0),
        // Its root is out of the frame and its pose carries it back in.
        (thrown, -5.0, 0.6),
        // Its root is in the frame and its pose carries it out.
        (thrown, 0.0, 0.0),
    ] {
        let root = Affine3A::from_translation(Vec3::new(x, 0.0, z));
        scene.skinned_at(UNIT, Lod::Lod1, rig, root, &look, look.payload());
    }
    let pixels = frame_with(&gpu, &mut renderer, &scene, 0.0, &palettes)?;
    let stats = renderer.frame_stats();
    assert_eq!((stats.jobs, stats.culled_skinned), (2, 2), "{stats:?}");
    for (right, down, covered) in [(0, -19, true), (0, 19, true), (0, 0, false)] {
        assert_eq!(!clear(at(&pixels, right, down)), covered, "{right}, {down}");
    }
    Ok(())
}

mod baked;
use baked::panel;

fn panel_frame(
    gpu: &GpuCx<'_>,
    model: Model,
    enabled: bool,
    preset: Preset,
    bloom: bool,
) -> Result<Vec<[u8; 4]>, Error> {
    let mut setup = RenderSetup::default();
    setup.set_clear_color([0., 0., 0., 1.]);
    setup.set_lighting(&Lighting {
        ambient: [0.; 3],
        sun_intensity: 0.,
        ..Lighting::default()
    });
    setup.register_model(GROUND, model);
    if enabled {
        setup.set_emissive_material(GROUND);
    }
    setup.post.bloom = bloom.then(amper_render::BloomSettings::default);
    let mut scene = Scene::default();
    scene.mesh(GROUND, Affine3A::IDENTITY, &Look::default());
    let mut renderer = Renderer::new(gpu, FORMAT, preset, &setup)?;
    frame(gpu, &mut renderer, &scene, 0.)
}

// Average two interior strips or the clear area just beyond the right edge.
fn strip(pixels: &[[u8; 4]], x: i32) -> [f32; 3] {
    std::array::from_fn(|c| {
        let mut sum = 0;
        for dx in -2..=2 {
            for y in -8..8 {
                sum += at(pixels, x + dx, y)[c];
            }
        }
        sum as f32 / 80.
    })
}

#[test]
fn emission_color_strength_and_ldr_clamp() -> Result<(), Error> {
    let (device, queue) = device()?;
    let gpu = GpuCx::new(&device, &queue);
    let draw = |s| panel_frame(&gpu, panel(s), true, Preset::Medium, false).map(|p| strip(&p, 0));
    let [r, g, b] = draw(1.)?;
    assert!(
        (g - 64.).abs() < 4. && (r / g - 0.5).abs() < 0.04 && b < 2.,
        "{r} {g} {b}"
    );
    let doubled = draw(2.)?;
    assert!((doubled[1] / g - 2.).abs() < 0.08, "{doubled:?}");
    let bright = draw(64.)?;
    assert!(
        bright[0] > 250. && bright[1] > 250. && bright[2] < 2.,
        "{bright:?}"
    );
    Ok(())
}

#[test]
fn emission_texture_masks_the_surface() -> Result<(), Error> {
    use amper_assets::{Mip, Texture, TextureFormat, TextureRef, TextureUsage, Wrap};
    let (device, queue) = device()?;
    let gpu = GpuCx::new(&device, &queue);
    let mut model = panel(2.);
    model.materials[0].emissive_texture = Some(TextureRef {
        texture: 0,
        uv_set: 0,
        wrap: [Wrap::Clamp; 2],
        min_filter: None,
        mag_filter: None,
    });
    model.textures.push(Texture {
        name: "mask".into(),
        usage: TextureUsage::Color,
        format: TextureFormat::Rgba8Srgb,
        mips: vec![Mip {
            width: 8,
            height: 8,
            bytes: [vec![0; 16], vec![255; 16]].concat().repeat(8),
        }],
    });
    let pixels = panel_frame(&gpu, model, true, Preset::Medium, false)?;
    let left = strip(&pixels, -8)[1];
    let right = strip(&pixels, 8)[1];
    assert!(right > 110. && left < right * 0.05, "{left} {right}");
    Ok(())
}

#[test]
fn stock_ignores_emission_and_dark_materials_match() -> Result<(), Error> {
    let (device, queue) = device()?;
    let gpu = GpuCx::new(&device, &queue);
    let mut model = panel(64.);
    model.materials[0].base_color = [0.2, 0.4, 0.6, 1.];
    let stock = panel_frame(&gpu, model.clone(), false, Preset::Medium, false)?;
    model.materials[0].emissive = [0.; 3];
    let plain = panel_frame(&gpu, model.clone(), false, Preset::Medium, false)?;
    let opted = panel_frame(&gpu, model, true, Preset::Medium, false)?;
    assert!(strip(&plain, 0)[2] > 100.);
    for other in [&stock, &opted] {
        assert!(
            plain
                .iter()
                .flatten()
                .zip(other.iter().flatten())
                .all(|(a, b)| a.abs_diff(*b) <= 1)
        );
    }
    Ok(())
}

#[test]
fn emission_blooms_beyond_the_mesh() -> Result<(), Error> {
    let (device, queue) = device()?;
    let gpu = GpuCx::new(&device, &queue);
    let outside =
        |on| panel_frame(&gpu, panel(128.), true, Preset::High, on).map(|p| strip(&p, 20)[1]);
    let off = outside(false)?;
    let on = outside(true)?;
    assert!(on > off + 8., "{off} {on}");
    Ok(())
}

#[path = "scene_pixels/retarget.rs"]
mod retarget;

#[test]
fn character_edges_and_ground_shadow() -> Result<(), Error> {
    let (device, queue) = device()?;
    let gpu = GpuCx::new(&device, &queue);
    let draw = |edge: Option<[f32; 2]>, blob: bool, figure: bool| -> Result<_, Error> {
        let mut setup = RenderSetup::default();
        setup.preset = Preset::Medium;
        setup.set_lighting(&Lighting {
            sun_intensity: 0.,
            ambient: [0.5; 3],
            ..Default::default()
        });
        setup.register_model(GROUND, primitives::plane());
        setup.set_material_module(GROUND, primitives::lit_material_with(Accents::default()));
        let mut body = primitives::sphere(32, 16);
        body.materials.push(amper_assets::Material {
            shading: Default::default(),
            base_color: [0.13, 0.18, 0.24, 1.],
            name: String::new(),
            metallic: 0.,
            roughness: 1.,
            emissive: [0.; 3],
            emissive_strength: 1.,
            alpha: amper_assets::AlphaMode::Opaque,
            double_sided: false,
            base_color_texture: None,
            metallic_roughness_texture: None,
            normal_texture: None,
            lobes: Default::default(),
            normal_scale: 1.,
            occlusion_texture: None,
            occlusion_strength: 1.,
            emissive_texture: None,
        });
        body.meshes[0].primitives[0].material = Some(0);
        if figure {
            body.meshes.clear();
            for color in [
                [0.035, 0.07, 0.12, 1.],
                [0.07, 0.38, 0.44, 1.],
                [0.85, 0.48, 0.15, 1.],
            ] {
                let mut mat = body.materials[0].clone();
                mat.base_color = color;
                body.materials.push(mat);
            }
            let mut part = |center: Vec3, scale: Vec3, material| {
                let mut mesh = primitives::sphere(20, 12).meshes.remove(0);
                mesh.skinned = true;
                let primitive = &mut mesh.primitives[0];
                primitive.material = Some(material);
                for v in &mut primitive.vertices {
                    let local = Vec3::from_array(v.position) - Vec3::Y * 0.5;
                    let mut packed =
                        primitives::vertex(center + scale * local, (local / scale).normalize());
                    packed.weights = [255, 0, 0, 0];
                    *v = packed;
                }
                primitive.bounds.min = center - scale * 0.5;
                primitive.bounds.max = center + scale * 0.5;
                body.meshes.push(mesh);
            };
            part(Vec3::new(0., 0.95, 0.), Vec3::new(0.58, 0.71, 0.44), 2);
            part(Vec3::new(0., 1.45, 0.), Vec3::splat(0.47), 0);
            part(Vec3::new(0., 1.44, 0.16), Vec3::new(0.39, 0.14, 0.23), 3);
            for sign in [-1., 1.] {
                let limb = |x: f32, y, z| Vec3::new(sign * x, y, z);
                part(limb(0.34, 1.14, 0.), Vec3::splat(0.32), 0);
                part(limb(0.39, 0.86, 0.05), Vec3::new(0.22, 0.48, 0.23), 1);
                part(limb(0.39, 0.68, 0.11), Vec3::splat(0.23), 3);
                part(limb(0.16, 0.48, 0.), Vec3::new(0.25, 0.62, 0.26), 1);
                part(limb(0.18, 0.15, 0.07), Vec3::new(0.28, 0.31, 0.39), 0);
            }
        }
        setup.register_model(BALL, body);
        if let Some([rim, fresnel]) = edge {
            setup.set_character_shading(BALL, rim, fresnel);
        }
        let mut scene = ground(Look {
            color: [0.55; 3],
            ..Default::default()
        });
        let look = Look::default();
        let mut palettes = PaletteArena::new(1, 1);
        let foot = if figure { Vec3::Z * 0.63 } else { Vec3::ZERO };
        if figure {
            palettes.begin_frame();
            palettes.rig_mut(RigId(1)).unwrap()[0] = glam::Mat4::IDENTITY;
            let root = Affine3A::from_rotation_translation(
                Quat::from_rotation_x(-0.94) * Quat::from_rotation_y(0.36),
                foot + Vec3::Y * 0.4,
            );
            scene.skinned_at(BALL, Lod::Lod0, RigId(1), root, &look, look.payload());
        } else {
            scene.mesh(BALL, Affine3A::IDENTITY, &look);
        }
        if blob {
            setup.register_ground_shadow(CARD);
            scene.ground_shadow(CARD, foot, if figure { 0.56 } else { 0.9 }, 0.85);
        }
        let mut renderer = Renderer::new(&gpu, FORMAT, Preset::Medium, &setup)?;
        frame_with(&gpu, &mut renderer, &scene, 0., &palettes)
    };
    let before = draw(None, false, false)?;
    assert_eq!(before, draw(Some([0., 0.]), false, false)?);
    for edge in [[0.8, 0.], [0., 1.]] {
        let lit = draw(Some(edge), false, false)?;
        // The rim band, summed: a software rasterizer covers the last edge pixel with fewer
        // samples than a GPU, so one pixel alone gains as little as five levels.
        let band = |pixels: &[[u8; 4]]| -> i32 {
            (11..=15)
                .map(|x| at(pixels, x, 0)[..3].iter().sum::<i32>())
                .sum()
        };
        assert!(
            band(&lit) > band(&before) + 15,
            "{edge:?}: {} vs {}",
            band(&lit),
            band(&before)
        );
        assert_eq!(at(&lit, 0, 0), at(&before, 0, 0));
        assert_eq!(at(&lit, 22, 0), at(&before, 22, 0));
    }
    let after = draw(Some([0.65, 0.75]), true, false)?;
    assert!(at(&after, 18, 0)[0] < at(&before, 18, 0)[0] - 3);
    assert_eq!(at(&after, 30, 0), at(&before, 30, 0));
    let before = draw(None, false, true)?;
    let after = draw(Some([0.85, 0.7]), true, true)?;
    assert_eq!(before, draw(Some([0., 0.]), false, true)?);
    assert!(
        before
            .iter()
            .zip(&after)
            .filter(|(a, b)| a[0].abs_diff(b[0]) > 4)
            .count()
            > 100
    );
    if let Some(dir) = std::env::var_os("AMPER_CHARACTER_CAPTURES") {
        for (name, pixels) in [("before", before), ("after", after)] {
            let mut ppm = format!("P6\n{SIDE} {SIDE}\n255\n").into_bytes();
            for pixel in pixels {
                ppm.extend_from_slice(&pixel[..3]);
            }
            std::fs::write(std::path::Path::new(&dir).join(format!("{name}.ppm")), ppm)?;
        }
    }
    Ok(())
}

// The stand-in actor expands only the horizontal clip coordinate.
fn horizontal_outline(mut module: MaterialModule) -> MaterialModule {
    module.source.to_mut().push_str(
        r#"
        @vertex fn horizontal(v: Vertex) -> Fragment {
            var out = world_vertex(v);
            out.clip.x += 0.09375 * out.outline_normal.x * out.clip.w;
            return out;
        }
        @fragment fn ink() -> @location(0) vec4<f32> { return vec4(0.,1.,0.,1.); }
    "#,
    );
    let mut pass = MaterialPass::new(MaterialPhase::Outline, "horizontal", Some("ink"));
    pass.cull = Some(Face::Front);
    module.passes.push(pass);
    module
}

#[test]
fn outline_pixels_at_two_distances_and_sample_counts() -> Result<(), Error> {
    let (device, queue) = device()?;
    let gpu = GpuCx::new(&device, &queue);
    let projection = glam::Mat4::from_cols_array(&[
        2., 0., 0., 0., 0., 2., 0., 0., 0., 0., -1.01, -1., 0., 0., -0.101, 0.,
    ]);
    for preset in [Preset::Medium, Preset::High] {
        let mut setup = setup();
        setup.preset = preset;
        let material = primitives::unlit_material([1.; 3]);
        let disabled = material.clone().with_screen_outline(0., [0., 1., 0.]);
        assert_eq!(disabled.source, material.source);
        assert_eq!(disabled.passes, material.passes);
        for (mode, module) in [
            ("plain", material.clone()),
            ("before", horizontal_outline(material.clone())),
            ("after", material.with_screen_outline(3., [0., 1., 0.])),
        ] {
            setup.set_material_module(BALL, module);
            let mut renderer = Renderer::new(&gpu, FORMAT, preset, &setup)?;
            for distance in [2., 6.] {
                let mut scene = Scene::default();
                let red = Look {
                    color: RED,
                    ..Default::default()
                };
                scene.mesh(
                    BALL,
                    Affine3A::from_translation(Vec3::Y * (9.5 - distance)),
                    &red,
                );
                // A nearer opaque unit covers the right edge of the far sphere.
                scene.mesh(
                    GROUND,
                    Affine3A::from_scale_rotation_translation(
                        Vec3::splat(0.25),
                        Quat::IDENTITY,
                        Vec3::new(0.20, 8.8, 0.),
                    ),
                    &red,
                );
                let pixels = projected_frame::<SIDE>(
                    &gpu,
                    &mut renderer,
                    &scene,
                    0.,
                    &PaletteArena::new(0, 0),
                    projection,
                )?;
                if let Some(dir) = std::env::var_os("AMPER_OUTLINE_CAPTURE") {
                    let path = std::path::PathBuf::from(dir)
                        .join(format!("{mode}-{distance}m-{}x.ppm", preset.samples()));
                    let mut ppm = format!("P6\n{SIDE} {SIDE}\n255\n").into_bytes();
                    for pixel in &pixels {
                        ppm.extend_from_slice(&pixel[..3]);
                    }
                    std::fs::write(path, ppm)?;
                }
                let ink = |x, y| at(&pixels, x, y)[1] > 127;
                let left = (0..31).filter(|&x| ink(-x, 0)).count();
                let top = (0..31).filter(|&y| ink(0, -y)).count();
                eprintln!("{mode} {preset:?} {distance}m left {left} top {top}");
                if mode == "plain" {
                    assert_eq!((left, top), (0, 0));
                }
                if mode == "after" {
                    assert!((2..=4).contains(&left) && (2..=4).contains(&top));
                    for vertical in [false, true] {
                        let coverage: f32 = (1..31)
                            .map(|i| {
                                let (x, y) = if vertical { (0, -i) } else { (-i, 0) };
                                at(&pixels, x, y)[1] as f32 / 255.
                            })
                            .sum();
                        assert!(
                            (coverage * preset.scale() - 3.).abs() < 0.8,
                            "coverage {coverage}"
                        );
                    }
                    if preset.samples() == 4 {
                        assert!(
                            pixels
                                .iter()
                                .any(|&[_, g, b, _]| (1..255).contains(&g) && b > 0)
                        );
                    }
                    assert!((5..16).all(|x| at(&pixels, x, 0)[1] < 5));
                    assert_eq!(at(&pixels, 0, 0)[1], 0);
                }
            }
        }
    }
    Ok(())
}

fn team_panel(suffix: &str) -> Model {
    use amper_assets::{Mip, Texture, TextureFormat, TextureRef, TextureUsage, Wrap};
    let mut model = panel(1.);
    let mat = &mut model.materials[0];
    mat.name.push_str(suffix);
    mat.base_color = [0.5, 0.5, 0.5, 1.];
    mat.emissive = [0.25; 3];
    let atlas = TextureRef {
        texture: 0,
        uv_set: 0,
        wrap: [Wrap::Clamp; 2],
        min_filter: None,
        mag_filter: None,
    };
    mat.base_color_texture = Some(atlas);
    mat.emissive_texture = Some(TextureRef {
        texture: 1,
        ..atlas
    });
    for glow in [false, true] {
        let masked = glow == (suffix == "#team_mask_alpha");
        let row: Vec<_> = [128, 128, 128, 192, 192, 255, 255, 255]
            .into_iter()
            .flat_map(|a| [255, 255, 255, if masked { a } else { 255 }])
            .collect();
        model.textures.push(Texture {
            name: format!("atlas-{glow}"),
            usage: TextureUsage::Color,
            format: TextureFormat::Rgba8Srgb,
            mips: vec![Mip {
                width: 8,
                height: 8,
                bytes: row.repeat(8),
            }],
        });
    }
    model
}

#[test]
fn team_coverage_tints_base_and_glow_and_leaves_unmarked_frames_identical() -> Result<(), Error> {
    let (device, queue) = device()?;
    let gpu = GpuCx::new(&device, &queue);
    for (suffix, emissive) in [
        ("", false),
        ("", true),
        ("#team_alpha", false),
        ("#team_alpha", true),
        ("#team_mask_alpha", true),
    ] {
        let mut setup = RenderSetup::default();
        setup.register_model(GROUND, team_panel(suffix));
        if emissive {
            setup.set_emissive_material(GROUND);
        }
        let mut renderer = Renderer::new(&gpu, FORMAT, Preset::Medium, &setup)?;
        let mut draw = |color| {
            let mut scene = Scene::default();
            scene.mesh(
                GROUND,
                Affine3A::IDENTITY,
                &Look {
                    color,
                    ..Look::default()
                },
            );
            frame(&gpu, &mut renderer, &scene, 0.)
        };
        let neutral = draw([1.; 3])?;
        let red = draw(RED)?;
        let expected = if emissive { 191 } else { 128 };
        let white = at(&neutral, 10, 0);
        assert!((white[1] - expected).abs() <= 2, "{white:?}");
        if suffix.is_empty() {
            assert_eq!(red, neutral);
            if !emissive {
                // Original stock output for this main view with no point lights or rim.
                let mut original = MaterialModule::stock_opaque();
                original.source = r"
                    @fragment fn forward(v: Fragment) -> @location(0) vec4<f32> {
                        return textureSample(base_map, surface_sampler, v.uv) * surface.color;
                    }
                "
                .into();
                for pass in &mut original.passes {
                    pass.debug_terms = None;
                }
                setup.set_material_module(GROUND, original);
                let mut reference = Renderer::new(&gpu, FORMAT, Preset::Medium, &setup)?;
                let mut scene = Scene::default();
                scene.mesh(GROUND, Affine3A::IDENTITY, &Look::default());
                assert_eq!(red, frame(&gpu, &mut reference, &scene, 0.)?);
            }
            continue;
        }
        assert_eq!(at(&red, -10, 0), at(&neutral, -10, 0));
        let half = at(&red, 0, 0);
        assert!((half[1] * 2 - white[1]).abs() <= 4, "{half:?}");
        assert_eq!(at(&red, 10, 0), [white[0], 0, 0, white[3]]);
    }
    Ok(())
}

#[test]
fn team_colour_follows_skinned_instances_across_lods() -> Result<(), Error> {
    let (device, queue) = device()?;
    let gpu = GpuCx::new(&device, &queue);
    let mut model = team_panel("#team_alpha");
    model.meshes[0].skinned = true;
    for v in &mut model.meshes[0].primitives[0].vertices {
        v.weights = [255, 0, 0, 0];
    }
    let mut coarse = model.meshes[0].clone();
    coarse.lod = 1;
    model.meshes.push(coarse);
    let mut setup = RenderSetup::default();
    setup.register_model(UNIT, model);
    setup.set_character_shading(UNIT, 0.5, 0.25);
    let mut renderer = Renderer::new(&gpu, FORMAT, Preset::Medium, &setup)?;
    let rig = RigId(1);
    let mut palettes = PaletteArena::new(1, 1);
    palettes.begin_frame();
    palettes.rig_mut(rig).unwrap()[0] = glam::Mat4::IDENTITY;
    let mut scene = Scene::default();
    for (lod, x, color) in [(Lod::Lod0, -0.5, RED), (Lod::Lod1, 0.5, [0., 1., 0.])] {
        let look = Look {
            color,
            ..Look::default()
        };
        scene.skinned_at(
            UNIT,
            lod,
            rig,
            Affine3A::from_translation(Vec3::X * x),
            &look,
            look.payload(),
        );
    }
    let pixels = frame_with(&gpu, &mut renderer, &scene, 0., &palettes)?;
    let left = at(&pixels, -6, 0);
    let right = at(&pixels, 26, 0);
    assert!(
        left[0] > 120 && left[1] < 3 && right[1] > 120 && right[0] < 3,
        "{left:?} {right:?}"
    );
    Ok(())
}

#[test]
fn team_tint_outline_and_fresnel_survive_lod_switches() -> Result<(), Error> {
    let (device, queue) = device()?;
    let gpu = GpuCx::new(&device, &queue);
    let mut model = team_panel("#team_alpha");
    model.meshes = primitives::sphere(32, 16).meshes;
    let mut coarse = primitives::sphere(16, 8).meshes.remove(0);
    coarse.lod = 1;
    model.meshes.push(coarse);
    for mesh in &mut model.meshes {
        let part = &mut mesh.primitives[0];
        part.material = Some(0);
        for v in &mut part.vertices {
            v.uv = [60000, 32000];
        }
    }
    let mut setup = RenderSetup::default();
    setup.register_model(BALL, model);
    setup.set_material_module(
        BALL,
        MaterialModule::stock_opaque().with_screen_outline(3., [0., 1., 0.]),
    );
    setup.set_character_shading(BALL, 1., 1.);
    setup.set_clear_color([0., 0., 0., 1.]);
    let mut renderer = Renderer::new(&gpu, FORMAT, Preset::Medium, &setup)?;
    let mut scene = Scene::default();
    let look = Look {
        color: RED,
        ..Look::default()
    };
    let mut draw = |lod| -> Result<_, Error> {
        scene.clear();
        scene.mesh_with_payload(BALL, lod, Affine3A::IDENTITY, &look, look.payload());
        let pixels = frame(&gpu, &mut renderer, &scene, 0.)?;
        let center = at(&pixels, 0, 0);
        assert!(center[0] > 120 && center[1] < 2, "{center:?}");
        assert!(pixels.iter().any(|&[r, g, b, _]| g > 200 && r < 5 && b < 5));
        assert!(
            pixels
                .iter()
                .any(|&[r, g, b, _]| r > 150 && g > 3 && g == b)
        );
        Ok(pixels)
    };
    let fine = draw(Lod::Lod0)?;
    assert!(draw(Lod::Lod1)? != fine);
    assert!(draw(Lod::Lod0)? == fine);
    Ok(())
}

#[test]
fn image_curve_reference_and_exposure() -> Result<(), Error> {
    use amper_render::{AutoExposure, Tonemapper::*};
    let (device, queue) = device()?;
    let gpu = GpuCx::new(&device, &queue);
    for (curve, input, auto, expected) in [
        (Legacy, 0.18, None, 0.18),
        (Aces, 0.18, None, 0.266899),
        (Aces, 4., None, 0.973417),
        (AgX, 0.18, None, 0.214519),
        (AgX, 4., None, 0.860924),
        (Legacy, 1., Some(AutoExposure::default()), 0.18),
        (
            Legacy,
            1.,
            Some(AutoExposure {
                min_ev: -1.,
                ..Default::default()
            }),
            0.5,
        ),
    ] {
        let mut setup = RenderSetup::default();
        setup.set_clear_color([input, input, input, 1.]);
        setup.post.tonemapper = curve;
        setup.post.auto_exposure = auto;
        let mut renderer = Renderer::new(&gpu, FORMAT, Preset::High, &setup)?;
        let pixels = frame(&gpu, &mut renderer, &Scene::default(), 0.)?;
        let actual = pixels[0][0] as f32 / 255.;
        assert!(
            (actual - expected).abs() < 0.006,
            "{curve:?}({input}) = {actual}, expected {expected}"
        );
    }
    Ok(())
}

#[test]
fn image_grade_reload_preserves_last_good_strip() -> Result<(), Error> {
    use amper_client_core::DataPath;
    use amper_render::GradeLut;
    let (device, queue) = device()?;
    let gpu = GpuCx::new(&device, &queue);
    let solid = |rgb: &str| {
        GradeLut::from_cube(
            &DataPath::new("grade.cube"),
            format!("LUT_3D_SIZE 2\n{}", rgb.repeat(8)).as_bytes(),
        )
    };
    let mut setup = RenderSetup::default();
    setup.post.lut = Some(solid("1 0 0\n")?);
    let mut renderer = Renderer::new(&gpu, FORMAT, Preset::High, &setup)?;
    let scene = Scene::default();
    assert_eq!(frame(&gpu, &mut renderer, &scene, 0.)?[0], [255, 0, 0, 255]);
    renderer.update_grade_lut(&queue, &solid("0 1 0\n")?)?;
    assert!(
        renderer
            .update_grade_lut(&queue, &GradeLut::neutral_strip(3)?)
            .is_err()
    );
    assert_eq!(frame(&gpu, &mut renderer, &scene, 1.)?[0], [0, 255, 0, 255]);
    Ok(())
}

#[test]
fn image_bloom_preserves_dim_uniform_color() -> Result<(), Error> {
    let (device, queue) = device()?;
    let gpu = GpuCx::new(&device, &queue);
    let mut setup = RenderSetup::default();
    setup.set_clear_color([0.125, 0.25, 0.5, 1.]);
    setup.post.bloom = Some(amper_render::BloomSettings {
        intensity: 1.,
        ..Default::default()
    });
    let mut renderer = Renderer::new(&gpu, FORMAT, Preset::High, &setup)?;
    let pixels = frame(&gpu, &mut renderer, &Scene::default(), 0.)?;
    assert!(
        pixels
            .iter()
            .all(|p| p[0] == 32 && p[1] == 64 && p[2].abs_diff(128) <= 1)
    );
    Ok(())
}

#[test]
fn image_quarter_bloom_keeps_all_impulse_phases() -> Result<(), Error> {
    let (device, queue) = device()?;
    let gpu = GpuCx::new(&device, &queue);
    let mut setup = RenderSetup::default();
    setup.set_clear_color([0., 0., 0., 1.]);
    setup.register_model(GROUND, panel(16.));
    setup.set_emissive_material(GROUND);
    setup.post.bloom = Some(amper_render::BloomSettings {
        intensity: 1.,
        quarter_resolution: true,
        iterations: 1,
        ..Default::default()
    });
    let mut renderer = Renderer::new(&gpu, FORMAT, Preset::High, &setup)?;
    let pitch = 2. / SIDE as f32;
    for y in 0..4 {
        for x in 0..4 {
            let mut scene = Scene::default();
            let center = Vec3::new(x as f32 + 0.5, 0., y as f32 + 0.5) * pitch;
            scene.mesh(
                GROUND,
                Affine3A::from_translation(center) * Affine3A::from_scale(Vec3::splat(pitch)),
                &Look::default(),
            );
            let sum: u32 = frame(&gpu, &mut renderer, &scene, 0.)?
                .iter()
                .map(|p| p[1] as u32)
                .sum();
            assert!(
                sum.abs_diff(4 * 255) < 32,
                "phase {x},{y} integrated green {sum}"
            );
        }
    }
    Ok(())
}

#[test]
fn image_agx_primary_colors_and_reduced_presets() -> Result<(), Error> {
    use amper_render::{AutoExposure, Tonemapper};
    let (device, queue) = device()?;
    let gpu = GpuCx::new(&device, &queue);
    for (channel, expected) in [[183, 10, 10], [20, 170, 20], [20, 20, 170]]
        .into_iter()
        .enumerate()
    {
        let mut setup = RenderSetup::default();
        let mut src = [0., 0., 0., 1.];
        src[channel] = 1.;
        setup.set_clear_color(src);
        setup.post.tonemapper = Tonemapper::AgX;
        let mut renderer = Renderer::new(&gpu, FORMAT, Preset::High, &setup)?;
        let p = frame(&gpu, &mut renderer, &Scene::default(), 0.)?[0];
        assert!(
            p.into_iter().zip(expected).all(|(x, y)| x.abs_diff(y) <= 2),
            "{p:?}"
        );
    }
    for (preset, expected) in [(Preset::Medium, 46), (Preset::Mobile, 255)] {
        let mut setup = RenderSetup::default();
        setup.set_clear_color([1.; 4]);
        setup.post.auto_exposure = Some(AutoExposure::default());
        let mut renderer = Renderer::new(&gpu, FORMAT, preset, &setup)?;
        let p = frame(&gpu, &mut renderer, &Scene::default(), 0.)?[0];
        assert!(p[0].abs_diff(expected) <= 2, "{preset:?} {p:?}");
    }
    Ok(())
}

#[test]
fn image_slow_meter_keeps_sub_quantum_changes() -> Result<(), Error> {
    let (device, queue) = device()?;
    let gpu = GpuCx::new(&device, &queue);
    let mut setup = RenderSetup::default();
    setup.set_clear_color([0.25, 0.25, 0.25, 1.]);
    let mut white = panel(1.);
    white.materials[0].emissive = [0.5; 3];
    setup.register_model(GROUND, white);
    setup.set_emissive_material(GROUND);
    setup.post.auto_exposure = Some(amper_render::AutoExposure {
        speed: 0.01,
        ..Default::default()
    });
    setup.post.exposure_ev = 1.;
    let mut renderer = Renderer::new(&gpu, FORMAT, Preset::High, &setup)?;
    frame(&gpu, &mut renderer, &Scene::default(), 0.)?;
    let scene = ground(Look::default());
    let mut last = 0;
    for i in 1..=90 {
        last = frame(&gpu, &mut renderer, &scene, i as f64 / 60.)?[0][0];
    }
    // One stop toward the new target with a 100-second time constant.
    let expected = 181.7151; // 255 × 0.72 × 2^(exp(-0.015) - 1)
    assert!((last as f32 - expected).abs() < 0.8, "{last} vs {expected}");
    Ok(())
}

#[test]
fn image_fragment_meter_matches_compute_on_ldr() -> Result<(), Error> {
    let render = |limits| -> Result<u8, Error> {
        let (device, queue) = device_with_limits(limits)?;
        let gpu = GpuCx::new(&device, &queue);
        let mut setup = RenderSetup::default();
        setup.set_clear_color([0.4, 0.4, 0.4, 1.]);
        setup.post.auto_exposure = Some(Default::default());
        let mut renderer = Renderer::new(&gpu, FORMAT, Preset::Medium, &setup)?;
        Ok(frame(&gpu, &mut renderer, &Scene::default(), 0.)?[0][0])
    };
    let compute = render(Limits::downlevel_defaults())?;
    let fragment = render(Limits::downlevel_webgl2_defaults())?;
    assert!(compute.abs_diff(fragment) <= 2, "{compute} {fragment}");
    Ok(())
}

#[test]
fn image_meter_reads_only_the_clipped_view() -> Result<(), Error> {
    let render = |limits, clip| -> Result<u8, Error> {
        let (device, queue) = device_with_limits(limits)?;
        let gpu = GpuCx::new(&device, &queue);
        let mut setup = RenderSetup::default();
        setup.set_clear_color([0., 0., 0., 1.]);
        setup.set_lighting(&Lighting {
            sun_intensity: 0.,
            ambient: [0.; 3],
            ..Lighting::default()
        });
        let mut glowing = panel(1.);
        glowing.materials[0].emissive = [0.5; 3];
        setup.register_model(GROUND, glowing);
        setup.set_emissive_material(GROUND);
        setup.post.auto_exposure = Some(Default::default());
        let mut renderer = Renderer::new(&gpu, FORMAT, Preset::Medium, &setup)?;
        let mut scene = ground(Look::default());
        scene.viewport_clip = clip;
        let pixels = frame(&gpu, &mut renderer, &scene, 0.)?;
        Ok(pixels[pixels.len() - 1][0])
    };
    // A corner of the view, away from the origin in both directions.
    let corner = Some([0.75, 0.5, 1., 1.]);
    for limits in [
        Limits::downlevel_defaults(),
        Limits::downlevel_webgl2_defaults(),
    ] {
        let whole = render(limits.clone(), None)?;
        assert!(
            whole.abs_diff(46) <= 2,
            "the panel meets middle grey: {whole}"
        );
        let full_clip = render(limits.clone(), Some([0., 0., 1., 1.]))?;
        assert_eq!(full_clip, whole);
        let clipped = render(limits, corner)?;
        assert!(clipped.abs_diff(whole) <= 1, "{clipped} {whole}");
    }
    Ok(())
}

#[test]
fn stylized_golden() -> Result<(), Error> {
    let (device, queue) = device()?;
    let gpu = GpuCx::new(&device, &queue);
    let mut model = panel(64.);
    model.materials[0].base_color = [1., 0., 1., 1.];
    let pixels = panel_frame(&gpu, model, false, Preset::Medium, false)?;
    // Captured before adding the PBR shader. Include the silhouette and post pass.
    let golden = include_bytes!("golden/stylized.rgba");
    assert_eq!(pixels.as_flattened(), golden.as_slice());
    Ok(())
}

fn pbr_panel(gpu: &GpuCx<'_>, model: Model, sky: f32, sun: f32) -> Result<Vec<[u8; 4]>, Error> {
    let mut setup = RenderSetup::default();
    setup.set_lighting(&Lighting {
        ambient: [sky; 3],
        sun_intensity: sun,
        ..Lighting::default()
    });
    setup.register_model(GROUND, model);
    let mut renderer = Renderer::new(gpu, FORMAT, Preset::Medium, &setup)?;
    frame(gpu, &mut renderer, &ground(Look::default()), 0.)
}

// Undo the display transfer before comparing energy in linear byte units.
#[expect(
    clippy::disallowed_methods,
    reason = "reference sRGB decode for GPU readback outside simulation"
)]
fn linear_strip(pixels: &[[u8; 4]], x: i32) -> [f32; 3] {
    strip(pixels, x).map(|byte| {
        let c = byte / 255.;
        255. * if c <= 0.04045 {
            c / 12.92
        } else {
            ((c + 0.055) / 1.055).powf(2.4)
        }
    })
}

#[test]
fn pbr_white_furnace() -> Result<(), Error> {
    let (device, queue) = device()?;
    let gpu = GpuCx::new(&device, &queue);
    // Half intensity leaves headroom to detect excess energy on the LDR target.
    for sky in [1., 0.5] {
        for metallic in [0., 0.5, 1.] {
            for roughness in [0., 0.5, 1.] {
                let mut model = panel(0.);
                let m = &mut model.materials[0];
                m.shading = amper_assets::Shading::Pbr;
                m.base_color = [1.; 4];
                m.metallic = metallic;
                m.roughness = roughness;
                // Octahedral +Y and a grazing normal about six degrees above +X.
                for normal in [[0, 32767], [29490, 3277]] {
                    for vertex in &mut model.meshes[0].primitives[0].vertices {
                        vertex.normal = normal;
                    }
                    let pixels = pbr_panel(&gpu, model.clone(), sky, 0.)?;
                    for channel in linear_strip(&pixels, 0) {
                        let energy = channel / (255. * sky);
                        assert!(
                            (energy - 1.).abs() <= 0.02,
                            "metallic {metallic}, roughness {roughness}, sky {sky}, normal {normal:?}, energy {energy}"
                        );
                    }
                }
            }
        }
    }
    Ok(())
}

fn packed_panel() -> Model {
    use amper_assets::{Mip, Shading, Texture, TextureFormat, TextureRef, TextureUsage, Wrap};
    let mut model = panel(1.);
    let mut map = |usage, rgba: [u8; 4]| {
        let texture = model.textures.len() as u32;
        model.textures.push(Texture {
            name: String::new(),
            usage,
            format: if usage == TextureUsage::Color {
                TextureFormat::Rgba8Srgb
            } else {
                TextureFormat::Rgba8
            },
            mips: vec![Mip {
                width: 1,
                height: 1,
                bytes: rgba.to_vec(),
            }],
        });
        Some(TextureRef {
            texture,
            uv_set: 0,
            wrap: [Wrap::Repeat; 2],
            min_filter: None,
            mag_filter: None,
        })
    };
    let m = &mut model.materials[0];
    m.shading = Shading::Pbr;
    m.base_color = [1.; 4];
    m.metallic = 1.;
    m.base_color_texture = map(TextureUsage::Color, [255, 0, 0, 255]);
    m.metallic_roughness_texture = map(TextureUsage::Data, [0, 255, 255, 255]);
    m.occlusion_texture = map(TextureUsage::Data, [128, 0, 0, 255]);
    m.emissive_texture = map(TextureUsage::Color, [0, 128, 0, 255]);
    model
}

#[test]
fn pbr_baked_ao_and_metal_fraction() -> Result<(), Error> {
    let (device, queue) = device()?;
    let gpu = GpuCx::new(&device, &queue);
    let (_, zero, lit) = baked::setup(Preset::Medium, 0)?;
    // The probe grid contributes 0.5 red at the origin. Measure the gain
    // after removing sky, emission and direct lighting in linear space.
    for (rough, metal, ao) in [(255, 0, 255), (128, 128, 255), (128, 128, 128), (255, 0, 0)] {
        let mut model = packed_panel();
        model.textures[1].mips[0].bytes[1..3].copy_from_slice(&[rough, metal]);
        model.textures[2].mips[0].bytes[0] = ao;
        let mut setup = RenderSetup::default();
        setup.preset = Preset::Medium;
        setup.set_lighting(&Lighting {
            sun_intensity: 0.,
            ambient: [0.; 3],
            ..Lighting::default()
        });
        setup.register_model(GROUND, model);
        let mut renderer = Renderer::new(&gpu, FORMAT, Preset::Medium, &setup)?;
        let mut scene = ground(Look::default());
        let mut sample = |bake| -> Result<f32, Error> {
            scene.baked_gi = Some(bake);
            Ok(linear_strip(&frame(&gpu, &mut renderer, &scene, 0.)?, 0)[0])
        };
        let gain = sample(lit.clone())? - sample(zero.clone())?;
        let expected = 0.5 * 0.96 * f32::from(255 - metal) * f32::from(ao) / 255.;
        assert!(
            (gain - expected).abs() < 3.,
            "{rough} {metal} {ao}: {gain} vs {expected}"
        );
    }
    Ok(())
}

#[test]
fn pbr_uses_packed_channels_and_independent_emission() -> Result<(), Error> {
    let (device, queue) = device()?;
    let gpu = GpuCx::new(&device, &queue);
    let mut model = packed_panel();
    let [r, g, b] = linear_strip(&pbr_panel(&gpu, model.clone(), 1., 0.)?, 0);
    assert!(
        (r - 128.).abs() < 4. && (g - 13.76).abs() < 2. && b < 2.,
        "{r} {g} {b}"
    );
    let direct = linear_strip(&pbr_panel(&gpu, model.clone(), 0., 1.)?, 0);
    assert!(
        (direct[0] - 255. / (4. * std::f32::consts::PI)).abs() < 3.,
        "{direct:?}"
    );
    model.textures[1].mips[0].bytes[1] = 128;
    let glossy = linear_strip(&pbr_panel(&gpu, model.clone(), 0., 1.)?, 0);
    assert!(glossy[0] > 200., "{glossy:?}");
    model.textures[1].mips[0].bytes[2] = 0;
    let dielectric = linear_strip(&pbr_panel(&gpu, model, 0., 1.)?, 0);
    assert!(dielectric[0] < 130. && dielectric[2] > 5., "{dielectric:?}");
    Ok(())
}

#[test]
fn pbr_normal_uses_its_own_uv_wrap_and_scale() -> Result<(), Error> {
    use amper_assets::{
        Filter, Mip, Shading, Texture, TextureFormat, TextureRef, TextureUsage, Wrap,
    };
    let (device, queue) = device()?;
    let gpu = GpuCx::new(&device, &queue);
    let mut model = panel(0.);
    let primitive = &mut model.meshes[0].primitives[0];
    primitive.uv1 = Some(vec![[1.25, 0.]; primitive.vertices.len()]);
    let m = &mut model.materials[0];
    m.shading = Shading::Pbr;
    m.base_color = [1.; 4];
    m.normal_texture = Some(TextureRef {
        texture: 0,
        uv_set: 1,
        wrap: [Wrap::Clamp; 2],
        min_filter: Some(Filter::Nearest),
        mag_filter: Some(Filter::Nearest),
    });
    model.textures.push(Texture {
        name: String::new(),
        usage: TextureUsage::Normal,
        format: TextureFormat::Rgba8,
        mips: vec![Mip {
            width: 2,
            height: 1,
            bytes: vec![128, 128, 255, 255, 255, 128, 150, 255],
        }],
    });
    let tilted = linear_strip(&pbr_panel(&gpu, model.clone(), 0., 1.)?, 0)[0];
    model.materials[0].normal_scale = 0.;
    let flat = linear_strip(&pbr_panel(&gpu, model.clone(), 0., 1.)?, 0)[0];
    model.materials[0].normal_scale = 1.;
    model.materials[0].normal_texture.as_mut().unwrap().wrap = [Wrap::Repeat; 2];
    let repeated = linear_strip(&pbr_panel(&gpu, model.clone(), 0., 1.)?, 0)[0];
    assert!(
        flat > 70. && tilted < 20. && (flat - repeated).abs() < 2.,
        "{flat} {tilted} {repeated}"
    );
    // Clamping to 1 before wrapping also picks the first texel at 1.25.
    let primitive = &mut model.meshes[0].primitives[0];
    primitive.uv1.as_mut().unwrap().fill([1.75, 0.]);
    let second = linear_strip(&pbr_panel(&gpu, model, 0., 1.)?, 0)[0];
    assert!((tilted - second).abs() < 2., "{tilted} {second}");
    Ok(())
}

#[test]
fn mixed_shading_shares_pipelines_and_reflects_the_sky() -> Result<(), Error> {
    use amper_render::{LightingFrame, pipeline_stats::PipelineCollector};
    let (device, queue) = device()?;
    let gpu = GpuCx::new(&device, &queue);
    let render = |pbr: bool, roughness: f32| -> Result<_, Error> {
        let mut setup = RenderSetup::default();
        let mut sky = LightingFrame::default();
        sky.sh[0] = Vec3::splat(0.4);
        sky.sh[1] = Vec3::new(0.3, 0., -0.3);
        setup.frame_inputs.lighting = Some(sky);
        setup.register_model(BALL, panel(0.));
        let mut model = panel(0.);
        let m = &mut model.materials[0];
        m.base_color = [1.; 4];
        m.metallic = 1.;
        m.roughness = roughness;
        if pbr {
            m.shading = amper_assets::Shading::Pbr;
        }
        setup.register_model(GROUND, model);
        let collector = PipelineCollector::default();
        let mut renderer = Renderer::new_with_quality_and_collector(
            &gpu,
            FORMAT,
            Preset::Medium,
            &setup,
            None,
            collector.clone(),
        )?;
        let pixels = frame(&gpu, &mut renderer, &ground(Look::default()), 0.)?;
        Ok((collector.counts(), linear_strip(&pixels, 0)))
    };
    let (plain, _) = render(false, 0.)?;
    let (mixed, smooth) = render(true, 0.)?;
    let (_, rough) = render(true, 1.)?;
    assert_eq!(plain, mixed);
    assert!(
        smooth[0] > rough[0] && smooth[2] < rough[2],
        "{smooth:?} {rough:?}"
    );
    Ok(())
}

#[test]
fn pbr_box_probe_selects_roughness_mips_and_fades_to_sky() -> Result<(), Error> {
    use amper_render::{ProbeBox, ReflectionProbe};

    let (device, queue) = device()?;
    let gpu = GpuCx::new(&device, &queue);
    let bounds = ProbeBox {
        center: Vec3::ZERO,
        half_extent: Vec3::new(0.5, 1., 1.),
        blend: 0.25,
        resolution: 2,
    };
    // Six red 2x2 faces and six green 1x1 faces in RGBA16F.
    let mut faces = [0, 60, 0, 0, 0, 0, 0, 60].repeat(24);
    faces.extend([0, 0, 0, 60, 0, 0, 0, 60].repeat(6));
    let probe = ReflectionProbe::decode(&bounds.encode(&faces)?)?;
    let draw = |roughness| {
        let mut setup = RenderSetup::default();
        setup.set_lighting(&Lighting {
            ambient: [0., 0., 1.],
            sun_intensity: 0.,
            ..Lighting::default()
        });
        setup.pbr_probes[2] = Some(probe.clone());
        let mut model = panel(0.);
        let m = &mut model.materials[0];
        m.shading = amper_assets::Shading::Pbr;
        m.base_color = [1.; 4];
        m.metallic = 1.;
        m.roughness = roughness;
        setup.register_model(GROUND, model);
        let mut renderer = Renderer::new(&gpu, FORMAT, Preset::Medium, &setup)?;
        frame(&gpu, &mut renderer, &ground(Look::default()), 0.)
    };
    let smooth = draw(0.)?;
    let rough = draw(1.)?;
    let red = linear_strip(&smooth, 0);
    let green = linear_strip(&rough, 0);
    let blend = linear_strip(&rough, 11);
    let sky = linear_strip(&rough, 22);
    assert!(red[0] > 230. && red[1] < 20., "{red:?}");
    assert!(green[1] > 250. && green[0] < 2., "{green:?}");
    assert!(blend[1] > 90. && blend[2] > 90., "{blend:?}");
    assert!(sky[2] > 250. && sky[1] < 2., "{sky:?}");
    Ok(())
}

#[test]
fn pbr_projects_off_center_and_normalizes_overlapping_boxes() -> Result<(), Error> {
    use amper_render::{ProbeBox, ReflectionProbe};

    // A vertical ray near the right wall hits +X in the offset capture.
    // A centered capture sees +Y at the same point.
    let bounds = ProbeBox {
        center: Vec3::new(-4., 0., 0.),
        half_extent: Vec3::new(6., 0.5, 1.),
        blend: 0.,
        resolution: 2,
    };
    let mut faces = Vec::new();
    for pixels in [4, 1] {
        for rgb in [
            [60, 0, 0],
            [0, 0, 60],
            [0, 60, 0],
            [60, 60, 0],
            [60, 0, 60],
            [0, 60, 60],
        ] {
            let [r, g, b] = rgb;
            faces.extend([0, r, 0, g, 0, b, 0, 60].repeat(pixels));
        }
    }
    let offset = ReflectionProbe::decode(&bounds.encode(&faces)?)?;
    let centered = ReflectionProbe::decode(
        &ProbeBox {
            center: Vec3::ZERO,
            ..bounds
        }
        .encode(&faces)?,
    )?;
    let mut setup = RenderSetup::default();
    let before = setup.presentation_copy_bytes();
    setup.pbr_probes[0] = Some(offset.clone());
    setup.pbr_probes[1] = Some(offset);
    assert_eq!(setup.presentation_copy_bytes(), before + faces.len());
    setup.pbr_probes[1] = Some(centered);
    assert_eq!(setup.presentation_copy_bytes(), before + 2 * faces.len());

    let (device, queue) = device()?;
    let gpu = GpuCx::new(&device, &queue);
    setup.set_lighting(&Lighting {
        sun_intensity: 0.,
        ambient: [0.; 3],
        ..Lighting::default()
    });
    let mut model = panel(0.);
    let m = &mut model.materials[0];
    m.shading = amper_assets::Shading::Pbr;
    m.base_color = [1.; 4];
    m.metallic = 1.;
    m.roughness = 0.;
    setup.register_model(GROUND, model);
    let draw = |setup: &RenderSetup| -> Result<_, Error> {
        let mut renderer = Renderer::new(&gpu, FORMAT, Preset::Medium, setup)?;
        let pixels = frame(&gpu, &mut renderer, &ground(Look::default()), 0.)?;
        Ok(at(&pixels, 0, 0))
    };
    let mixed = draw(&setup)?;
    // sRGB display code for 50% linear radiance is 188.
    assert!(
        mixed[0].abs_diff(188) < 5 && mixed[1].abs_diff(188) < 5 && mixed[2] < 5,
        "{mixed:?}"
    );
    setup.pbr_probes[1] = None;
    let projected = draw(&setup)?;
    assert!(projected[0] > 250 && projected[1] < 5, "{projected:?}");
    Ok(())
}

#[test]
fn sky_chrome_horizon_and_day_sequence() -> Result<(), Error> {
    use amper_render::{FrameInputs, LightingFrame, sky};
    let (device, queue) = device()?;
    let gpu = GpuCx::new(&device, &queue);
    let source = sky::Sky::default().load(|_| unreachable!())?;
    for preset in [Preset::Medium, Preset::Mobile] {
        let mut setup = RenderSetup::default();
        let mut ball = primitives::sphere(64, 32);
        ball.materials = panel(0.).materials;
        ball.meshes[0].primitives[0].material = Some(0);
        let m = &mut ball.materials[0];
        m.shading = amper_assets::Shading::Pbr;
        m.base_color = [1.; 4];
        m.metallic = 1.;
        m.roughness = 0.03;
        setup.register_model(BALL, ball);
        let mut renderer = Renderer::new(&gpu, FORMAT, preset, &setup)?;
        let mut sequence = vec![];
        for hour in [12., 6., 0.] {
            let mut scene = Scene::default();
            scene.mesh(
                BALL,
                Affine3A::from_translation(-Vec3::Y * 0.5),
                &Look::default(),
            );
            scene.set_sky(&source);
            let mut lighting = LightingFrame::default();
            lighting.sun.color = Vec3::ONE;
            sky::SkyAsset {
                sky: sky::Sky::default(),
                hour: Some(hour as u8),
            }
            .apply_hour(&mut lighting.sun);
            let eye = Vec3::Z * 2.;
            let view = rh::view::look_at_mat4(eye, Vec3::ZERO, Vec3::Y);
            scene.set_frame_inputs(FrameInputs {
                eye: Some(eye),
                view: Some(view),
                lighting: Some(lighting),
                ..Default::default()
            });
            let proj = rh::proj::directx::perspective(0.9, 1., 0.1, 12.)
                * view
                * rh::view::look_at_mat4(Vec3::Y * 10., Vec3::ZERO, Vec3::NEG_Z).inverse();
            let mut pixels = vec![];
            for i in 0..6 {
                pixels = projected_frame::<SIDE>(
                    &gpu,
                    &mut renderer,
                    &scene,
                    i as f64,
                    &PaletteArena::new(0, 0),
                    proj,
                )?;
            }
            let prep = renderer
                .frame_stats()
                .cpu_ms(amper_render::pipeline_stats::FrameStage::Prep);
            eprintln!("Final face CPU prep {prep} ms");
            assert!(prep.is_finite() && prep < if cfg!(debug_assertions) { 100. } else { 16.67 });
            // Average two rows straddling the horizon, away from the silhouette.
            let strip = |x| -> [i32; 3] {
                let mut total = [0; 3];
                for dx in -2..=2 {
                    for y in [-1, 0] {
                        let pixel = at(&pixels, x + dx, y);
                        for (sum, c) in total.iter_mut().zip(pixel) {
                            *sum += c
                        }
                    }
                }
                total.map(|v| v / 10)
            };
            let horizon = strip(27);
            let chrome = strip(0);
            eprintln!("{preset:?} {hour} {horizon:?} {chrome:?}");

            sequence.push(horizon);
            if let Ok(dir) = std::env::var("AMPER_SKY_CAPTURE") {
                let file = std::fs::File::create(format!("{dir}/{preset:?}-{hour}.png"))?;
                let mut encoder = png::Encoder::new(file, SIDE, SIDE);
                encoder.set_color(png::ColorType::Rgba);
                encoder
                    .write_header()?
                    .write_image_data(bytemuck::cast_slice(&pixels))?;
            }
            assert!((0..3).all(|c| (chrome[c] - horizon[c]).abs() < 55));
            if hour == 12. {
                // Check that the sphere reflects the lower hemisphere.
                assert!(at(&pixels, 0, 9)[2] + 35 < horizon[2]);
                amper_render::environment::Effects {
                    reflected_light: false,
                    ..Default::default()
                }
                .apply(&mut scene, [1.; 3]);
                let dark = projected_frame::<SIDE>(
                    &gpu,
                    &mut renderer,
                    &scene,
                    6.,
                    &PaletteArena::new(0, 0),
                    proj,
                )?;
                assert!(at(&dark, 0, 0)[2] + 35 < chrome[2]);
                assert_eq!(at(&dark, 27, 0), at(&pixels, 27, 0));
            }
        }
        assert!(sequence[0][2] > sequence[2][2] + 80);
        assert!(sequence[1][0] > sequence[1][2] + 20);
    }
    Ok(())
}

#[test]
fn sky_survives_preview_presentation() -> Result<(), Error> {
    use amper_render::{TargetFrame, TargetView, sky};
    let (device, queue) = device()?;
    let gpu = GpuCx::new(&device, &queue);
    let mut renderer = Renderer::new(&gpu, FORMAT, Preset::Medium, &RenderSetup::default())?;
    let mut target = renderer.create_target(&gpu, [SIDE; 2])?;
    let mut scene = Scene::default();
    scene.set_sky(&sky::Sky::default().load(|_| unreachable!())?);
    let mut encoder = device.create_command_encoder(&Default::default());
    let draws = renderer.encode_target(
        &gpu,
        &mut encoder,
        &mut target,
        &TargetFrame {
            view: TargetView {
                view: glam::Mat4::IDENTITY,
                projection: rh::proj::directx::perspective(0.9, 1., 0.1, 100.),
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
    assert_eq!(draws, 2);
    let buffer = device.create_buffer(&BufferDescriptor {
        label: Some("preview sky readback"),
        size: 256,
        usage: BufferUsages::COPY_DST | BufferUsages::MAP_READ,
        mapped_at_creation: false,
    });
    encoder.copy_texture_to_buffer(
        target.color().texture().as_image_copy(),
        TexelCopyBufferInfo {
            buffer: &buffer,
            layout: TexelCopyBufferLayout::default(),
        },
        Extent3d {
            width: 1,
            height: 1,
            depth_or_array_layers: 1,
        },
    );
    let submission = queue.submit([encoder.finish()]);
    let slice = buffer.slice(..);
    let (tx, rx) = std::sync::mpsc::sync_channel(1);
    slice.map_async(MapMode::Read, move |r| {
        let _ = tx.send(r);
    });
    let deadline = std::time::Duration::from_secs(60);
    device.poll(PollType::Wait {
        submission_index: Some(submission),
        timeout: Some(deadline),
    })?;
    rx.recv_timeout(deadline)??;
    let pixel = slice.get_mapped_range()?;
    assert_eq!(pixel[3], 255);
    assert!(pixel[2] > 0);
    Ok(())
}

#[test]
fn pbr_lobes_rotate_and_diffuse_wax() -> Result<(), Error> {
    lobe_frames(false)
}
#[test]
#[ignore = "real time, run on an idle adapter"]
fn pbr_lobes_frame_time() -> Result<(), Error> {
    lobe_frames(true)
}

fn lobe_frames(measure: bool) -> Result<(), Error> {
    use amper_assets::{Lobes, Material, Shading};
    let (device, queue) = device()?;
    let gpu = GpuCx::new(&device, &queue);
    let render = |name: &str, lobes: Lobes, candle: bool, preset: Preset| -> Result<_, Error> {
        let mut setup = RenderSetup::default();
        let mut model = if candle {
            primitives::cylinder(64)
        } else {
            primitives::sphere(64, 32)
        };
        model.meshes[0].primitives[0].material = Some(0);
        model.materials.push(Material {
            shading: Shading::Pbr,
            lobes,
            metallic: 0.,
            roughness: 0.46,
            base_color: if candle {
                [0.9, 0.65, 0.38, 1.]
            } else {
                [0.12, 0.18, 0.26, 1.]
            },
            ..Default::default()
        });
        if measure {
            // Orient the sphere's latitude lines like the reference UV sphere.
            for v in &mut model.meshes[0].primitives[0].vertices {
                let [x, y, _] = v.position;
                let t = Vec3::new(y - 0.5, -x, 0.)
                    .try_normalize()
                    .unwrap_or(Vec3::X);
                v.tangent = primitives::vertex(Vec3::ZERO, t).normal;
                v.tangent[1] &= !1;
            }
            let m = &mut model.materials[0];
            m.base_color = match name {
                "paint" => [0.55, 0.018, 0.012, 1.],
                "metal" => [0.62, 0.65, 0.71, 1.],
                _ => [0.72, 0.31, 0.19, 1.],
            };
            m.metallic = match name {
                "paint" => 0.5,
                "metal" => 1.,
                _ => 0.,
            };
            m.roughness = if name == "metal" { 0.35 } else { 0.46 };
        }
        if name == "mapped" || name == "coat_map" {
            use amper_assets::{Mip, Texture, TextureFormat, TextureRef, TextureUsage, Wrap};
            model.textures.push(Texture {
                name: "tilted base".into(),
                usage: TextureUsage::Data,
                format: TextureFormat::Rgba8,
                mips: vec![Mip {
                    width: 1,
                    height: 1,
                    bytes: vec![55, 125, 232, 255],
                }],
            });
            if name == "coat_map" {
                model.materials[0].lobes.packed_coat = true;
                model.textures[0].mips[0].bytes = vec![128, 128, 90, 155];
            }
            model.materials[0].normal_texture = Some(TextureRef {
                texture: 0,
                uv_set: 0,
                wrap: [Wrap::Repeat; 2],
                min_filter: None,
                mag_filter: None,
            });
        }
        setup.register_model(BALL, model);
        if candle {
            for (id, emissive) in [(CARD, [1., 0.45, 0.08]), (UNIT, [0.; 3])] {
                let mut part = primitives::sphere(16, 8);
                part.meshes[0].primitives[0].material = Some(0);
                part.materials.push(Material {
                    shading: Shading::Pbr,
                    base_color: [0.01, 0.005, 0.001, 1.],
                    emissive,
                    ..Default::default()
                });
                setup.register_model(id, part);
            }
        }
        setup.set_lighting(
            &Lighting {
                ambient: if measure { [0.; 3] } else { [0.04; 3] },
                // Match the reference diffuse white level. Our direct BRDF
                // divides irradiance by pi. Exclude different sky reflections.
                sun_intensity: if measure { std::f32::consts::TAU } else { 2. },
                ..Default::default()
            }
            .sun_toward(if candle {
                Vec3::new(1., -0.5, 0.)
            } else {
                Vec3::new(0.45, 1., 0.2)
            }),
        );
        let white = (name == "coat_map")
            .then(|| setup.register_material_variant(amper_render::MaterialVariant::default()));
        let mut renderer = Renderer::new(&gpu, FORMAT, preset, &setup)?;
        let draw = |renderer: &mut Renderer, angle, variant| {
            let mut scene = Scene::default();
            let transform = if candle {
                Affine3A::from_scale_rotation_translation(
                    Vec3::new(0.8, 1.25, 0.8),
                    Quat::from_rotation_x(std::f32::consts::FRAC_PI_2),
                    Vec3::new(0., 0., -0.4),
                )
            } else {
                Affine3A::from_scale_rotation_translation(
                    Vec3::splat(1.7),
                    Quat::from_rotation_y(angle),
                    Vec3::ZERO,
                )
            };
            let look = Look::default();
            scene.mesh_variant(BALL, Lod::Lod0, transform, &look, look.payload(), variant);
            if candle {
                for (id, width, height, z) in
                    [(UNIT, 0.045, 0.24, -0.47), (CARD, 0.145, 0.34, -0.71)]
                {
                    scene.mesh(
                        id,
                        Affine3A::from_scale_rotation_translation(
                            Vec3::new(width, width, height),
                            Quat::IDENTITY,
                            Vec3::new(0., 0., z),
                        ),
                        &Look::default(),
                    );
                }
                scene.light(amper_render::PointLight {
                    position: Vec3::new(0., -0.15, -0.52),
                    color: [1., 0.75, 0.4],
                    intensity: 7.,
                    radius: 0.83,
                });
            }
            if measure {
                let aspect = 1280. / 720.;
                sized_frame(
                    &gpu,
                    renderer,
                    &scene,
                    0.,
                    &PaletteArena::new(0, 0),
                    rh::proj::directx::orthographic(-aspect, aspect, -1., 1., 1., 12.),
                    [1280, 720],
                )
            } else {
                frame(&gpu, renderer, &scene, 0.)
            }
        };
        let a = draw(&mut renderer, 0., None)?;
        let memory = device.generate_allocator_report();
        let b = draw(&mut renderer, std::f32::consts::FRAC_PI_2, None)?;
        if measure {
            let mut frames = [std::time::Duration::ZERO; 5];
            for elapsed in &mut frames {
                #[allow(clippy::disallowed_methods, reason = "measure real GPU readback time")]
                // wall-clock: real time for opt-in GPU measurement
                let start = std::time::Instant::now();
                let _ = draw(&mut renderer, 0., None)?;
                *elapsed = start.elapsed();
            }
            frames.sort();
            eprintln!(
                "{name} 720p median including readback {:?}, samples {frames:?}",
                frames[2]
            );
            assert!(frames[2].as_millis() < 500);
            if let Some(report) = &memory {
                eprintln!(
                    "{name} 720p allocated {} bytes",
                    report.total_allocated_bytes
                );
                assert!(report.total_allocated_bytes < 192 * 1024 * 1024);
            }
        }
        if let (Some(before), Some(after)) = (memory, device.generate_allocator_report()) {
            assert!(after.total_allocated_bytes <= before.total_allocated_bytes + 1024 * 1024);
        }
        if let Some(white) = white {
            assert_eq!(a, draw(&mut renderer, 0., Some(white))?);
        }
        if let Some(dir) = std::env::var_os("AMPER_LOBE_CAPTURE") {
            for (i, pixels) in [&a, &b].iter().enumerate() {
                std::fs::write(
                    std::path::Path::new(&dir).join(format!("{name}{i}.rgba")),
                    pixels.as_flattened(),
                )?;
            }
        }
        Ok((a, b))
    };
    let coat = Lobes {
        clearcoat: 1.,
        coat_x: 0.18,
        ..Default::default()
    };
    let grain = Lobes {
        anisotropy: 1.,
        ..Default::default()
    };
    let wax = Lobes {
        wax_mix: 1.,
        transmittance: 0.9,
        ..Default::default()
    };
    let diff = |a: &[[u8; 4]], b: &[[u8; 4]]| {
        a.iter()
            .zip(b)
            .filter(|(a, b)| a[0].abs_diff(b[0]) > 3)
            .count()
    };
    if measure {
        for (name, l, preset) in [
            ("base", Lobes::default(), Preset::High),
            ("base_medium", Lobes::default(), Preset::Medium),
            (
                "skin720",
                Lobes {
                    scattering: 1.,
                    ..Default::default()
                },
                Preset::High,
            ),
            (
                "wrap",
                Lobes {
                    scattering: 1.,
                    ..Default::default()
                },
                Preset::Medium,
            ),
            ("paint", Lobes { coat_x: 0., ..coat }, Preset::High),
            ("metal", grain, Preset::High),
        ] {
            render(name, l, false, preset)?;
        }
        return Ok(());
    }
    let (a, b) = render("coat", coat, false, Preset::High)?;
    let peak = |image: &[[u8; 4]]| {
        let (index, rgba) = image
            .iter()
            .enumerate()
            .max_by_key(|(_, pixel)| pixel[0])
            .unwrap();
        assert!(rgba[0] > 200);
        (index % 64, index / 64)
    };
    let (x, y) = peak(&a);
    let (u, v) = peak(&b);
    assert!(x.abs_diff(u) + y.abs_diff(v) > 4);

    let (mapped, _) = render("mapped", coat, false, Preset::High)?;
    let (mx, my) = peak(&mapped);
    assert!(mx.abs_diff(x) + my.abs_diff(y) <= 2);
    let (mapped_coat, _) = render("coat_map", coat, false, Preset::High)?;
    assert_ne!(peak(&mapped_coat), (x, y));
    let (matte, _) = render(
        "matte",
        Lobes {
            coat_roughness: 0.8,
            ..coat
        },
        false,
        Preset::High,
    )?;
    assert!(matte.iter().all(|p| p[0] < 200));
    let (a, b) = render("grain", grain, false, Preset::High)?;
    let spans = |image: &[[u8; 4]]| {
        let threshold = image.iter().map(|p| p[0]).max().unwrap().saturating_sub(8);
        let mut lo = [64; 2];
        let mut hi = [0; 2];
        for (i, pixel) in image.iter().enumerate() {
            if pixel[0] >= threshold {
                for (k, value) in [i % 64, i / 64].into_iter().enumerate() {
                    lo[k] = lo[k].min(value);
                    hi[k] = hi[k].max(value);
                }
            }
        }
        (hi[0] - lo[0], hi[1] - lo[1])
    };
    let (w, h) = spans(&a);
    let (rw, rh) = spans(&b);
    assert!(w > h + 4 && rh > rw + 4);
    let (flow, _) = render(
        "flow",
        Lobes {
            flow_degrees: 90.,
            ..grain
        },
        false,
        Preset::High,
    )?;
    let (w, h) = spans(&flow);
    assert!(h > w + 4);
    let (a, _) = render("thin", wax, true, Preset::High)?;
    let (b, _) = render(
        "wax",
        Lobes {
            scattering: 1.,
            ..wax
        },
        true,
        Preset::High,
    )?;
    assert!(diff(&a, &b) > 10);
    let energy = |image: &[[u8; 4]]| {
        image
            .as_chunks::<64>()
            .0
            .iter()
            .map(|row| {
                row[21..43]
                    .windows(2)
                    .map(|p| i32::from(p[0][0].abs_diff(p[1][0])).pow(2))
                    .sum::<i32>()
            })
            .sum::<i32>()
    };
    assert!(energy(&b) < energy(&a));
    for (before, after) in a.iter().zip(&b) {
        if *before == a[0] {
            assert_eq!(before, after);
        }
    }
    let (skin, _) = render(
        "skin",
        Lobes {
            scattering: 1.,
            wax_mix: 0.,
            ..wax
        },
        true,
        Preset::High,
    )?;
    assert!(skin.iter().zip(&b).any(|(p, q)| p[1].abs_diff(q[1]) > 5));
    let only = Lobes {
        scattering: 1.,
        transmittance: 0.,
        ..wax
    };
    let (cool, _) = render("wax_only", only, true, Preset::High)?;
    let (warm, _) = render(
        "skin_only",
        Lobes {
            wax_mix: 0.,
            ..only
        },
        true,
        Preset::High,
    )?;
    assert!(
        cool.iter()
            .zip(&warm)
            .any(|(p, q)| p[1].abs_diff(q[1]) >= 2)
    );
    let (plain, _) = render("plain", Lobes::default(), true, Preset::Medium)?;
    let (wrapped, _) = render("wrapped", only, true, Preset::Medium)?;
    assert!(diff(&plain, &wrapped) > 10);
    let (marble, _) = render(
        "marble",
        Lobes {
            wax_mix: 2.,
            ..only
        },
        true,
        Preset::High,
    )?;
    assert_ne!(marble, cool);
    let (wide, _) = render(
        "wide",
        Lobes {
            scattering_radius: 0.2,
            ..only
        },
        true,
        Preset::High,
    )?;
    assert_ne!(wide, cool);
    let (lit, _) = render("lit", wax, true, Preset::Medium)?;
    assert!(diff(&plain, &lit) > 100);
    let (low, _) = render("mobile", Lobes::default(), false, Preset::Mobile)?;
    let (muted, _) = render(
        "muted",
        Lobes {
            clearcoat: 1.,
            anisotropy: 1.,
            scattering: 1.,
            ..wax
        },
        false,
        Preset::Mobile,
    )?;
    assert_eq!(low, muted);
    Ok(())
}

#[test]
fn pbr_lobes_respect_depth_mask_and_emission() -> Result<(), Error> {
    use amper_assets::{Lobes, Material, Shading};
    let (device, queue) = device()?;
    let gpu = GpuCx::new(&device, &queue);
    let mut setup = RenderSetup::default();
    setup.set_lighting(&Lighting {
        ambient: [0.; 3],
        sun_intensity: 1.,
        ..Default::default()
    });
    for (id, red, alpha, emission) in [
        (BALL, 0., 1., 0.),
        (UNIT, 1., 1., 0.),
        (CARD, 1., 0., 0.),
        (GROUND, 0., 1., 1.),
    ] {
        let mut model = primitives::plane();
        model.meshes[0].primitives[0].material = Some(0);
        model.materials.push(Material {
            shading: Shading::Pbr,
            metallic: 0.,
            base_color: [red, 0., 0., alpha],
            emissive: [emission, 0., 0.],
            lobes: Lobes {
                scattering: 1.,
                mask_albedo_alpha: true,
                ..Default::default()
            },
            ..Default::default()
        });
        setup.register_model(id, model);
    }
    let mut renderer = Renderer::new(&gpu, FORMAT, Preset::High, &setup)?;
    let boundary = |renderer: &mut Renderer, right, y| -> Result<_, Error> {
        let mut scene = Scene::default();
        for (id, x, height) in [(BALL, -0.5, 0.), (right, 0.5, y)] {
            scene.mesh(
                id,
                Affine3A::from_translation(Vec3::new(x, height, 0.)),
                &Look::default(),
            );
        }
        let pixels = frame(&gpu, renderer, &scene, 0.)?;
        Ok(pixels[32 * 64 + 31][0])
    };
    // Behind this diagonal edge the background has the same profile.
    // A masked foreground provides an undiffused coverage reference.
    let overlap = |renderer: &mut Renderer, foreground| {
        let mut scene = Scene::default();
        scene.mesh(
            BALL,
            Affine3A::from_scale(Vec3::splat(2.)),
            &Look::default(),
        );
        scene.mesh(
            foreground,
            Affine3A::from_scale_rotation_translation(
                Vec3::splat(1.1),
                Quat::from_rotation_y(0.31),
                Vec3::new(0.007, 2., 0.013),
            ),
            &Look::default(),
        );
        frame(&gpu, renderer, &scene, 0.)
    };
    let sharp = overlap(&mut renderer, CARD)?;
    let skin = overlap(&mut renderer, UNIT)?;
    let peak = sharp.iter().map(|p| p[0]).max().unwrap();
    let mut edges = 0;
    for (a, b) in sharp.iter().zip(&skin) {
        if a[0] > 20 && a[0] < peak.saturating_sub(10) {
            edges += 1;
            assert!(a[0].abs_diff(b[0]) <= 2, "coverage shifted {a:?} to {b:?}");
        }
    }
    assert!(edges > 10, "expected subpixel coverage");
    let separate = boundary(&mut renderer, UNIT, 2.)?;
    let joined = boundary(&mut renderer, UNIT, 0.)?;
    assert!(
        joined > separate + 10,
        "joined {joined}, separate {separate}"
    );
    for id in [CARD, GROUND] {
        assert!(boundary(&mut renderer, id, 0.)?.abs_diff(separate) <= 2);
    }
    Ok(())
}

#[test]
fn pbr_lobes_backlit_shell_receives_sun() -> Result<(), Error> {
    use amper_assets::{Lobes, Material, Shading};
    let (device, queue) = device()?;
    let gpu = GpuCx::new(&device, &queue);
    let mut setup = RenderSetup::default();
    setup.set_lighting(
        &Lighting {
            ambient: [0.; 3],
            sun_intensity: 2.,
            ..Default::default()
        }
        .sun_toward(-Vec3::Y),
    );
    let mut shell = primitives::cuboid();
    shell.meshes[0].primitives[0].material = Some(0);
    shell.materials.push(Material {
        shading: Shading::Pbr,
        metallic: 0.,
        lobes: Lobes {
            transmittance: 1.,
            transmission_depth: 0.08,
            ..Default::default()
        },
        ..Default::default()
    });
    setup.register_model(BALL, shell.clone());
    shell.materials[0].lobes.transmission_depth = 0.;
    setup.register_model(CARD, shell.clone());
    shell.materials[0].lobes.transmittance = 0.;
    setup.register_model(UNIT, shell);
    let mut renderer = Renderer::new(&gpu, FORMAT, Preset::High, &setup)?;
    let mut center = |id, blocked| -> Result<u8, Error> {
        let mut scene = Scene::default();
        scene.mesh(
            id,
            Affine3A::from_scale(Vec3::new(1., 0.04, 1.)),
            &Look::default(),
        );
        if blocked {
            scene.mesh(
                UNIT,
                Affine3A::from_translation(Vec3::new(0., -2., 0.)),
                &Look::default(),
            );
        }
        let image = frame(&gpu, &mut renderer, &scene, 0.)?;
        Ok(image[32 * 64 + 32][0])
    };
    let lit = center(BALL, false)?;
    let off = center(UNIT, false)?;
    let blocked = center(BALL, true)?;
    let unshifted = center(CARD, false)?;
    eprintln!("shell lit={lit} off={off} blocked={blocked} unshifted={unshifted}");
    assert!(lit > 80 && off < lit && blocked < lit && unshifted <= lit);
    Ok(())
}

#[test]
fn image_linear_bloom_ramp() -> Result<(), Error> {
    linear_bloom_ramp(false)
}

#[test]
#[ignore = "real time, run on an idle adapter"]
fn bloom_frame_time() -> Result<(), Error> {
    linear_bloom_ramp(true)
}

fn linear_bloom_ramp(measure: bool) -> Result<(), Error> {
    use amper_render::{BloomSettings, PostInput};
    let ramp = [0., 0.18, 0.5, 0.7, 0.75, 0.8, 0.9, 1.];
    let mut onsets = Vec::new();
    for (name, preset, limits) in [
        ("high", Preset::High, Limits::downlevel_defaults()),
        ("medium", Preset::Medium, Limits::downlevel_defaults()),
        ("webgl2", Preset::High, Limits::downlevel_webgl2_defaults()),
        ("mobile", Preset::Mobile, Limits::downlevel_defaults()),
    ] {
        let (device, queue) = scene_device(
            limits,
            name == "webgl2" && std::env::var_os("AMPER_RAMP_GL").is_some(),
        )?;
        let gpu = GpuCx::new(&device, &queue);
        let mut setup = RenderSetup::default();
        setup.set_clear_color([0., 0., 0., 1.]);
        setup.post.input = PostInput::Linear;
        let mut scene = Scene::default();
        for (i, value) in ramp.iter().enumerate() {
            let id = ModelId(0xff50 + i as u32);
            let mut tile = panel(1.);
            tile.materials[0].emissive = [*value; 3];
            setup.register_model(id, tile);
            setup.set_emissive_material(id);
            scene.mesh(
                id,
                Affine3A::from_translation(Vec3::new(i as f32 * 0.25 - 0.875, 0., 0.))
                    * Affine3A::from_scale(Vec3::new(0.25, 1., 1.)),
                &Look::default(),
            );
        }
        let mut plain = Renderer::new(&gpu, FORMAT, preset, &setup)?;
        let reference = frame(&gpu, &mut plain, &scene, 0.)?;
        setup.post.bloom = Some(BloomSettings {
            intensity: 1.,
            ..Default::default()
        });
        let mut renderer = Renderer::new(&gpu, FORMAT, preset, &setup)?;
        frame(&gpu, &mut renderer, &scene, 0.)?;
        let pixels = frame(&gpu, &mut renderer, &scene, 1.)?;
        if measure && preset != Preset::Mobile {
            let palettes = PaletteArena::new(0, 0);
            let projection = rh::proj::directx::orthographic(-1., 1., -1., 1., 1., 12.);
            let sample = |renderer: &mut Renderer, i| -> Result<_, Error> {
                #[allow(clippy::disallowed_methods, reason = "measure real GPU readback time")]
                // wall-clock: real time for warmed frames including readback.
                let start = std::time::Instant::now();
                sized_frame(
                    &gpu,
                    renderer,
                    &scene,
                    i,
                    &palettes,
                    projection,
                    [1280, 720],
                )?;
                Ok(start.elapsed())
            };
            let mut off = Vec::new();
            let mut on = Vec::new();
            for i in 2..10 {
                let a = sample(&mut plain, f64::from(i))?;
                let b = sample(&mut renderer, f64::from(i))?;
                if i >= 5 {
                    off.push(a);
                    on.push(b);
                }
            }
            off.sort();
            on.sort();
            let extra = on[2].saturating_sub(off[2]);
            eprintln!(
                "{name} 720p median off {:?} on {:?} incremental {extra:?}",
                off[2], on[2]
            );
            let budget = if device.adapter_info().device_type == DeviceType::Cpu {
                100
            } else {
                4
            };
            assert!(extra <= std::time::Duration::from_millis(budget));
        }
        if let Some(dir) = std::env::var_os("AMPER_RAMP_DIR") {
            std::fs::write(
                std::path::PathBuf::from(dir).join(format!("{name}.rgba")),
                bytemuck::cast_slice(&pixels),
            )?;
        }
        let mut halo = Vec::new();
        for (i, value) in ramp.iter().enumerate() {
            let center = 32 * 64 + i * 8 + 4;
            let edge = 48 * 64 + i * 8 + 4;
            assert!(
                reference[center][0].abs_diff((value * 255. + 0.5) as u8) <= 2,
                "{name} {i} {:?}",
                reference[center]
            );
            halo.push(pixels[edge][0].saturating_sub(reference[edge][0]));
        }
        eprintln!("{name} {halo:?}");
        if preset == Preset::Mobile {
            assert_eq!(pixels, reference);
        } else {
            assert!(halo[..4].iter().all(|v| *v <= 1));
            let onset = halo.iter().position(|v| *v >= 3).expect("missing glow");
            assert!((4..=5).contains(&onset), "{name} {halo:?}");
            onsets.push(onset);
            if !measure {
                for i in [1, 4, 5, 7] {
                    let mut single = Scene::default();
                    single.mesh(ModelId(0xff50 + i), Affine3A::IDENTITY, &Look::default());
                    let isolated = frame(&gpu, &mut renderer, &single, 2. + f64::from(i))?;
                    let edge = isolated[48 * 64 + 32][0];
                    assert_eq!(edge >= 3, i > 4, "{name} isolated {i} halo {edge}");
                }
            }
        }
    }
    assert!(onsets.iter().all(|x| x.abs_diff(onsets[0]) <= 1));
    Ok(())
}

#[test]
fn pbr_baked_webgpu() -> Result<(), Error> {
    let (device, queue) = device()?;
    baked_receivers(&GpuCx::new(&device, &queue), Preset::High)?;
    baked_receivers(&GpuCx::new(&device, &queue), Preset::Medium)
}

#[cfg(target_os = "linux")]
#[test]
fn pbr_baked_webgl2() -> Result<(), Error> {
    let (device, queue) = backend_device(Backends::GL, Limits::downlevel_webgl2_defaults())?;
    baked_receivers(&GpuCx::new(&device, &queue), Preset::Mobile)
}

fn baked_receivers(gpu: &GpuCx<'_>, preset: Preset) -> Result<(), Error> {
    for metal in [0, 1] {
        let (setup, zero, lit) = baked::setup(preset, metal)?;
        let mut renderer = Renderer::new(gpu, FORMAT, preset, &setup)?;
        let mut previous = 0;
        for x in [-16, 16] {
            let mut scene = baked::scene(x);
            scene.baked_gi = Some(zero.clone());
            let reference = frame(gpu, &mut renderer, &scene, 0.)?;
            let before = renderer.frame_stats();
            scene.baked_gi = Some(lit.clone());
            let image = frame(gpu, &mut renderer, &scene, 0.)?;
            let after = renderer.frame_stats();
            // Measure a steady frame separately from atlas upload and shader compilation.
            let allocated = || {
                gpu.device
                    .generate_allocator_report()
                    .map(|r| r.total_allocated_bytes)
            };
            let initial = allocated();

            frame(gpu, &mut renderer, &scene, 0.)?;
            let elapsed = renderer
                .frame_stats()
                .cpu_ms(amper_render::pipeline_stats::FrameStage::Opaque);
            eprintln!("{preset:?} opaque CPU {elapsed} ms, GPU bytes {initial:?}");

            if let (Some(a), Some(b)) = (initial, allocated()) {
                assert!(b <= a, "steady frame grew GPU allocations from {a} to {b}");
            }
            assert_eq!(before.draws, after.draws);
            assert_eq!(before.uploads.instance_bytes, after.uploads.instance_bytes);
            if let Some(dir) = std::env::var_os("AMPER_BAKE_CAPTURE") {
                for (name, pixels) in [("zero", &reference), ("lit", &image)] {
                    std::fs::write(
                        std::path::Path::new(&dir)
                            .join(format!("{preset:?}-{metal}-{x}-{name}.rgba")),
                        bytemuck::cast_slice(pixels),
                    )?;
                }
            }
            if metal == 1 {
                assert_eq!(image, reference);
                continue;
            }
            let delta = |x, y| {
                let a = at(&image, x, y);
                let b = at(&reference, x, y);
                [a[0] - b[0], a[1] - b[1], a[2] - b[2]]
            };
            let wall = delta(0, 16);
            let other = delta(0, -16);
            assert!(
                other[1] > 20
                    && (wall[1] - other[1]).abs() > 8
                    && wall[2].abs() <= 1
                    && other[2].abs() <= 1,
                "charts {wall:?} {other:?}"
            );
            let sphere = delta(x, 0);
            assert!(wall[1] > 20 && wall[0].abs() <= 1, "{preset:?} {wall:?}");
            assert!(
                sphere[0] > previous + 10 && sphere[1].abs() <= 1,
                "{preset:?} {sphere:?} {previous}"
            );
            previous = sphere[0];
        }
    }
    Ok(())
}

// Optional hardware measurement. Compare the same submissions and atlas with
// only the baked diffuse fetch disabled. No timing threshold on shared CI.
#[cfg(target_os = "linux")]
#[test]
fn pbr_bake_cost() -> Result<(), Error> {
    if std::env::var_os("AMPER_BAKE_PROFILE").is_none() {
        return Ok(());
    }
    let mut desc = InstanceDescriptor::new_without_display_handle_from_env();
    desc.backends = Backends::VULKAN;
    let instance = Instance::new(desc);
    let adapter = block_on(instance.request_adapter(&RequestAdapterOptions::default()))?;
    eprintln!("{:?}", adapter.get_info());
    let (device, queue) = block_on(adapter.request_device(&DeviceDescriptor {
        required_features: Features::TIMESTAMP_QUERY,
        ..Default::default()
    }))?;
    let gpu = GpuCx::new(&device, &queue);
    let preset = Preset::Medium;
    let mut samples = [Vec::new(), Vec::new()];
    for enabled in [false, true, true, false] {
        let (mut setup, _, lit) = baked::setup_at_size(preset, 0, amper_assets::bake::MAX_SIDE)?;
        setup.profile_passes = true;
        let mut shader = MaterialModule::stock_opaque();
        if !enabled {
            let baseline = shader
                .source
                .replace("baked = baked_diffuse(v);", "baked = vec3(0.0);");
            assert_ne!(baseline, shader.source);
            shader.source = baseline.into();
        }
        setup.set_material_module(GROUND, shader.clone());
        setup.set_material_module(BALL, shader);
        let mut renderer = Renderer::new(&gpu, FORMAT, preset, &setup)?;
        let mut scene = baked::scene(-16);
        let draw = |renderer: &mut Renderer, scene: &Scene| {
            projected_frame::<512>(
                &gpu,
                renderer,
                scene,
                0.,
                &PaletteArena::new(0, 0),
                rh::proj::directx::orthographic(-1., 1., -1., 1., 1., 12.),
            )
        };
        draw(&mut renderer, &scene)?;
        let bytes = || {
            device
                .generate_allocator_report()
                .map(|r| r.total_allocated_bytes)
        };
        let before = bytes();
        eprintln!("enabled {enabled}, RGBM upload {} bytes", lit.atlas().len());
        scene.baked_gi = Some(lit);
        for i in 0..14 {
            let pixels = draw(&mut renderer, &scene)?;
            let pixel = pixels[384 * 512 + 256];
            assert_eq!(pixel[1] > pixel[0] + 20, enabled);
            if i == 0 {
                eprintln!("GPU allocations {before:?} -> {:?}", bytes());
            }
            if i >= 3 {
                let times = renderer.read_timings(&gpu)?;
                let opaque = times.iter().find(|(name, _)| *name == "Opaque").unwrap().1;
                samples[usize::from(enabled)].push(opaque);
            }
        }
    }
    for mut times in samples {
        times.sort_by(f64::total_cmp);
        eprintln!(
            "Opaque GPU median {} ms over {} frames",
            times[times.len() / 2],
            times.len()
        );
    }
    Ok(())
}

#[test]
fn baked_diffuse_survives_a_shadowed_lamp_and_bloom() -> Result<(), Error> {
    let (device, queue) = device()?;
    let gpu = GpuCx::new(&device, &queue);
    for preset in [Preset::High, Preset::Medium, Preset::Mobile] {
        let (mut setup, zero, lit) = baked::setup(preset, 0)?;
        setup.post.bloom = Some(Default::default());
        let mut caster = MaterialModule::stock_opaque();
        caster.passes.push(MaterialPass::new(
            MaterialPhase::Shadow,
            "shadow_vertex",
            None,
        ));
        setup.set_material_module(BALL, caster);
        let mut renderer = Renderer::new(&gpu, FORMAT, preset, &setup)?;
        let mut scene = baked::scene(0);
        scene.shadowed_point_light(
            1,
            amper_render::PointLight {
                position: Vec3::new(-1.0, 1.0, 0.0),
                color: [1.0, 0.5, 0.2],
                intensity: 1.0,
                radius: 4.0,
            },
        );
        scene.baked_gi = Some(zero);
        let dark = frame(&gpu, &mut renderer, &scene, 0.)?;
        scene.baked_gi = Some(lit);
        let bright = frame(&gpu, &mut renderer, &scene, 0.)?;
        assert!(
            at(&bright, 16, 0)[1] > at(&dark, 16, 0)[1] + 10,
            "{preset:?}"
        );
        if let Some(dir) = std::env::var_os("AMPER_BAKE_CAPTURE") {
            for (name, pixels) in [("direct", dark), ("bounce", bright)] {
                std::fs::write(
                    std::path::Path::new(&dir).join(format!("{preset:?}-{name}.rgba")),
                    bytemuck::cast_slice(&pixels),
                )?;
            }
        }
    }
    Ok(())
}

/// A floor for lamp shadows. Stylized surfaces have a full base light, which would hide them.
fn lamp_floor() -> amper_assets::Model {
    let mut model = primitives::plane();
    model.meshes[0].primitives[0].material = Some(0);
    model.materials = vec![amper_assets::Material {
        shading: amper_assets::Shading::Pbr,
        base_color: [0.3, 0.3, 0.3, 1.],
        metallic: 0.,
        ..Default::default()
    }];
    model
}

#[test]
fn lamp_shadows_are_drawn_again_only_where_something_changed() -> Result<(), Error> {
    const WINDY: ModelId = ModelId(0xff48);
    const CUTOUT: ModelId = ModelId(0xff49);
    const GRAPH: ModelId = ModelId(0xff4b);
    let (device, queue) = device()?;
    let gpu = GpuCx::new(&device, &queue);
    let mut setup = setup();
    setup.post.ssao = None;
    let caster = primitives::lit_material_shadowed([1.; 3]);
    setup.register_model(GROUND, lamp_floor());
    setup.set_material_module(GROUND, MaterialModule::stock_opaque());
    setup.set_material_module(BALL, caster.clone());
    setup.set_material_module(UNIT, caster.clone());
    setup.register_model(WINDY, primitives::sphere(16, 8));
    // Vertices that a shader graph places can move with time, behind the stock shadow entry point.
    let mut graph = caster.clone();
    graph
        .source
        .to_mut()
        .push_str("\nfn amper_graph_vertex(v: Fragment) -> Fragment { return v; }\n");
    setup.register_model(GRAPH, primitives::sphere(16, 8));
    setup.set_material_module(GRAPH, graph);
    setup.set_material_module(WINDY, amper_render::multimesh::wind_material(caster, 0.1));
    let mut cutout = panel(0.);
    cutout.materials[0].alpha = amper_assets::AlphaMode::Mask(0.5);
    setup.register_model(CUTOUT, cutout);

    let rig = RigId(1);
    let mut palettes = PaletteArena::new(2, 1);
    palettes.begin_frame();
    palettes.rig_mut(rig).expect("room for the rig")[0] = glam::Mat4::IDENTITY;

    let look = Look::default();
    let ball = |x: f32| {
        Affine3A::from_scale_rotation_translation(
            Vec3::splat(0.3),
            Quat::IDENTITY,
            Vec3::new(x, 0.4, 0.2),
        )
    };
    let lit = |lamp: f32, more: &dyn Fn(&mut Scene)| {
        let mut scene = ground(Look::default());
        scene.mesh(BALL, ball(-0.4), &look);
        scene.shadowed_point_light(
            1,
            amper_render::PointLight {
                position: Vec3::new(lamp, 1.5, 0.),
                color: [1.; 3],
                intensity: 4.,
                radius: 4.,
            },
        );
        more(&mut scene);
        scene
    };
    let square = |half: f32| rh::proj::directx::orthographic(-half, half, -half, half, 1., 12.);
    let mut renderer = Renderer::new(&gpu, FORMAT, Preset::Medium, &setup)?;
    // Returns the passes and draws a fresh renderer needed more than this one.
    let mut check = |name: &str, scene: &Scene, half: f32| -> Result<(usize, usize), Error> {
        let projection = square(half);
        let draw = |renderer: &mut Renderer| -> Result<_, Error> {
            let pixels = projected_frame::<SIDE>(&gpu, renderer, scene, 0., &palettes, projection)?;
            Ok((pixels, renderer.frame_stats()))
        };
        let (kept, stats) = draw(&mut renderer)?;
        let (fresh, all) = draw(&mut Renderer::new(&gpu, FORMAT, Preset::Medium, &setup)?)?;
        assert!(kept == fresh, "{name}: the picture differs");
        // Clearing single tiles is a draw as well.
        Ok((
            all.passes - stats.passes,
            all.draws.saturating_sub(stats.draws),
        ))
    };

    let one = lit(0., &|_| {});
    assert_eq!(check("first frame", &one, 1.)?, (0, 0));
    let (passes, still) = check("nothing moved", &one, 1.)?;
    assert_eq!(passes, 1);
    assert!(still >= 6, "{still}");
    assert_eq!(check("another camera", &one, 0.3)?.0, 1);

    let two = lit(0., &|scene| scene.mesh(BALL, ball(0.4), &look));
    let (passes, saved) = check("a caster joins", &two, 1.)?;
    assert_eq!(passes, 0);
    assert!(saved > 0, "the faces without it stay");
    assert_eq!(check("both stay", &two, 1.)?.0, 1);
    let red = Look {
        color: RED,
        ..Look::default()
    };
    let painted = lit(0., &|scene| scene.mesh(BALL, ball(0.4), &red));
    assert_eq!(check("a colour casts no shadow", &painted, 1.)?.0, 1);
    let moved = lit(0., &|scene| scene.mesh(BALL, ball(0.5), &look));
    assert_eq!(check("a caster moves", &moved, 1.)?.0, 0);
    assert_eq!(check("a caster leaves", &one, 1.)?.0, 0);
    assert_eq!(check("the lamp moves", &lit(0.2, &|_| {}), 1.)?.0, 0);
    assert_eq!(check("no lamp", &ground(look), 1.)?.0, 0);
    assert_eq!(check("the lamp returns", &lit(0.2, &|_| {}), 1.)?.0, 1);

    let at = ball(0.4);
    let always: [(&str, Scene); 4] = [
        (
            "skinned",
            lit(0., &|scene| {
                scene.skinned_at(UNIT, Lod::Lod0, rig, at, &look, look.payload())
            }),
        ),
        ("wind", lit(0., &|scene| scene.mesh(WINDY, at, &look))),
        ("graph", lit(0., &|scene| scene.mesh(GRAPH, at, &look))),
        ("cutout", lit(0., &|scene| scene.mesh(CUTOUT, at, &look))),
    ];
    for (name, scene) in &always {
        for _ in 0..3 {
            assert_eq!(check(name, scene, 1.)?.0, 0, "{name} may have changed");
        }
    }
    Ok(())
}

#[test]
fn a_lamp_shadow_follows_the_detail_level_the_camera_picks() -> Result<(), Error> {
    const SHEET: ModelId = ModelId(0xff4a);
    let (device, queue) = device()?;
    let gpu = GpuCx::new(&device, &queue);
    let mut setup = setup();
    setup.post.ssao = None;
    setup.register_model(GROUND, lamp_floor());
    setup.set_material_module(GROUND, MaterialModule::stock_opaque());
    // The second level is one of the square's two triangles, further on in the same index buffer.
    let mut sheet = primitives::plane();
    sheet.lods.insert(
        (0, 0),
        vec![amper_assets::MeshLod {
            error: 0.1,
            indices: vec![0, 1, 2],
        }],
    );
    setup.register_model(SHEET, sheet);
    setup.set_material_module(SHEET, primitives::lit_material_shadowed([1.; 3]));

    let mut scene = ground(Look::default());
    scene.mesh(
        SHEET,
        Affine3A::from_scale_rotation_translation(
            Vec3::splat(0.6),
            Quat::IDENTITY,
            Vec3::new(0.4, 0.4, 0.2),
        ),
        &Look::default(),
    );
    scene.shadowed_point_light(
        1,
        amper_render::PointLight {
            position: Vec3::Y * 1.5,
            color: [1.; 3],
            intensity: 4.,
            radius: 4.,
        },
    );
    let palettes = PaletteArena::new(1, 1);
    let draw = |renderer: &mut Renderer, half: f32| -> Result<_, Error> {
        let projection = rh::proj::directx::orthographic(-half, half, -half, half, 1., 12.);
        let pixels = projected_frame::<SIDE>(&gpu, renderer, &scene, 0., &palettes, projection)?;
        // Beside the sheet, in the shadow of the corner that the second level leaves out.
        let pixel = |metres: f32| (metres / half * SIDE as f32 / 2.) as i32;
        let corner = at(&pixels, pixel(0.82), pixel(0.58))[0];
        Ok((pixels, corner, renderer.frame_stats().passes))
    };
    let mut renderer = Renderer::new(&gpu, FORMAT, Preset::Medium, &setup)?;
    let (_, near, passes) = draw(&mut renderer, 1.)?;
    assert_eq!(draw(&mut renderer, 1.)?.2, passes - 1, "the shadow stays");
    // The scene is the same. Twice the width halves the error on the screen.
    let (kept, far, again) = draw(&mut renderer, 2.)?;
    assert_eq!(again, passes, "another outline is another shadow");
    let (fresh, ..) = draw(
        &mut Renderer::new(&gpu, FORMAT, Preset::Medium, &setup)?,
        2.,
    )?;
    assert!(kept == fresh, "the shadow of the old level stayed");
    assert!(far > near.saturating_add(10), "{near} {far}");
    Ok(())
}

#[test]
fn physical_sky_zenith_pixels() -> Result<(), Error> {
    use amper_render::{FrameInputs, LightingFrame, sky};
    let (device, queue) = device()?;
    let gpu = GpuCx::new(&device, &queue);
    let mut scene = Scene::default();
    scene.set_sky(&sky::Sky::default().load(|_| unreachable!())?);
    let view = rh::view::look_at_mat4(Vec3::ZERO, Vec3::Y, Vec3::Z);
    let projection = rh::proj::directx::perspective(0.9, 1., 0.1, 12.)
        * view
        * rh::view::look_at_mat4(Vec3::Y * 10., Vec3::ZERO, Vec3::NEG_Z).inverse();
    for preset in [Preset::High, Preset::Medium, Preset::Mobile] {
        let mut renderer = Renderer::new(&gpu, FORMAT, preset, &RenderSetup::default())?;
        for hour in [12., 16., 18.] {
            let mut lighting = LightingFrame::default();
            lighting.sun.color = Vec3::ONE;
            lighting.sun.direction = sky::sun(hour);
            scene.set_frame_inputs(FrameInputs {
                lighting: Some(lighting),
                ..Default::default()
            });
            let pixels = projected_frame::<SIDE>(
                &gpu,
                &mut renderer,
                &scene,
                0.,
                &PaletteArena::new(0, 0),
                projection,
            )?;
            // Linear UNORM readback. Sample 15 degrees off the disk at noon.
            let [r, g, b, _] = at(&pixels, 0, if hour == 12. { 18 } else { 0 });
            let ok = if hour == 18. {
                r >= g && b > g && (2..9).contains(&b)
            } else {
                b > g + 15
                    && g > r
                    && if hour == 12. {
                        (90..165).contains(&b)
                    } else {
                        (40..85).contains(&b)
                    }
            };
            if hour == 16. {
                // A second view spans the horizon and a ring outside the solar disk.
                let camera = rh::view::look_at_mat4(Vec3::ZERO, Vec3::NEG_X, Vec3::Y);
                let wide = rh::proj::directx::perspective(1.5, 1., 0.1, 12.)
                    * camera
                    * rh::view::look_at_mat4(Vec3::Y * 10., Vec3::ZERO, Vec3::NEG_Z).inverse();
                let sky = projected_frame::<SIDE>(
                    &gpu,
                    &mut renderer,
                    &scene,
                    0.,
                    &PaletteArena::new(0, 0),
                    wide,
                )?;
                let horizon = at(&sky, 27, -1);
                let halo = at(&sky, 12, -20);
                assert!(
                    horizon[1] > g + 40 && horizon[2] > b + 40,
                    "{preset:?} horizon {horizon:?}"
                );
                assert!(
                    halo[2] > halo[0] + 20 && halo[0] < 180 && halo[1] > g,
                    "{preset:?} halo {halo:?}"
                );
            }
            assert!(ok, "{preset:?} {hour}: {r} {g} {b}");
        }
    }
    Ok(())
}

#[test]
fn animated_material_reference() -> Result<(), Error> {
    use amper_assets::{Lobes, Material, Shading};
    let (device, queue) = device()?;
    let gpu = GpuCx::new(&device, &queue);
    let mut setup = RenderSetup::default();
    for (id, lobes) in [
        (BALL, Lobes::default()),
        (
            CARD,
            Lobes {
                clearcoat: 1.,
                coat_x: 0.15,
                ..Default::default()
            },
        ),
        (
            UNIT,
            Lobes {
                anisotropy: 1.,
                ..Default::default()
            },
        ),
    ] {
        let mut model = primitives::sphere(64, 32);
        model.meshes[0].primitives[0].material = Some(0);
        model.materials.push(Material {
            shading: Shading::Pbr,
            lobes,
            metallic: 0.35,
            roughness: 0.42,
            base_color: [0.12, 0.34, 0.65, 1.],
            ..Default::default()
        });
        setup.register_model(id, model);
    }
    setup.set_lighting(&Lighting {
        sun_intensity: 0.,
        ambient: [0.035; 3],
        ..Default::default()
    });
    let mut renderer = Renderer::new(&gpu, FORMAT, Preset::High, &setup)?;
    let mut energies = Vec::new();
    for (step, x) in [-1., 0., 1.].into_iter().enumerate() {
        let mut view = Scene::default();
        // Reuse the static geometry while moving just the key light.
        for (id, position) in [(BALL, -0.66), (CARD, 0.), (UNIT, 0.66)] {
            view.mesh(
                id,
                Affine3A::from_scale_rotation_translation(
                    Vec3::splat(0.6),
                    Quat::IDENTITY,
                    Vec3::X * position,
                ),
                &Look::default(),
            );
        }
        view.light(amper_render::PointLight {
            position: Vec3::new(x, 0.8, -0.2),
            color: [1.; 3],
            intensity: 6.,
            radius: 2.5,
        });
        let pixels = sized_frame(
            &gpu,
            &mut renderer,
            &view,
            step as f64 / 2.,
            &PaletteArena::new(0, 0),
            rh::proj::directx::orthographic(-1., 1., -0.375, 0.375, 1., 12.),
            [512, 192],
        )?;
        let mut halves = [0u64; 2];
        for (i, p) in pixels.iter().enumerate() {
            halves[(i % 512) / 256] += u64::from(p[2]);
        }
        energies.push(halves);
        if let Some(dir) = std::env::var_os("AMPER_LOBE_CAPTURE") {
            std::fs::write(
                std::path::Path::new(&dir).join(format!("sweep{step}.rgba")),
                pixels.as_flattened(),
            )?;
        }
    }
    assert!(
        (energies[0][0] as i64 - energies[0][1] as i64).signum()
            * (energies[2][0] as i64 - energies[2][1] as i64).signum()
            < 0,
        "{energies:?}"
    );
    Ok(())
}

const BYTES: u64 = (SIDE * SIDE * 4) as u64;

fn preview_camera() -> amper_render::TargetView {
    let eye = Vec3::Y * 10.;
    let view = rh::view::look_at_mat4(eye, Vec3::ZERO, Vec3::NEG_Z);
    let projection = rh::proj::directx::orthographic(-1., 1., -1., 1., 1., 12.);
    amper_render::TargetView {
        view,
        projection,
        eye,
        clear: Color::TRANSPARENT,
        lighting: None,
    }
}

fn target_output(device: &wgpu::Device) -> wgpu::Texture {
    let size = Extent3d {
        width: SIDE,
        height: SIDE,
        depth_or_array_layers: 1,
    };
    device.create_texture(&TextureDescriptor {
        label: None,
        size,
        mip_level_count: 1,
        sample_count: 1,
        dimension: TextureDimension::D2,
        format: FORMAT,
        usage: TextureUsages::RENDER_ATTACHMENT | TextureUsages::COPY_SRC,
        view_formats: &[],
    })
}

fn read_targets<const N: usize>(
    device: &wgpu::Device,
    queue: &wgpu::Queue,
    mut encoder: wgpu::CommandEncoder,
    textures: [&wgpu::Texture; N],
) -> Result<Vec<u8>, Error> {
    let buffer = device.create_buffer(&BufferDescriptor {
        label: None,
        size: N as u64 * BYTES,
        usage: BufferUsages::COPY_DST | BufferUsages::MAP_READ,
        mapped_at_creation: false,
    });
    for (i, texture) in textures.into_iter().enumerate() {
        encoder.copy_texture_to_buffer(
            texture.as_image_copy(),
            TexelCopyBufferInfo {
                buffer: &buffer,
                layout: TexelCopyBufferLayout {
                    offset: i as u64 * BYTES,
                    bytes_per_row: Some(SIDE * 4),
                    rows_per_image: None,
                },
            },
            texture.size(),
        );
    }
    let submission = queue.submit([encoder.finish()]);
    let slice = buffer.slice(..);
    let (tx, rx) = std::sync::mpsc::sync_channel(1);
    slice.map_async(MapMode::Read, move |r| {
        let _ = tx.send(r);
    });
    let deadline = std::time::Duration::from_secs(60);
    device.poll(PollType::Wait {
        submission_index: Some(submission),
        timeout: Some(deadline),
    })?;
    rx.recv_timeout(deadline)??;
    let pixels = slice.get_mapped_range()?.to_vec();
    if let Some(dir) = std::env::var_os("AMPER_TARGET_CAPTURE") {
        static NEXT: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
        let index = NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let thread = std::thread::current();
        let name = thread.name().unwrap_or("target");
        let path = std::path::Path::new(&dir).join(format!("{name}-{index}.png"));
        let mut encoder = png::Encoder::new(std::fs::File::create(path)?, SIDE, SIDE * N as u32);
        encoder.set_color(png::ColorType::Rgba);
        encoder.write_header()?.write_image_data(&pixels)?;
    }
    Ok(pixels)
}

#[test]
fn capture_classes_and_effects_share_the_scene_clip() -> Result<(), Error> {
    let (device, queue) = device()?;
    let gpu = GpuCx::new(&device, &queue);
    let mut setup = RenderSetup::default();
    setup.register_model(GROUND, primitives::plane());
    setup.set_capture_class(GROUND, [255, 0, 0]);
    setup.enable_vfx_capture();
    let mut module = primitives::unlit_material([1.; 3]);
    // The same white quad writes effect coverage into green over its red class.
    module.passes.push(MaterialPass {
        cull: None,
        color_write: ColorWrites::GREEN,
        ..MaterialPass::new(
            MaterialPhase::VfxCoverage,
            "mesh_vertex",
            Some("primitive_unlit"),
        )
    });
    setup.set_material_module(GROUND, module);
    let mut renderer = Renderer::new(&gpu, FORMAT, Preset::High, &setup)?;
    renderer.set_main_view_scale(Some(0.5));
    let mut scene = ground(Look::default());
    scene.viewport_clip = Some([0., 0., 0.5, 1.]);
    frame(&gpu, &mut renderer, &scene, 0.)?;

    let mask = renderer.capture_mask().expect("class mask");
    assert_eq!(mask.width(), SIDE / 2);
    let encoder = device.create_command_encoder(&Default::default());
    let bytes = read_targets(&device, &queue, encoder, [mask])?;
    for x in 0..mask.width() {
        let i = ((mask.height() / 2 * SIDE + x) * 4) as usize;
        let expected = if x < mask.width() / 2 {
            [255, 255, 0]
        } else {
            [0; 3]
        };
        assert_eq!(&bytes[i..i + 3], &expected, "column {x}");
    }
    Ok(())
}

#[test]
fn a_debug_view_returns_no_capture_mask() -> Result<(), Error> {
    use amper_render::DebugView;

    let (device, queue) = device()?;
    let gpu = GpuCx::new(&device, &queue);
    let mut setup = RenderSetup::default();
    setup.register_model(GROUND, primitives::plane());
    setup.set_capture_class(GROUND, [255, 0, 0]);
    let mut renderer = Renderer::new(&gpu, FORMAT, Preset::High, &setup)?;
    let mut scene = ground(Look::default());
    for view in [
        DebugView::Off,
        DebugView::Albedo,
        DebugView::Off,
        DebugView::ShadowMap0,
        DebugView::Off,
    ] {
        scene.set_debug_view(view);
        frame(&gpu, &mut renderer, &scene, 0.)?;
        assert_eq!(
            renderer.capture_mask().is_some(),
            view == DebugView::Off,
            "{view:?}"
        );
    }
    Ok(())
}

#[test]
fn skinned_targets_rebind_after_standalone_bake_change() -> Result<(), Error> {
    use amper_render::{MainView, TargetBatchItem, TargetFrame};
    let (device, queue) = device()?;
    let gpu = GpuCx::new(&device, &queue);
    let mut renderer = Renderer::new(&gpu, FORMAT, Preset::Medium, &setup())?;
    let mut target = renderer.create_target(&gpu, [SIDE; 2])?;
    let output = target_output(&device);
    let amper_render::TargetView {
        view,
        projection,
        eye,
        ..
    } = preview_camera();
    let assets = Assets::default();

    let (_, _, lit) = baked::setup(Preset::Medium, 0)?;
    let mut scene = Scene::default();
    let look = Look {
        color: RED,
        ..Default::default()
    };
    let rig = RigId(1);
    scene.skinned_at(
        UNIT,
        Lod::Lod1,
        rig,
        Affine3A::IDENTITY,
        &look,
        look.payload(),
    );
    let mut palettes = PaletteArena::new(1, 1);
    let mut previous = Vec::new();
    for (step, x) in [0., -0.5, 0.5].into_iter().enumerate() {
        palettes.begin_frame();
        palettes.rig_mut(rig).unwrap()[0] = glam::Mat4::from_translation(Vec3::X * x);
        let mut encoder = device.create_command_encoder(&Default::default());
        if step == 1 {
            scene.baked_gi = Some(lit.clone());
            renderer.encode_target(
                &gpu,
                &mut encoder,
                &mut target,
                &TargetFrame {
                    view: preview_camera(),
                    time: Default::default(),
                    scene: &scene,
                    palettes: &palettes,
                },
                &assets,
            )?;
            previous = read_targets(&device, &queue, encoder, [target.color().texture()])?;
        } else {
            let mut fresh = renderer.create_target(&gpu, [SIDE; 2])?;
            renderer.encode_with_targets(
                &gpu,
                &mut encoder,
                MainView {
                    output: &output.create_view(&Default::default()),
                    frame: &FrameGpu {
                        time: Default::default(),
                        size: [SIDE; 2],
                        scene: &scene,
                        palettes: &palettes,
                        view_projection: projection * view,
                        view: Some(view),
                        eye: Some(eye),
                        render_scale: 1.,
                    },
                    assets: &assets,
                    overlays: Default::default(),
                },
                [
                    TargetBatchItem {
                        target: &mut target,
                        view: preview_camera(),
                        scene: &scene,
                    },
                    TargetBatchItem {
                        target: &mut fresh,
                        view: preview_camera(),
                        scene: &scene,
                    },
                ],
            )?;
            let pixels = read_targets(
                &device,
                &queue,
                encoder,
                [target.color().texture(), fresh.color().texture()],
            )?;
            let (actual, expected) = pixels.split_at(BYTES as usize);
            if step == 2 {
                assert!(expected != previous, "pose did not move");
            }
            assert!(
                actual == expected,
                "batched pose differs from fresh target at step {step}"
            );
        }
    }
    Ok(())
}

#[test]
fn opaque_multimesh_targets() -> Result<(), Error> {
    persistent_targets(false)
}

#[test]
fn independent_static_world_targets() -> Result<(), Error> {
    persistent_targets(true)
}

fn persistent_targets(static_world: bool) -> Result<(), Error> {
    use amper_render::{
        MainView, TargetBatchItem, TargetFrame,
        multimesh::{MultiMesh, Placement},
    };
    let (device, queue) = device()?;
    let gpu = GpuCx::new(&device, &queue);
    let mut setup = setup();
    let placements = [-0.5, 0.5, 0.].map(|x| Affine3A::from_translation(Vec3::X * x));
    let look = Look {
        color: RED,
        ..Default::default()
    };
    let worlds = placements.map(|xf| {
        setup.build_static_world(&amper_render::StaticWorldDesc {
            meshes: vec![
                (GROUND, xf, look),
                (BALL, Affine3A::from_translation(Vec3::X * 100.), look),
            ],
        })
    });
    let mut renderer = Renderer::new(&gpu, FORMAT, Preset::Medium, &setup)?;
    let mut standalone = renderer.create_target(&gpu, [SIDE; 2])?;
    let mut left = renderer.create_target(&gpu, [SIDE; 2])?;
    let mut right = renderer.create_target(&gpu, [SIDE; 2])?;
    let output = target_output(&device);
    let amper_render::TargetView {
        view,
        projection,
        eye,
        ..
    } = preview_camera();
    let assets = Assets::default();
    let palettes = PaletteArena::new(0, 0);

    let scenes = |persistent: bool| {
        [0, 1, 2].map(|index| {
            let mut scene = Scene::default();
            let xf = placements[index];
            if persistent && static_world {
                scene.set_world(worlds[index]);
            } else if persistent {
                let [colour, custom] = look.payload();
                std::sync::Arc::new(MultiMesh::new(
                    [Placement::new(xf, colour, custom)],
                    2.,
                    1.,
                    0.,
                ))
                .submit(&mut scene, GROUND, [0.; 3], None);
            } else {
                scene.mesh(GROUND, xf, &look);
            }
            scene
        })
    };
    let mut capture = |[a, b, c]: &[Scene; 3]| -> Result<Vec<u8>, Error> {
        let mut encoder = device.create_command_encoder(&Default::default());
        let draws = renderer.encode_target(
            &gpu,
            &mut encoder,
            &mut standalone,
            &TargetFrame {
                view: preview_camera(),
                time: Default::default(),
                scene: a,
                palettes: &palettes,
            },
            &assets,
        )?;
        // Only the visible ground and the post pass should draw.
        assert_eq!(draws, 2);
        renderer.encode_with_targets(
            &gpu,
            &mut encoder,
            MainView {
                output: &output.create_view(&Default::default()),
                frame: &FrameGpu {
                    time: Default::default(),
                    size: [SIDE; 2],
                    scene: c,
                    palettes: &palettes,
                    view_projection: projection * view,
                    view: Some(view),
                    eye: Some(eye),
                    render_scale: 1.,
                },
                assets: &assets,
                overlays: Default::default(),
            },
            [
                TargetBatchItem {
                    target: &mut left,
                    view: preview_camera(),
                    scene: a,
                },
                TargetBatchItem {
                    target: &mut right,
                    view: preview_camera(),
                    scene: b,
                },
            ],
        )?;
        read_targets(
            &device,
            &queue,
            encoder,
            [
                standalone.color().texture(),
                left.color().texture(),
                right.color().texture(),
                &output,
            ],
        )
    };
    let reference = capture(&scenes(false))?;
    let groups = scenes(true);
    let actual = capture(&groups)?;
    assert!(actual == capture(&groups)?);
    let views = reference.as_chunks::<{ BYTES as usize }>().0;
    assert!(views[0] == views[1] && views[1] != views[2]);
    for (name, (expected, got)) in ["standalone", "left", "right", "main"]
        .into_iter()
        .zip(views.iter().zip(actual.as_chunks::<{ BYTES as usize }>().0))
    {
        assert!(expected == got, "{name} differs from ordinary geometry");
    }
    assert_eq!(renderer.frame_stats().uploads.instance_bytes, 0);
    Ok(())
}
#[test]
fn targets_keep_visible_lights_over_brighter_offscreen_lights() -> Result<(), Error> {
    use amper_render::{PointLight, TargetFrame};
    let (device, queue) = device()?;
    let gpu = GpuCx::new(&device, &queue);
    let mut setup = setup();
    setup.set_material_module(GROUND, primitives::lit_material([0.2; 3]));
    let mut renderer = Renderer::new(&gpu, FORMAT, Preset::Medium, &setup)?;
    let mut target = renderer.create_target(&gpu, [SIDE; 2])?;
    let mut capture = |scene: &Scene| -> Result<Vec<u8>, Error> {
        let mut encoder = device.create_command_encoder(&Default::default());
        renderer.encode_target(
            &gpu,
            &mut encoder,
            &mut target,
            &TargetFrame {
                view: preview_camera(),
                time: Default::default(),
                scene,
                palettes: &PaletteArena::new(0, 0),
            },
            &Assets::default(),
        )?;
        read_targets(&device, &queue, encoder, [target.color().texture()])
    };
    let mut scene = ground(Look::default());
    let dark = capture(&scene)?;
    let lamp = PointLight {
        position: Vec3::Y,
        radius: 3.,
        color: RED,
        intensity: 5.,
    };
    scene.light(lamp);
    let lit = capture(&scene)?;
    assert!(lit != dark);
    for x in 20..52 {
        scene.light(PointLight {
            position: Vec3::X * x as f32,
            intensity: 10.,
            ..lamp
        });
    }
    assert!(capture(&scene)? == lit, "visible preview light was evicted");
    Ok(())
}

#[test]
fn each_target_reflects_its_own_sky() -> Result<(), Error> {
    use amper_render::{MainView, TargetBatchItem, sky::Sky};
    let (device, queue) = device()?;
    let gpu = GpuCx::new(&device, &queue);
    for preset in [Preset::High, Preset::Medium, Preset::Mobile] {
        let mut setup = setup();
        setup.set_material_module(
            GROUND,
            MaterialModule {
                label: "mirror".into(),
                source: "@fragment fn mirror(v: Fragment) -> @location(0) vec4<f32> { return vec4(image_reflection(vec3(0., 1., 0.), 0.), 1.); }".into(),
                passes: vec![MaterialPass::new(
                    MaterialPhase::Opaque,
                    "mesh_vertex",
                    Some("mirror"),
                )],
                textures: vec![],
            },
        );
        let mut scenes = Vec::new();
        for zenith in [[0.6, 0.1, 0.1], [0.1, 0.6, 0.1], [0.1, 0.1, 0.6]] {
            // A dark horizon, so light without the filtered cube is far from the zenith colour.
            let sky = Sky::Procedural {
                zenith: Vec3::from(zenith),
                horizon: Vec3::ZERO,
                ground: Vec3::ZERO,
                radius_degrees: 0.01,
            };
            let mut scene = ground(Look::default());
            scene.set_sky(&sky.load(|_| unreachable!())?);
            scenes.push(scene);
        }
        let mut renderer = Renderer::new(&gpu, FORMAT, preset, &setup)?;
        let output = target_output(&device);
        let amper_render::TargetView {
            view,
            projection,
            eye,
            ..
        } = preview_camera();
        let capture = |renderer: &mut Renderer, main: &Scene, targets: &[Scene]| {
            let mut views = [
                renderer.create_target(&gpu, [SIDE; 2])?,
                renderer.create_target(&gpu, [SIDE; 2])?,
            ];
            let mut encoder = device.create_command_encoder(&Default::default());
            renderer.encode_with_targets(
                &gpu,
                &mut encoder,
                MainView {
                    output: &output.create_view(&Default::default()),
                    frame: &FrameGpu {
                        time: Default::default(),
                        size: [SIDE; 2],
                        scene: main,
                        palettes: &PaletteArena::new(0, 0),
                        view_projection: projection * view,
                        view: Some(view),
                        eye: Some(eye),
                        render_scale: 1.,
                    },
                    assets: &Assets::default(),
                    overlays: Default::default(),
                },
                views
                    .iter_mut()
                    .zip(targets)
                    .map(|(target, scene)| TargetBatchItem {
                        target,
                        view: preview_camera(),
                        scene,
                    }),
            )?;
            let [a, b] = views.each_ref().map(|view| view.color().texture());
            let pixels = read_targets(&device, &queue, encoder, [&output, a, b])?;
            let middle = BYTES as usize / 2 + SIDE as usize * 2;
            Ok::<_, Error>([0, 1, 2].map(|i| {
                let at = i * BYTES as usize + middle;
                // The main output holds linear values, a target sRGB ones.
                [0, 1, 2].map(|channel| {
                    let value = f32::from(pixels[at + channel]) / 255.;
                    #[allow(clippy::disallowed_methods)] // a picture, no game rule
                    match i {
                        0 => value,
                        _ if value <= 0.04045 => value / 12.92,
                        _ => ((value + 0.055) / 1.055).powf(2.4),
                    }
                })
            }))
        };
        // Each sky in the main view alone first. The last one is still in the main view when
        // the targets bring the other two.
        let mut expected = Vec::new();
        for scene in &scenes {
            expected.push(capture(&mut renderer, scene, &[])?[0]);
        }
        for step in 0..2 {
            let [main, a, b] = capture(&mut renderer, &scenes[2], &scenes[..2])?;
            for (name, got, want) in [
                ("main", main, expected[2]),
                ("first", a, expected[0]),
                ("second", b, expected[1]),
            ] {
                assert!(
                    got.iter()
                        .zip(want)
                        .all(|(got, want)| (got - want).abs() < 0.012),
                    "{preset:?} {name} at step {step}: {got:?}, expected {want:?}"
                );
            }
        }
    }
    Ok(())
}

#[test]
fn arena_pin_and_shoulder_preserve_emissive_ratios() -> Result<(), Error> {
    use amper_render::{Highlights, PostInput, Tonemapper};
    let (device, queue) = device()?;
    let gpu = GpuCx::new(&device, &queue);
    for rgb in [[1., 0.9, 0.02], [0.02, 0.9, 1.], [1.; 3], [1., 0.3, 0.02]] {
        let mut setup = RenderSetup::default();
        setup.set_clear_color([rgb[0], rgb[1], rgb[2], 1.]);
        setup.post.input = PostInput::Linear;
        setup.post.tonemapper = Tonemapper::Aces;
        setup.post.bloom = None;
        setup.post.auto_exposure = Some(Default::default());
        setup.highlights = Highlights::for_preset(Preset::High);
        let mut renderer = Renderer::new(&gpu, FORMAT, Preset::High, &setup)?;
        let mut last = 0;
        for ev in [-2., -1., 0., 1., 2., 3.] {
            let mut scene = Scene::default();
            scene.set_arena_ev(ev, ev);
            let pixel = frame(&gpu, &mut renderer, &scene, 0.)?[0];
            let peak = *pixel[..3].iter().max().unwrap();
            assert!(peak > last && peak < 255, "{pixel:?} at {ev}");
            let level = 2_f64.powf(f64::from(ev));
            let expected = if level <= 0.6 {
                level
            } else {
                1. - 0.16 / (level - 0.2)
            };
            for (ratio, value) in rgb.into_iter().zip(pixel) {
                assert!(
                    (expected * ratio * 255. - f64::from(value)).abs() < 1.5,
                    "{pixel:?} at {ev}"
                );
            }
            last = peak;
        }
    }
    Ok(())
}

#[test]
fn selective_bloom_weights_and_overlay_queue() -> Result<(), Error> {
    let (device, queue) = device()?;
    let gpu = GpuCx::new(&device, &queue);
    let render = |weight: f32, phase, queue, bloom: bool| -> Result<_, Error> {
        let mut setup = RenderSetup::default();
        setup.set_clear_color([0., 0., 0., 0.]);
        setup.post.input = amper_render::PostInput::Linear;
        setup.highlights.overlay_queue = Some(3024);
        setup.post.bloom = bloom.then(|| amper_render::BloomSettings {
            intensity: 1.,
            ..Default::default()
        });
        setup.register_model(GROUND, panel(1.));
        let mut pass = MaterialPass::new(phase, "mesh_vertex", Some("glow"));
        pass.queue = queue;
        pass.cull = None;
        setup.set_material_module(
            GROUND,
            MaterialModule {
                label: "weighted".into(),
                source:
                    "@fragment fn glow(v:Fragment) -> @location(0) vec4f { return v.payload_a; }"
                        .into(),
                passes: vec![pass],
                textures: vec![],
            },
        );
        let mut scene = Scene::default();
        scene.mesh(
            GROUND,
            Affine3A::from_scale(Vec3::splat(0.3)),
            &Look {
                color: [4., 1., 0.],
                opacity: weight,
                ..Default::default()
            },
        );
        let mut renderer = Renderer::new(&gpu, FORMAT, Preset::High, &setup)?;
        frame(&gpu, &mut renderer, &scene, 0.)
    };
    let energy = |pixels: Vec<[u8; 4]>| pixels.iter().map(|p| u32::from(p[0])).sum::<u32>();
    let dark = energy(render(0., MaterialPhase::Opaque, 3000, true)?);
    let half = energy(render(0.5, MaterialPhase::Opaque, 3000, true)?);
    let full = energy(render(1., MaterialPhase::Opaque, 3000, true)?);
    assert!(
        dark > 0 && dark < half && half < full,
        "{dark} {half} {full}"
    );
    let overlay = render(1., MaterialPhase::Transparent, 3024, true)?;
    assert!(energy(overlay.clone()) > 0);
    assert_eq!(
        overlay,
        render(1., MaterialPhase::Transparent, 3024, false)?
    );
    Ok(())
}

#[test]
fn bright_ui_has_no_bloom_halo() -> Result<(), Error> {
    struct Ui(RenderPipeline);
    impl amper_render::PassContributor for Ui {
        fn prepare(&mut self, _: &GpuCx<'_>, _: &FrameGpu<'_>) {}
        fn draw<'p>(&'p self, pass: amper_render::PassId, rp: &mut RenderPass<'p>) {
            if matches!(pass, amper_render::PassId::Ui) {
                rp.set_pipeline(&self.0);
                rp.set_scissor_rect(28, 28, 8, 8);
                rp.draw(0..3, 0..1);
            }
        }
    }
    let (device, queue) = device()?;
    let gpu = GpuCx::new(&device, &queue);
    let shader = device.create_shader_module(ShaderModuleDescriptor {
        label: None,
        source: ShaderSource::Wgsl(
            "
        @vertex fn vs(@builtin(vertex_index) i:u32) -> @builtin(position) vec4f {
            return vec4f(vec2f(f32(i & 1u),f32(i >> 1u))*4.-1.,0.,1.);
        }
        @fragment fn fs() -> @location(0) vec4f {return vec4f(8.,8.,8.,1.);}"
                .into(),
        ),
    });
    let ui = Ui(device.create_render_pipeline(&RenderPipelineDescriptor {
        label: None,
        layout: None,
        vertex: VertexState {
            module: &shader,
            entry_point: None,
            buffers: &[],
            compilation_options: Default::default(),
        },
        fragment: Some(FragmentState {
            module: &shader,
            entry_point: None,
            targets: &[Some(FORMAT.into())],
            compilation_options: Default::default(),
        }),
        primitive: Default::default(),
        depth_stencil: None,
        multisample: Default::default(),
        multiview_mask: None,
        cache: None,
    }));
    let mut setup = RenderSetup::default();
    setup.set_clear_color([0., 0., 0., 1.]);
    setup.post.input = amper_render::PostInput::Linear;
    setup.post.bloom = Some(Default::default());
    setup.highlights.overlay_queue = Some(3024);
    let mut renderer = Renderer::new(&gpu, FORMAT, Preset::High, &setup)?;
    let pixels = read_scene(
        &gpu,
        &mut renderer,
        &Scene::default(),
        0.,
        &PaletteArena::new(0, 0),
        rh::proj::directx::orthographic(-1., 1., -1., 1., 1., 12.),
        (
            [SIDE; 2],
            SceneOverlays {
                vfx: None,
                ui: Some(&ui),
            },
        ),
    )?;
    assert_eq!(pixels.iter().filter(|p| p[0] == 255).count(), 64);
    assert_eq!(pixels.iter().filter(|p| p[0] > 0).count(), 64);
    Ok(())
}

#[test]
fn outlines_need_no_pass_of_their_own_and_leave_no_trace() -> Result<(), Error> {
    const OUTLINED: ModelId = ModelId(0xffa0);
    let (device, queue) = device()?;
    let gpu = GpuCx::new(&device, &queue);
    for preset in [Preset::Medium, Preset::High] {
        let mut setup = setup();
        setup.register_static_model(
            OUTLINED,
            primitives::sphere(16, 8),
            amper_render::MaterialModule::stock_opaque().with_screen_outline(2., [1., 0., 0.]),
            Vec::new(),
        );
        let mut renderer = Renderer::new(&gpu, FORMAT, preset, &setup)?;
        let plain = ground(Look::default());
        let mut outlined = ground(Look::default());
        outlined.mesh(
            OUTLINED,
            Affine3A::from_translation(Vec3::Y),
            &Look::default(),
        );
        let first = frame(&gpu, &mut renderer, &plain, 0.)?;
        let passes = renderer.frame_stats().passes;
        let other = frame(&gpu, &mut renderer, &outlined, 0.)?;
        // Nothing reads the scene depth, so the opaque pass draws them.
        assert_eq!(renderer.frame_stats().passes, passes);
        assert!(first != other);
        // The attachments are not written back, so nothing of the last frame can show.
        assert!(first == frame(&gpu, &mut renderer, &plain, 0.)?);
        assert_eq!(renderer.frame_stats().passes, passes);
    }
    Ok(())
}

/// Every kind of solid object must stand in the scene depth at the height it is drawn at, and
/// nothing else may: a hole, a transparent object and the last frame stay out of it.
fn scene_depth_heights(gpu: &GpuCx<'_>) -> Result<(), Error> {
    const HOLED: ModelId = ModelId(0xffa1);
    const MASKED: ModelId = ModelId(0xffa2);
    const GLASS: ModelId = ModelId(0xffa3);
    const HEIGHT: ModelId = ModelId(0xffa4);
    let material = |phase, fragment, source: &'static str| MaterialModule {
        label: "scene depth".into(),
        source: source.into(),
        passes: vec![MaterialPass::new(phase, "mesh_vertex", Some(fragment))],
        textures: vec![],
    };
    // The plane's own texture coordinates are all zero.
    let mut plane = primitives::plane();
    for vertex in &mut plane.meshes[0].primitives[0].vertices {
        vertex.uv[0] = if vertex.position[0] > 0.0 {
            u16::MAX
        } else {
            0
        };
    }
    for preset in [Preset::Medium, Preset::Mobile, Preset::High] {
        if preset == Preset::High && gpu.device.adapter_info().backend == Backend::Gl {
            continue;
        }
        let mut setup = setup();
        setup.preset = preset;
        // A material with its own clipping and no depth pass of its own.
        setup.register_model(HOLED, plane.clone());
        setup.set_material_module(
            HOLED,
            material(
                MaterialPhase::Opaque,
                "holed",
                "@fragment fn holed(v: Fragment) -> @location(0) vec4<f32> {
                    if v.uv.x < 0.5 { discard; }
                    return vec4(1.0);
                }",
            ),
        );
        // The stock material with an alpha mask over its left half.
        let mut masked = plane.clone();
        masked.meshes[0].primitives[0].material = Some(0);
        masked.materials.push(amper_assets::Material {
            alpha: amper_assets::AlphaMode::Mask(0.5),
            ..Default::default()
        });
        masked.textures.push(amper_assets::Texture {
            name: "mask".into(),
            usage: amper_assets::TextureUsage::Color,
            format: amper_assets::TextureFormat::Rgba8Srgb,
            mips: vec![amper_assets::Mip {
                width: 2,
                height: 1,
                bytes: vec![255, 255, 255, 0, 255, 255, 255, 255],
            }],
        });
        masked.materials[0].base_color_texture = Some(amper_assets::TextureRef {
            texture: 0,
            uv_set: 0,
            wrap: [amper_assets::Wrap::Clamp; 2],
            min_filter: Some(amper_assets::Filter::Nearest),
            mag_filter: Some(amper_assets::Filter::Nearest),
        });
        setup.register_model(MASKED, masked);
        setup.register_model(GLASS, primitives::plane());
        let mut glass = material(
            MaterialPhase::Transparent,
            "glass",
            "@fragment fn glass(v: Fragment) -> @location(0) vec4<f32> { return vec4(0.5); }",
        );
        glass.passes[0].queue = 2000;
        setup.set_material_module(GLASS, glass);
        // Shows the height of the scene depth: red 0 m, green 1 m, blue 2 m, black no object,
        // white anything else.
        setup.register_model(HEIGHT, primitives::plane());
        setup.set_material_module(
            HEIGHT,
            material(
                MaterialPhase::Transparent,
                "height",
                "@fragment fn height(v: Fragment) -> @location(0) vec4<f32> {
                    let depth = load_scene_depth(vec2<i32>(v.clip.xy));
                    if depth == 1.0 { return vec4(0.0, 0.0, 0.0, 1.0); }
                    let height = 9.0 - depth * 11.0;
                    if abs(height - round(height)) > 0.0001 { return vec4(1.0); }
                    let level = i32(round(height));
                    return vec4(vec3<f32>(vec3(level == 0, level == 1, level == 2)), 1.0);
                }",
            ),
        );
        let mut renderer = Renderer::new(gpu, FORMAT, preset, &setup)?;
        let rig = RigId(1);
        let mut palettes = PaletteArena::new(1, 1);
        palettes.begin_frame();
        palettes.rig_mut(rig).expect("room for the rig")[0] = glam::Mat4::IDENTITY;
        let look = Look::default();
        let place = |x: f32, y: f32, z: f32, scale: f32| {
            Affine3A::from_scale_rotation_translation(
                Vec3::splat(scale),
                Quat::IDENTITY,
                Vec3::new(x, y, z),
            )
        };
        let mut full = Scene::default();
        // The ground covers all but the lowest eighth of the picture.
        full.mesh(GROUND, place(0.0, 0.0, -3.25, 8.0), &look);
        full.mesh(HOLED, place(-0.5, 2.0, -0.5, 0.8), &look);
        full.mesh(MASKED, place(0.5, 2.0, -0.5, 0.8), &look);
        let root = place(-0.5, 1.0, 0.35, 0.6);
        full.skinned_at(UNIT, Lod::Lod0, rig, root, &look, look.payload());
        full.mesh(GLASS, place(0.5, 2.0, 0.35, 0.6), &look);
        full.mesh(HEIGHT, place(0.0, 5.0, 0.0, 8.0), &look);
        let mut empty = Scene::default();
        empty.mesh(HEIGHT, place(0.0, 5.0, 0.0, 8.0), &look);

        let wide = rh::proj::directx::orthographic(-1.0, 1.0, -1.0, 1.0, 1.0, 12.0);
        // The same view shifted by half a metre, as a second camera would have it.
        let shifted = rh::proj::directx::orthographic(-0.5, 1.5, -1.0, 1.0, 1.0, 12.0);
        // The size changes and comes back, with a frame without solid objects in between.
        for (scene, projection, left, size) in [
            (&full, wide, -1.0, [64, 64]),
            (&full, shifted, -0.5, [64, 64]),
            (&empty, wide, -1.0, [64, 64]),
            (&full, wide, -1.0, [192, 128]),
            (&full, wide, -1.0, [64, 64]),
        ] {
            let pixels = sized_frame(gpu, &mut renderer, scene, 0.0, &palettes, projection, size)?;
            for (what, x, z, expected) in [
                ("ground", 0.0, 0.0, 0),
                ("hole", -0.7, -0.5, 0),
                ("beside the hole", -0.3, -0.5, 2),
                ("masked out", 0.3, -0.5, 0),
                ("masked in", 0.7, -0.5, 2),
                ("skinned", -0.4, 0.35, 1),
                ("under glass", 0.5, 0.35, 0),
                ("nothing", 0.0, 0.9, 3),
            ] {
                if x < left {
                    continue;
                }
                let column = ((x - left) / 2.0 * size[0] as f32) as u32;
                let row = ((z + 1.0) / 2.0 * size[1] as f32) as u32;
                let pixel = pixels[(row * size[0] + column) as usize];
                let bright = [0, 1, 2].map(|channel| pixel[channel] > 128);
                let expected = if std::ptr::eq(scene, &empty) {
                    3
                } else {
                    expected
                };
                assert_eq!(
                    bright,
                    [0, 1, 2].map(|channel| channel == expected),
                    "{preset:?} {size:?} {what}: {pixel:?}"
                );
            }
        }
    }
    Ok(())
}

#[test]
fn scene_depth_holds_what_is_drawn_solid_webgpu() -> Result<(), Error> {
    let (device, queue) = device()?;
    scene_depth_heights(&GpuCx::new(&device, &queue))
}

#[cfg(target_os = "linux")]
#[test]
fn scene_depth_holds_what_is_drawn_solid_webgl2() -> Result<(), Error> {
    let (device, queue) = backend_device(Backends::GL, Limits::downlevel_webgl2_defaults())?;
    scene_depth_heights(&GpuCx::new(&device, &queue))
}
