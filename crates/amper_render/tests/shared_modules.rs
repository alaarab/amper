#![cfg(target_os = "linux")]

use std::sync::Arc;

use amper_assets::{
    Assets, Bounds, Indices, Mesh, Model, Primitive, Texture, TextureFormat as AssetTextureFormat,
    TextureUsage, Vertex,
};
use amper_client_core::{Error, PaletteArena};
use amper_render::{
    FrameGpu, GpuCx, Look, MaterialModule, MaterialPass, MaterialPhase, ModelId, Preset,
    RenderSetup, Renderer, Scene, SceneOverlays, StaticWorldDesc,
    pipeline_stats::PipelineCollector, wgpu::*,
};
use glam::{Affine3A, Mat4, Vec3, camera::rh};
use pollster::block_on;

const SIDE: u32 = 64;
const FORMAT: TextureFormat = TextureFormat::Rgba8Unorm;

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

fn quad_primitive(x: f32) -> Primitive {
    let vertices = [
        [x - 1.0, -1.0, 0.0],
        [x + 1.0, -1.0, 0.0],
        [x + 1.0, 1.0, 0.0],
        [x - 1.0, 1.0, 0.0],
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
    Primitive {
        material: None,
        bounds: Bounds {
            min: Vec3::new(x - 1.0, -1.0, 0.0),
            max: Vec3::new(x + 1.0, 1.0, 0.0),
        },
        vertices,
        indices: Indices::U16(vec![0, 1, 2, 0, 2, 3]),
        uv_scale: [1.0; 2],
        uv_offset: [0.0; 2],
        uv1: None,
        colors: vec![],
    }
}

fn quad() -> Model {
    Model {
        meshes: vec![Mesh {
            name: "quad".into(),
            lod: 0,
            transform: Mat4::IDENTITY,
            skinned: false,
            primitives: vec![quad_primitive(0.0)],
        }],
        ..Default::default()
    }
}

/// One mesh with two visible primitives, far enough apart to read back separately.
fn quad_pair() -> Model {
    Model {
        meshes: vec![Mesh {
            name: "quad pair".into(),
            lod: 0,
            transform: Mat4::IDENTITY,
            skinned: false,
            primitives: vec![quad_primitive(-1.2), quad_primitive(1.2)],
        }],
        ..Default::default()
    }
}

fn texture(rgb: [u8; 3]) -> Texture {
    let mut bytes = Vec::with_capacity(2 * 2 * 4);
    for _ in 0..4 {
        bytes.extend_from_slice(&[rgb[0], rgb[1], rgb[2], 255]);
    }
    Texture {
        name: "texture".into(),
        usage: TextureUsage::Color,
        format: AssetTextureFormat::Rgba8,
        mips: vec![amper_assets::Mip {
            width: 2,
            height: 2,
            bytes,
        }],
    }
}

fn sampled_module() -> MaterialModule {
    MaterialModule {
        label: "shared sampler".into(),
        source: r#"
            @group(1) @binding(6) var shared_map: texture_2d<f32>;
            @fragment fn shade(v: Fragment) -> @location(0) vec4<f32> {
                return textureSample(shared_map, surface_sampler, v.uv);
            }
        "#
        .into(),
        passes: vec![MaterialPass::new(
            MaterialPhase::Opaque,
            "mesh_vertex",
            Some("shade"),
        )],
        textures: vec![],
    }
}

fn colored_module(rgb: [f32; 3]) -> MaterialModule {
    let source = format!(
        "@fragment fn shade(v: Fragment) -> @location(0) vec4<f32> {{ \
         return vec4({}, {}, {}, 1.0); }}",
        rgb[0], rgb[1], rgb[2]
    );
    MaterialModule {
        label: "constant color".into(),
        source: source.into(),
        passes: vec![MaterialPass::new(
            MaterialPhase::Opaque,
            "mesh_vertex",
            Some("shade"),
        )],
        textures: vec![],
    }
}

/// The shader reads a red owned map at binding 6 and a green shared map at binding 7, so the
/// two passes can only both be yellow when owned textures bind first.
fn owned_then_shared_module(owned: Texture) -> MaterialModule {
    MaterialModule {
        label: "owned then shared".into(),
        source: r#"
            @group(1) @binding(6) var owned_map: texture_2d<f32>;
            @group(1) @binding(7) var shared_map: texture_2d<f32>;
            @fragment fn shade(v: Fragment) -> @location(0) vec4<f32> {
                return vec4(textureSample(owned_map, surface_sampler, v.uv).r,
                    textureSample(shared_map, surface_sampler, v.uv).g, 0.0, 1.0);
            }
        "#
        .into(),
        passes: vec![MaterialPass::new(
            MaterialPhase::Opaque,
            "mesh_vertex",
            Some("shade"),
        )],
        textures: vec![owned.into()],
    }
}

/// A module with the source and states of the built-in opaque asset permutation.
fn builtin_module() -> MaterialModule {
    MaterialModule {
        label: "asset material".into(),
        source: include_str!("../shaders/default_material.wgsl").into(),
        passes: vec![
            MaterialPass::new(MaterialPhase::Shadow, "shadow_vertex", None),
            MaterialPass::new(MaterialPhase::Opaque, "mesh_vertex", Some("forward")),
        ],
        textures: vec![],
    }
}

fn base_setup() -> RenderSetup {
    let mut setup = RenderSetup::default();
    setup.preset = Preset::High;
    setup.post.ssao = None;
    setup
}

fn counts(
    gpu: &GpuCx<'_>,
    setup: &RenderSetup,
) -> Result<(amper_render::pipeline_stats::PipelineCounts, Renderer), Error> {
    let collector = PipelineCollector::default();
    let renderer = Renderer::new_with_quality_and_collector(
        gpu,
        FORMAT,
        Preset::High,
        setup,
        None,
        collector.clone(),
    )?;
    Ok((collector.counts(), renderer))
}

fn capture(gpu: &GpuCx<'_>, renderer: &mut Renderer, scene: &Scene) -> Result<Vec<u8>, Error> {
    let projection = rh::proj::directx::orthographic(-2.0, 2.0, -2.0, 2.0, 0.1, 10.0);
    capture_through(gpu, renderer, scene, projection)
}

fn capture_through(
    gpu: &GpuCx<'_>,
    renderer: &mut Renderer,
    scene: &Scene,
    projection: Mat4,
) -> Result<Vec<u8>, Error> {
    let size = Extent3d {
        width: SIDE,
        height: SIDE,
        depth_or_array_layers: 1,
    };
    let image = gpu.device.create_texture(&TextureDescriptor {
        label: Some("shared modules readback"),
        size,
        mip_level_count: 1,
        sample_count: 1,
        dimension: TextureDimension::D2,
        format: FORMAT,
        usage: TextureUsages::RENDER_ATTACHMENT | TextureUsages::COPY_SRC,
        view_formats: &[],
    });
    let buffer = gpu.device.create_buffer(&BufferDescriptor {
        label: Some("shared modules readback"),
        size: (SIDE * SIDE * 4).into(),
        usage: BufferUsages::MAP_READ | BufferUsages::COPY_DST,
        mapped_at_creation: false,
    });
    let mut encoder = gpu
        .device
        .create_command_encoder(&CommandEncoderDescriptor::default());
    let eye = Vec3::new(0.0, 0.0, 4.0);
    let view = rh::view::look_at_mat4(eye, Vec3::ZERO, Vec3::Y);
    renderer.encode(
        gpu,
        &mut encoder,
        &image.create_view(&TextureViewDescriptor::default()),
        &FrameGpu {
            time: Default::default(),
            size: [SIDE; 2],
            scene,
            palettes: &PaletteArena::new(0, 0),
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
        timeout: None,
    })?;
    rx.recv()??;
    Ok(slice.get_mapped_range()?.to_vec())
}

fn pixel(image: &[u8], x: u32, y: u32) -> [u8; 4] {
    let i = ((y * SIDE + x) * 4) as usize;
    image[i..i + 4].try_into().unwrap()
}

/// Two modules and a static model with the same source and the same shared texture `Arc`
/// compile one program's pipelines, not three.
#[test]
fn shared_sources_and_textures_compile_one_program() -> Result<(), Error> {
    let (device, queue) = device()?;
    let gpu = GpuCx::new(&device, &queue);
    let texture = Arc::new(texture([255; 3]));

    let mut shared = base_setup();
    shared.register_model(ModelId(0xff20), quad());
    shared.register_model(ModelId(0xff21), quad());
    shared.set_material_module_with_textures(
        ModelId(0xff20),
        sampled_module(),
        vec![Arc::clone(&texture)],
    );
    shared.set_material_module_with_textures(
        ModelId(0xff21),
        sampled_module(),
        vec![Arc::clone(&texture)],
    );
    shared.register_static_model(
        ModelId(0xff22),
        quad(),
        sampled_module(),
        vec![Arc::clone(&texture)],
    );

    let mut reference = base_setup();
    reference.register_model(ModelId(0xff20), quad());
    reference.set_material_module_with_textures(
        ModelId(0xff20),
        sampled_module(),
        vec![Arc::clone(&texture)],
    );

    let (shared_counts, _shared) = counts(&gpu, &shared)?;
    let (reference_counts, _reference) = counts(&gpu, &reference)?;

    assert_eq!(
        shared_counts.materials, reference_counts.materials,
        "two modules and a static model with one source should reuse one program's pipelines"
    );
    assert_eq!(
        shared_counts.shader_modules, reference_counts.shader_modules,
        "one shared source should compile one shader module"
    );
    Ok(())
}

/// A module with the built-in asset source and states shares the default permutations'
/// shader and pipelines instead of adding another copy.
#[test]
fn module_with_the_builtin_source_reuses_the_default_programs() -> Result<(), Error> {
    let (device, queue) = device()?;
    let gpu = GpuCx::new(&device, &queue);

    let defaults = base_setup();

    let mut with_module = base_setup();
    with_module.register_model(ModelId(0xff50), quad());
    with_module.set_material_module(ModelId(0xff50), builtin_module());

    let (default_counts, _) = counts(&gpu, &defaults)?;
    let (module_counts, _) = counts(&gpu, &with_module)?;

    assert_eq!(
        module_counts.shader_modules, default_counts.shader_modules,
        "the built-in source should not compile another shader module"
    );
    assert_eq!(
        module_counts.materials, default_counts.materials,
        "the built-in source and states should not build another material pipeline"
    );
    Ok(())
}

/// The stock programs for opaque materials have a fragment of their own without `discard`. It
/// must draw what the one that can cut out draws, which a module from the game still names.
#[test]
fn opaque_materials_look_the_same_without_the_cut_out_test() -> Result<(), Error> {
    use amper_assets::{AlphaMode, Material, Shading};
    let (device, queue) = device()?;
    let gpu = GpuCx::new(&device, &queue);
    let [stock, own] = [ModelId(0xff50), ModelId(0xff51)];
    let draw = |shading, emissive, alpha, fragments: [&str; 2]| -> Result<[Vec<u8>; 3], Error> {
        let mut model = quad();
        model.meshes[0].primitives[0].material = Some(0);
        model.materials.push(Material {
            base_color: [0.7, 0.4, 0.2, 0.4],
            emissive: [0.0, 0.1, 0.0],
            metallic: 0.3,
            roughness: 0.6,
            alpha,
            shading,
            ..Default::default()
        });
        let mut setup = base_setup();
        setup.register_model(stock, model.clone());
        setup.register_model(own, model);
        if emissive {
            setup.set_emissive_material(stock);
        } else {
            setup.set_material_module(own, builtin_module());
        }
        let mut renderer = Renderer::new(&gpu, FORMAT, Preset::High, &setup)?;
        for (id, fragment) in [stock, own].into_iter().zip(fragments) {
            assert_eq!(
                renderer.opaque_fragments(id),
                [fragment],
                "{shading:?} {id:?}"
            );
        }
        let mut pictures = [vec![], vec![], vec![]];
        for (picture, id) in pictures.iter_mut().zip([Some(stock), Some(own), None]) {
            let mut scene = Scene::default();
            if let Some(id) = id {
                scene.mesh(id, Affine3A::IDENTITY, &Look::default());
            }
            *picture = capture(&gpu, &mut renderer, &scene)?;
        }
        Ok(pictures)
    };
    for shading in [Shading::Stylized, Shading::Pbr] {
        let cut_out = AlphaMode::Mask(0.5);
        let (solid, own) = ("amper_opaque_forward", "forward");
        let [solid, cut, empty] = draw(shading, false, AlphaMode::Opaque, [solid, own])?;
        assert_eq!(solid, cut, "{shading:?}");
        assert_ne!(solid, empty, "{shading:?} drew nothing");
        // A material with a cutoff above its alpha is all hole.
        let [masked, _, empty] = draw(shading, false, cut_out, ["forward", own])?;
        assert_eq!(masked, empty, "{shading:?}");
        // Without a module of its own the other model has the stock program.
        let names = ["amper_opaque_emissive", "amper_opaque_forward"];
        let [glowing, _, empty] = draw(shading, true, AlphaMode::Opaque, names)?;
        assert_ne!(glowing, empty, "{shading:?} glowing drew nothing");
        let [glowing, _, empty] = draw(shading, true, cut_out, ["emissive_forward", "forward"])?;
        assert_eq!(glowing, empty, "{shading:?} glowing");
    }
    Ok(())
}

/// The sky goes behind the opaque parts after they are drawn, except in a frame with a material
/// that blends over what is there, moves its depth or places its vertices itself. One that blends
/// by replacing, by a bias too small to see or with the stock position must look the same.
#[test]
fn the_sky_looks_the_same_drawn_before_or_after() -> Result<(), Error> {
    let (device, queue) = device()?;
    let gpu = GpuCx::new(&device, &queue);
    let [after, blended, biased, placed] = [0xff50, 0xff51, 0xff52, 0xff53].map(ModelId);
    let mut setup = base_setup();
    for id in [after, blended, biased, placed] {
        let mut module = MaterialModule::stock_opaque();
        if id == placed {
            module.source.to_mut().push_str(
                "\n@vertex fn own_vertex(v: Vertex) -> Fragment { return world_vertex(v); }\n",
            );
        }
        for pass in &mut module.passes {
            if pass.phase == MaterialPhase::Opaque {
                match id {
                    _ if id == blended => pass.blend = Some(BlendState::REPLACE),
                    _ if id == biased => pass.depth_bias.constant = 1,
                    _ if id == placed => {
                        pass.vertex = "own_vertex";
                        pass.vertex_slack = 0.0;
                    }
                    _ => {}
                }
            }
        }
        setup.register_model(id, quad());
        setup.set_material_module(id, module);
    }
    let sky = amper_render::sky::Sky::default().load(|_| unreachable!())?;
    let projection = rh::proj::directx::perspective(1.2, 1.0, 0.1, 100.0);
    // Its edges cross pixels, and one corner leaves the picture.
    let turned = glam::Quat::from_rotation_z(0.4) * glam::Quat::from_rotation_x(0.7);
    let near = Affine3A::from_rotation_translation(turned, Vec3::new(1.1, 0.3, 0.5));
    // The eye stands at 4, so this is 0.2 before the far plane.
    let distant = Affine3A::from_scale_rotation_translation(
        Vec3::new(40.0, 40.0, 1.0),
        glam::Quat::IDENTITY,
        Vec3::new(0.0, 0.0, -95.8),
    );
    for preset in [Preset::High, Preset::Mobile] {
        let mut renderer = Renderer::new(&gpu, FORMAT, preset, &setup)?;
        let mut picture = |part: Option<(ModelId, Affine3A)>| -> Result<(Vec<u8>, bool), Error> {
            let mut scene = Scene::default();
            scene.set_sky(&sky);
            if let Some((id, at)) = part {
                scene.mesh(id, at, &Look::default());
            }
            let image = capture_through(&gpu, &mut renderer, &scene, projection)?;
            Ok((image, renderer.drew_sky_last()))
        };
        // The bake of the first frame may finish later than its picture.
        picture(None)?;
        let (empty, last) = picture(None)?;
        assert!(last, "{preset:?}: nothing opaque");
        for x in [1.0, -1.0] {
            let side = Affine3A::from_scale(Vec3::new(x, 1.0, 1.0));
            let (expected, last) = picture(Some((after, near * side)))?;
            assert!(last, "{preset:?}, {x}");
            assert!(expected != empty, "{preset:?}, {x}: no quad");
            for id in [blended, biased, placed] {
                let (image, last) = picture(Some((id, near * side)))?;
                assert!(!last, "{preset:?}, {x}, {id:?}");
                assert!(image == expected, "{preset:?}, {x}, {id:?}");
            }
            let (image, last) = picture(Some((after, distant * side)))?;
            assert!(!last, "{preset:?}, {x}: at the far plane");
            assert!(
                image != empty,
                "{preset:?}, {x}: the sky covers the far quad"
            );
        }
    }
    Ok(())
}

/// An instance group splits its draws where mirrored placements stand between others. The sky
/// still waits for all of them, or for none if the group reaches the far plane.
#[test]
fn the_sky_waits_for_a_group_with_mirrored_placements() -> Result<(), Error> {
    use amper_render::multimesh::{MultiMesh, Placement};
    let (device, queue) = device()?;
    let gpu = GpuCx::new(&device, &queue);
    let part = ModelId(0xff50);
    let mut setup = base_setup();
    setup.register_model(part, quad());
    let sky = amper_render::sky::Sky::default().load(|_| unreachable!())?;
    let projection = rh::proj::directx::perspective(1.2, 1.0, 0.1, 100.0);
    let look = Look::default();
    // Two rows of four one-sided quads, every second one mirrored.
    let places = |scale: f32, spread: f32, z: f32| {
        [0, 1, 2, 3, 4, 5, 6, 7].map(|i| {
            let side = if i % 2 == 0 { scale } else { -scale };
            let x = ((i % 4) as f32 - 1.5) * spread;
            let y = ((i / 4) as f32 - 0.5) * spread;
            Affine3A::from_scale_rotation_translation(
                Vec3::new(side, scale, 1.0),
                glam::Quat::IDENTITY,
                Vec3::new(x, y, z),
            )
        })
    };
    let group = |places: [Affine3A; 8]| {
        let mut scene = Scene::default();
        scene.set_sky(&sky);
        let [tint, custom] = look.payload();
        let placements = places.map(|place| Placement::new(place, tint, custom));
        // The corners of a quad lie the square root of two from its middle.
        Arc::new(MultiMesh::new(placements, 1000.0, 1.5, 0.0))
            .submit(&mut scene, part, [0.0; 3], None);
        scene
    };
    let near = places(0.3, 0.9, 0.0);
    let mut single = Scene::default();
    single.set_sky(&sky);
    let mut empty = Scene::default();
    empty.set_sky(&sky);
    for place in near {
        single.mesh(part, place, &look);
    }
    let mut renderer = Renderer::new(&gpu, FORMAT, Preset::High, &setup)?;
    assert_eq!(renderer.opaque_fragments(part), ["amper_opaque_forward"]);
    let mut picture = |scene: &Scene| -> Result<(Vec<u8>, bool), Error> {
        let image = capture_through(&gpu, &mut renderer, scene, projection)?;
        Ok((image, renderer.drew_sky_last()))
    };
    // The bake of the first frame may finish later than its picture.
    picture(&empty)?;
    let (empty, _) = picture(&empty)?;
    let (expected, last) = picture(&single)?;
    assert!(last, "eight instances");
    // The middle of each quad, so that none of them is culled as a back face.
    for x in [-1.35, -0.45, 0.45, 1.35] {
        for y in [-0.45, 0.45] {
            let clip = projection.project_point3(Vec3::new(x, y, -4.0));
            let [px, py] = [clip.x, -clip.y].map(|v| ((v * 0.5 + 0.5) * SIDE as f32) as u32);
            assert_ne!(
                pixel(&expected, px, py),
                pixel(&empty, px, py),
                "no quad at {x}, {y}"
            );
        }
    }
    let (image, last) = picture(&group(near))?;
    assert!(last, "the group");
    assert!(image == expected, "the group looks different");
    let (image, last) = picture(&group(places(10.0, 30.0, -95.8)))?;
    assert!(!last, "the group at the far plane");
    assert!(image != empty, "the sky covers the far group");
    Ok(())
}

/// Scattered placements and a static world are measured on ways of their own.
#[test]
fn scattered_and_static_parts_at_the_far_plane_keep_the_sky_first() -> Result<(), Error> {
    use amper_render::multimesh::{MultiMesh, Placement};
    const PART: ModelId = ModelId(0xff54);
    let (device, queue) = device()?;
    let gpu = GpuCx::new(&device, &queue);
    // The eye stands at 4, so the far plane lies at -96.
    let at = |z: f32| {
        let size = Vec3::new(1.0 - z, 1.0 - z, 1.0);
        Affine3A::from_scale_rotation_translation(size, glam::Quat::IDENTITY, Vec3::Z * z)
    };
    let [near, distant, beyond] = [0.0, -95.8, -300.0].map(at);
    let mut setup = base_setup();
    setup.register_model(PART, quad());
    setup.set_material_module(PART, MaterialModule::stock_opaque());
    let worlds = [near, distant].map(|root| {
        setup.build_static_world(&StaticWorldDesc {
            meshes: vec![(PART, root, Look::default())],
        })
    });
    let sky = amper_render::sky::Sky::default().load(|_| unreachable!())?;
    let projection = rh::proj::directx::perspective(1.2, 1.0, 0.1, 100.0);
    let mut renderer = Renderer::new(&gpu, FORMAT, Preset::High, &setup)?;
    let mut picture = |fill: &dyn Fn(&mut Scene)| -> Result<(Vec<u8>, bool), Error> {
        let mut scene = Scene::default();
        scene.set_sky(&sky);
        fill(&mut scene);
        let image = capture_through(&gpu, &mut renderer, &scene, projection)?;
        Ok((image, renderer.drew_sky_last()))
    };
    // The bake of the first frame may finish later than its picture.
    picture(&|_| {})?;
    let (empty, _) = picture(&|_| {})?;
    for (root, world, waits) in [(near, worlds[0], true), (distant, worlds[1], false)] {
        let (image, last) = picture(&|scene| scene.set_world(world))?;
        assert!(image != empty, "static, sky last: {waits}");
        assert_eq!(last, waits, "static");
        // The group beyond the far plane comes first and is not drawn, so it does not count.
        let (image, last) = picture(&|scene| {
            let places = [beyond, root].map(|root| Placement::new(root, [1.0; 4], [0.0; 4]));
            Arc::new(MultiMesh::new(places, 1.0, 1.5, 0.0)).submit(scene, PART, [0.0; 3], None);
        })?;
        assert!(image != empty, "scattered, sky last: {waits}");
        assert_eq!(last, waits, "scattered");
    }
    Ok(())
}

/// Modules with different sources stay distinct and render their own colour.
#[test]
fn distinct_sources_get_distinct_programs_and_render() -> Result<(), Error> {
    let (device, queue) = device()?;
    let gpu = GpuCx::new(&device, &queue);

    let mut setup = base_setup();
    let left = ModelId(0xff30);
    let right = ModelId(0xff31);
    setup.register_model(left, quad());
    setup.set_material_module(left, colored_module([1.0, 0.0, 0.0]));
    setup.register_model(right, quad());
    setup.set_material_module(right, colored_module([0.0, 0.0, 1.0]));

    let (two_counts, mut renderer) = counts(&gpu, &setup)?;

    let mut one = base_setup();
    one.register_model(left, quad());
    one.set_material_module(left, colored_module([1.0, 0.0, 0.0]));
    let (one_counts, _) = counts(&gpu, &one)?;

    assert!(
        two_counts.materials > one_counts.materials,
        "a second source needs its own pipelines"
    );

    let mut scene = Scene::default();
    scene.mesh(
        left,
        Affine3A::from_translation(Vec3::new(-1.2, 0.0, 0.0)),
        &Look::default(),
    );
    scene.mesh(
        right,
        Affine3A::from_translation(Vec3::new(1.2, 0.0, 0.0)),
        &Look::default(),
    );
    let image = capture(&gpu, &mut renderer, &scene)?;
    assert_eq!(
        pixel(&image, 16, 32),
        [255, 0, 0, 255],
        "left module is red"
    );
    assert_eq!(
        pixel(&image, 48, 32),
        [0, 0, 255, 255],
        "right module is blue"
    );
    Ok(())
}

/// Owned module textures bind before shared ones, on every primitive of a model.
#[test]
fn owned_textures_bind_before_shared_textures_on_every_primitive() -> Result<(), Error> {
    let (device, queue) = device()?;
    let gpu = GpuCx::new(&device, &queue);
    let id = ModelId(0xff60);
    let shared = Arc::new(texture([0, 255, 0]));

    let mut setup = base_setup();
    setup.register_model(id, quad_pair());
    setup.set_material_module_with_textures(
        id,
        owned_then_shared_module(texture([255, 0, 0])),
        vec![Arc::clone(&shared)],
    );

    let (_, mut renderer) = counts(&gpu, &setup)?;
    let mut scene = Scene::default();
    scene.mesh(id, Affine3A::IDENTITY, &Look::default());
    let image = capture(&gpu, &mut renderer, &scene)?;

    assert_eq!(
        pixel(&image, 16, 32),
        [255, 255, 0, 255],
        "first primitive reads the owned red map at 6 and the shared green map at 7"
    );
    assert_eq!(
        pixel(&image, 48, 32),
        [255, 255, 0, 255],
        "second primitive uses the same custom program and binding order"
    );
    Ok(())
}

/// `set_material_module` still uploads owned textures and behaves like the sharing variant
/// with no shared textures, for every primitive of a model.
#[test]
fn module_without_shared_textures_renders_as_before() -> Result<(), Error> {
    let (device, queue) = device()?;
    let gpu = GpuCx::new(&device, &queue);
    let id = ModelId(0xff40);

    let owned_module = || MaterialModule {
        label: "owned red".into(),
        source: r#"
            @group(1) @binding(6) var owned_map: texture_2d<f32>;
            @fragment fn shade(v: Fragment) -> @location(0) vec4<f32> {
                return vec4(textureSample(owned_map, surface_sampler, v.uv).rgb, 1.0);
            }
        "#
        .into(),
        passes: vec![MaterialPass::new(
            MaterialPhase::Opaque,
            "mesh_vertex",
            Some("shade"),
        )],
        textures: vec![texture([255, 0, 0]).into()],
    };

    let mut plain = base_setup();
    plain.register_model(id, quad_pair());
    plain.set_material_module(id, owned_module());

    let mut explicit = base_setup();
    explicit.register_model(id, quad_pair());
    explicit.set_material_module_with_textures(id, owned_module(), Vec::new());

    let (plain_counts, mut plain_renderer) = counts(&gpu, &plain)?;
    let (explicit_counts, _explicit_renderer) = counts(&gpu, &explicit)?;
    assert_eq!(plain_counts.materials, explicit_counts.materials);
    assert_eq!(plain_counts.shader_modules, explicit_counts.shader_modules);

    let mut scene = Scene::default();
    scene.mesh(id, Affine3A::IDENTITY, &Look::default());
    let image = capture(&gpu, &mut plain_renderer, &scene)?;
    assert_eq!(
        pixel(&image, 16, 32),
        [255, 0, 0, 255],
        "first primitive reads its owned texture"
    );
    assert_eq!(
        pixel(&image, 48, 32),
        [255, 0, 0, 255],
        "second primitive reads its owned texture"
    );
    Ok(())
}
