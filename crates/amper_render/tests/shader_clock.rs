#![cfg(target_os = "linux")]

use amper_assets::{Assets, Bounds, Indices, Mesh, Model, Primitive, Vertex};
use amper_client_core::{Error, FrameTime, PaletteArena};
use amper_render::{
    FrameGpu, GpuCx, Look, MaterialModule, MaterialPass, MaterialPhase, ModelId, Preset,
    RenderSetup, Renderer, SHADER_CLOCK_PERIOD, Scene, SceneOverlays, wgpu::*,
};
use glam::{Affine3A, Mat4, Vec3, camera::rh};
use pollster::block_on;

// A row of 64 RGBA pixels meets the 256-byte readback row alignment.
const SIDE: u32 = 64;
const FORMAT: TextureFormat = TextureFormat::Rgba8Unorm;
const FRAME: f64 = 1.0 / 240.0;

fn device() -> Result<(Device, Queue), Error> {
    let mut descriptor = InstanceDescriptor::new_without_display_handle_from_env();
    descriptor.backends = Backends::VULKAN;
    let instance = Instance::new(descriptor);
    let adapter = block_on(instance.request_adapter(&RequestAdapterOptions {
        force_fallback_adapter: true,
        ..Default::default()
    }))?;
    Ok(block_on(adapter.request_device(&DeviceDescriptor {
        required_limits: Limits::downlevel_defaults(),
        ..Default::default()
    }))?)
}

fn plane() -> Model {
    let vertices = [[-4.0, -4.0], [4.0, -4.0], [4.0, 4.0], [-4.0, 4.0]]
        .into_iter()
        .map(|[x, z]| Vertex {
            position: [x, 0.0, z],
            normal: [0, 32767],
            tangent: [32766, 0],
            uv: [0; 2],
            joints: [0; 4],
            weights: [255, 0, 0, 0],
        })
        .collect();
    Model {
        meshes: vec![Mesh {
            name: "clock plane".into(),
            lod: 0,
            transform: Mat4::IDENTITY,
            skinned: false,
            primitives: vec![Primitive {
                material: None,
                bounds: Bounds {
                    min: Vec3::new(-4.0, 0.0, -4.0),
                    max: Vec3::new(4.0, 0.0, 4.0),
                },
                vertices,
                indices: Indices::U16(vec![0, 1, 2, 0, 2, 3]),
                uv_scale: [1.0; 2],
                uv_offset: [0.0; 2],
                uv1: None,
                colors: vec![],
            }],
        }],
        ..Default::default()
    }
}

/// Red reads the clock the way the game's shaders do today; green and blue use the helpers.
fn probe() -> MaterialModule {
    let mut opaque = MaterialPass::new(MaterialPhase::Opaque, "mesh_vertex", Some("probe"));
    opaque.cull = None;
    MaterialModule {
        label: "shader clock probe".into(),
        source: r#"
            @fragment fn probe(v: Fragment) -> @location(0) vec4<f32> {
                return vec4(
                    fract(frame.size_time.z * 0.2),
                    frame_phase(0.2),
                    0.5 + 0.5 * sin(frame_angle(0.85)),
                    1.0,
                );
            }
        "#
        .into(),
        passes: vec![opaque],
        textures: vec![],
    }
}

/// Renders one frame at `now` seconds and returns the centre pixel.
fn pixel(
    gpu: &GpuCx<'_>,
    renderer: &mut Renderer,
    scene: &Scene,
    now: f64,
) -> Result<[i32; 4], Error> {
    pixel_with_palette(gpu, renderer, scene, now, &PaletteArena::new(0, 0))
}

fn pixel_with_palette(
    gpu: &GpuCx<'_>,
    renderer: &mut Renderer,
    scene: &Scene,
    now: f64,
    palettes: &PaletteArena,
) -> Result<[i32; 4], Error> {
    let size = Extent3d {
        width: SIDE,
        height: SIDE,
        depth_or_array_layers: 1,
    };
    let image = gpu.device.create_texture(&TextureDescriptor {
        label: Some("shader clock readback"),
        size,
        mip_level_count: 1,
        sample_count: 1,
        dimension: TextureDimension::D2,
        format: FORMAT,
        usage: TextureUsages::RENDER_ATTACHMENT | TextureUsages::COPY_SRC,
        view_formats: &[],
    });
    let buffer = gpu.device.create_buffer(&BufferDescriptor {
        label: Some("shader clock readback"),
        size: (SIDE * SIDE * 4).into(),
        usage: BufferUsages::MAP_READ | BufferUsages::COPY_DST,
        mapped_at_creation: false,
    });
    let eye = Vec3::new(0.0, 5.0, 0.0);
    let view = rh::view::look_at_mat4(eye, Vec3::ZERO, Vec3::Z);
    let projection = rh::proj::directx::orthographic(-1.0, 1.0, -1.0, 1.0, 4.0, 6.0);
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
            size: [SIDE; 2],
            scene,
            palettes,
            view_projection: projection * view,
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
        timeout: Some(std::time::Duration::from_secs(30)),
    })?;
    rx.recv_timeout(std::time::Duration::from_secs(30))
        .expect("GPU readback timed out")?;
    let data = slice.get_mapped_range()?;
    let at = ((SIDE / 2 * SIDE + SIDE / 2) * 4) as usize;
    Ok(std::array::from_fn(|channel| i32::from(data[at + channel])))
}

#[test]
fn rendered_shader_time_does_not_jump_at_the_old_wrap() -> Result<(), Error> {
    let (device, queue) = device()?;
    let gpu = GpuCx::new(&device, &queue);
    let id = ModelId(0xff30);
    let mut setup = RenderSetup::default();
    setup.preset = Preset::Medium;
    setup.register_model(id, plane());
    setup.set_material_module(id, probe());
    let mut scene = Scene::default();
    scene.mesh(id, Affine3A::IDENTITY, &Look::default());
    let mut renderer = Renderer::new(&gpu, FORMAT, Preset::Medium, &setup)?;
    let mut at = |now| pixel(&gpu, &mut renderer, &scene, now);

    // The probe's phases are near 0.8 of a cycle at both wraps, away from their own rollover,
    // and move less than one 8-bit level in a frame.
    let before = at(1024.0 - FRAME)?;
    let after = at(1024.0 + FRAME)?;
    assert!(
        before[0] > 150 && before[1] > 150,
        "the probe should be drawn mid-cycle: {before:?}"
    );
    for channel in 0..3 {
        assert!(
            (after[channel] - before[channel]).abs() <= 2,
            "channel {channel} jumped across 1024 s: {before:?} -> {after:?}"
        );
    }
    // Before the raw clock's first wrap it and the helper are the same clock.
    assert!(
        (before[0] - before[1]).abs() <= 2,
        "frame_phase disagrees with the raw clock: {before:?}"
    );

    // The raw clock does wrap at its documented period; the helpers do not.
    let before = at(SHADER_CLOCK_PERIOD - FRAME)?;
    let after = at(SHADER_CLOCK_PERIOD + FRAME)?;
    assert!(before[1] > 150, "the probe should be mid-cycle: {before:?}");
    for channel in 1..3 {
        assert!(
            (after[channel] - before[channel]).abs() <= 2,
            "channel {channel} jumped across the clock period: {before:?} -> {after:?}"
        );
    }
    Ok(())
}

#[test]
fn baked_diffuse_switches_back_to_unbaked_pixels() -> Result<(), Error> {
    use amper_assets::bake::{BakedGi, Layout, Volume};
    let (device, queue) = device()?;
    let gpu = GpuCx::new(&device, &queue);
    let id = ModelId(0xff31);
    let mut setup = RenderSetup::default();
    setup.preset = Preset::Medium;
    let mut model = plane();
    let layout = Layout {
        volumes: vec![Volume {
            min: -Vec3::ONE,
            max: Vec3::ONE,
            spacing: 2.,
        }],
        side: 8,
        tile: 4,
        charts: [("plane".into(), [0, 2])].into(),
    };
    layout.prepare_static("plane", &mut model).unwrap();
    // Pin sampling halfway between two texels to exercise HDR filtering.
    model.meshes[0].primitives[0]
        .uv1
        .as_mut()
        .unwrap()
        .fill([0.5; 2]);
    model.materials.push(amper_assets::Material {
        name: "matte".into(),
        base_color: [0.25, 0.25, 0.25, 1.0],
        metallic: 0.,
        roughness: 1.,
        emissive: [0.; 3],
        emissive_strength: 1.,
        alpha: amper_assets::AlphaMode::Opaque,
        double_sided: true,
        base_color_texture: None,
        metallic_roughness_texture: None,
        normal_texture: None,
        lobes: Default::default(),
        normal_scale: 1.,
        occlusion_texture: None,
        occlusion_strength: 1.,
        emissive_texture: None,
        shading: amper_assets::Shading::Stylized,
    });
    model.meshes[0].primitives[0].material = Some(0);
    let actor = ModelId(0xff32);
    let mut skinned = model.clone();
    skinned.meshes[0].skinned = true;
    skinned.skin = Some(amper_assets::Skin {
        joints: vec![amper_assets::Joint {
            bone: 0,
            inverse_bind: Mat4::from_translation(-Vec3::Y),
        }],
        bones: vec![],
        sockets: vec![],
    });
    setup.register_model(actor, skinned);
    setup.register_model(id, model);
    let mut scene = Scene::default();
    scene.mesh(id, Affine3A::IDENTITY, &Look::default());
    let mut renderer = Renderer::new(&gpu, FORMAT, Preset::Medium, &setup)?;
    let baseline = pixel(&gpu, &mut renderer, &scene, 0.)?;
    // Compare the disabled path against the original stock lighting expression.
    let mut original = MaterialModule::stock_opaque();
    for pass in &mut original.passes {
        pass.cull = None;
    }
    original.source = original.source.replace(" + baked_diffuse(v)", "").into();
    setup.set_material_module(id, original);
    let mut reference = Renderer::new(&gpu, FORMAT, Preset::Medium, &setup)?;
    assert_eq!(baseline, pixel(&gpu, &mut reference, &scene, 0.)?);
    scene.baked_gi = Some(std::sync::Arc::new(
        BakedGi::new(
            layout.clone(),
            vec![[Vec3::X * 0.5, Vec3::ZERO, Vec3::ZERO, Vec3::ZERO]; 8],
            [0, 128, 0, 16].repeat(64),
        )
        .unwrap(),
    ));
    let red = pixel(&gpu, &mut renderer, &scene, 0.)?;
    assert!(red[0] > baseline[0], "{red:?} {baseline:?}");
    scene.clear();
    scene.lightmapped_mesh(id, Affine3A::IDENTITY, &Look::default());
    let green = pixel(&gpu, &mut renderer, &scene, 0.)?;
    assert!(green[1] > baseline[1], "{green:?} {baseline:?}");
    scene.baked_gi = Some(std::sync::Arc::new(
        BakedGi::new(
            layout.clone(),
            vec![[Vec3::ZERO; 4]; 8],
            [0, 0, 128, 16].repeat(64),
        )
        .unwrap(),
    ));
    let blue = pixel(&gpu, &mut renderer, &scene, 0.)?;
    assert!(
        blue[2] > baseline[2] && blue[1] == baseline[1],
        "{blue:?} {baseline:?}"
    );
    // Half of red at M=8 and green at M=32 is equivalent to one
    // constant texel [32,128,0,32]. Filtering encoded RGBM fails this.
    let mut sample = |atlas| -> Result<_, Error> {
        scene.baked_gi = Some(std::sync::Arc::new(
            BakedGi::new(layout.clone(), vec![[Vec3::ZERO; 4]; 8], atlas).unwrap(),
        ));
        pixel(&gpu, &mut renderer, &scene, 0.)
    };
    let mixed = sample([255, 0, 0, 8, 0, 255, 0, 32].repeat(32))?;
    let uniform = sample([32, 128, 0, 32].repeat(64))?;
    assert!(
        mixed
            .into_iter()
            .zip(uniform)
            .all(|(a, b)| a.abs_diff(b) <= 1),
        "{mixed:?} {uniform:?}"
    );
    scene.baked_gi = None;
    assert_eq!(pixel(&gpu, &mut renderer, &scene, 0.)?, baseline);
    // In bind pose, global * inverse_bind is identity. Only the actual
    // first joint at y=1, not the origin, lies inside this volume.
    let rig = amper_client_core::RigId(0);
    let mut palette = PaletteArena::new(1, 1);
    palette.write_joints(rig, 1).unwrap()[0] = Mat4::IDENTITY;
    scene.clear();
    scene.skinned(actor, amper_render::Lod::Lod0, rig, &Look::default());
    scene.baked_gi = Some(std::sync::Arc::new(
        BakedGi::new(
            Layout {
                volumes: vec![Volume {
                    min: Vec3::Y - Vec3::splat(0.5),
                    max: Vec3::Y + Vec3::splat(0.5),
                    spacing: 1.,
                }],
                ..Default::default()
            },
            vec![[Vec3::ZERO, Vec3::ZERO, Vec3::X * 0.5, Vec3::ZERO]; 8],
            vec![],
        )
        .unwrap(),
    ));
    assert_eq!(
        pixel_with_palette(&gpu, &mut renderer, &scene, 0., &palette)?,
        red
    );
    Ok(())
}

#[test]
fn graph_values_drive_vertex_and_fragment_without_rebuilding() -> Result<(), Error> {
    use amper_render::shader_graph::{Graph, Node, Op, ParameterValue};
    let mut graph = Graph {
        version: 1,
        nodes: Default::default(),
    };
    for (id, op, name) in [
        (1, Op::ScalarParameter, "Metal"),
        (2, Op::BoolParameter, "Rough"),
        (3, Op::VectorParameter, "Offset"),
        (4, Op::Parameter, "Emission"),
    ] {
        let mut node = Node::new(op, [0; 2]);
        node.name = name.into();
        node.value = [0.; 3];
        graph.nodes.insert(id, node);
    }
    for (id, op, inputs) in [
        (5, Op::Vertex, vec![Some(3), None, None]),
        (6, Op::Varying, vec![Some(4)]),
        (7, Op::Pbr, vec![Some(1), Some(1), Some(2), None, Some(6)]),
        (8, Op::Light, vec![Some(1), Some(1)]),
    ] {
        let mut node = Node::new(op, [0; 2]);
        node.inputs = inputs;
        graph.nodes.insert(id, node);
    }
    let mut material = graph.material()?;
    for pass in &mut material.passes {
        pass.cull = None;
    }
    let (device, queue) = device()?;
    let gpu = GpuCx::new(&device, &queue);
    let id = ModelId(0xff32);
    let mut setup = RenderSetup::default();
    setup.preset = Preset::Medium;
    setup.set_clear_color([0., 0., 0., 1.]);
    setup.register_model(id, plane());
    setup.set_material_module(id, material);
    let mut renderer = Renderer::new(&gpu, FORMAT, Preset::Medium, &setup)?;
    let mut scene = Scene::default();
    let mut draw = |x, rgb| -> Result<[i32; 4], Error> {
        scene.clear();
        // Reserve a different first set so the draw reads a nonzero base.
        graph.parameters(&[])?.payload(&mut scene)?;
        let params = graph.parameters(&[
            ("Offset", ParameterValue::Vector([x, 0., 0.])),
            ("Emission", ParameterValue::Color(rgb)),
        ])?;
        let payload = params.payload(&mut scene)?;
        scene.mesh_with_payload(
            id,
            amper_render::Lod::Lod0,
            Affine3A::IDENTITY,
            &Look::default(),
            payload,
        );
        pixel(&gpu, &mut renderer, &scene, 0.)
    };
    let red = draw(0., [1., 0., 0.])?;
    let green = draw(0., [0., 1., 0.])?;
    let shifted = draw(10., [0., 1., 0.])?;
    assert!(red[0] > green[0] + 60, "{red:?} {green:?}");
    assert!(green[1] > red[1] + 60, "{red:?} {green:?}");
    assert!(green[1] > shifted[1] + 60, "{green:?} {shifted:?}");
    Ok(())
}
