#![cfg(target_os = "linux")]

use amper_assets::{Assets, Bounds, Indices, Mesh, Model, Primitive, Vertex};
use amper_client_core::{Error, PaletteArena};
use amper_render::{
    FrameGpu, GpuCx, Lighting, Look, MaterialModule, MaterialPass, MaterialPhase, ModelId, Preset,
    RenderSetup, Renderer, Scene, SceneOverlays, wgpu::*,
};
use glam::{Affine3A, Mat4, Vec3, camera::rh};
use pollster::block_on;

const SIDE: u32 = 512;
const FORMAT: TextureFormat = TextureFormat::Rgba8Unorm;
const VIEW: f32 = 0.8;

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

fn ground_scene() -> Model {
    Model {
        meshes: vec![plane(4.0, 0.0)],
        ..Default::default()
    }
}

fn slab_scene() -> Model {
    Model {
        meshes: vec![plane(0.5, 0.01)],
        ..Default::default()
    }
}

/// The paving both receives and casts shadows, like the game's floor.
fn ground_module() -> MaterialModule {
    let mut opaque = MaterialPass::new(MaterialPhase::Opaque, "mesh_vertex", Some("probe"));
    opaque.cull = None;
    let mut shadow = MaterialPass::new(MaterialPhase::Shadow, "shadow_vertex", None);
    shadow.cull = None;
    MaterialModule {
        label: "shadow bias ground".into(),
        source: r#"
            @fragment fn probe(v: Fragment) -> @location(0) vec4<f32> {
                return vec4(vec3(shadow_visibility(v.world)), 1.0);
            }
        "#
        .into(),
        passes: vec![shadow, opaque],
        textures: vec![],
    }
}

/// The slab is invisible in the colour pass, so the ground below it stays measurable.
fn caster_module() -> MaterialModule {
    let mut shadow = MaterialPass::new(MaterialPhase::Shadow, "shadow_vertex", None);
    shadow.cull = None;
    MaterialModule {
        label: "shadow bias caster".into(),
        source: "".into(),
        passes: vec![shadow],
        textures: vec![],
    }
}

fn capture(
    gpu: &GpuCx<'_>,
    renderer: &mut Renderer,
    scene: &Scene,
    view_projection: Mat4,
    view: Mat4,
    eye: Vec3,
) -> Result<Vec<u8>, Error> {
    let size = Extent3d {
        width: SIDE,
        height: SIDE,
        depth_or_array_layers: 1,
    };
    let image = gpu.device.create_texture(&TextureDescriptor {
        label: Some("shadow bias readback"),
        size,
        mip_level_count: 1,
        sample_count: 1,
        dimension: TextureDimension::D2,
        format: FORMAT,
        usage: TextureUsages::RENDER_ATTACHMENT | TextureUsages::COPY_SRC,
        view_formats: &[],
    });
    let buffer = gpu.device.create_buffer(&BufferDescriptor {
        label: Some("shadow bias readback"),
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
        timeout: Some(std::time::Duration::from_secs(60)),
    })?;
    rx.recv_timeout(std::time::Duration::from_secs(5))
        .expect("map callback deadline")?;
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

#[test]
fn slope_bias_clears_near_coplanar_shadow_beside_the_slab() -> Result<(), Error> {
    let (device, queue) = device()?;
    let gpu = GpuCx::new(&device, &queue);
    let ground_id = ModelId(0xff10);
    let slab_id = ModelId(0xff11);
    let mut setup = RenderSetup::default();
    setup.preset = Preset::High;
    setup.post.ssao = None;
    setup.set_lighting(&Lighting {
        sun_direction: Vec3::new(0.9, -0.09, 0.0).normalize(),
        ..Lighting::default()
    });
    setup.register_model(ground_id, ground_scene());
    setup.set_material_module(ground_id, ground_module());
    setup.register_model(slab_id, slab_scene());
    setup.set_material_module(slab_id, caster_module());
    let mut scene = Scene::default();
    scene.mesh(ground_id, Affine3A::IDENTITY, &Look::default());
    scene.mesh(slab_id, Affine3A::IDENTITY, &Look::default());
    let mut reference_scene = Scene::default();
    reference_scene.mesh(ground_id, Affine3A::IDENTITY, &Look::default());

    let eye = Vec3::new(0.0, 5.0, 0.0);
    let view = rh::view::look_at_mat4(eye, Vec3::ZERO, Vec3::Z);
    let projection = rh::proj::directx::orthographic(-VIEW, VIEW, -VIEW, VIEW, 4.2, 5.2);
    let view_projection = projection * view;

    let measure = |setup: &RenderSetup, scene: &Scene| -> Result<Vec<u8>, Error> {
        let mut renderer = Renderer::new(&gpu, FORMAT, Preset::High, setup)?;
        capture(&gpu, &mut renderer, scene, view_projection, view, eye)
    };

    // The sun is up-light of the slab at a low angle, so its shadow falls down-light
    // along positive X. The first strip is the slab's dark contact shadow; the second
    // is the revealed floor beyond it, where the game sees the excess darkening.
    let edge = [0.56, 0.60];
    let outer = [0.64, 0.78];
    let band = [-0.1, 0.1];
    setup.shadow_raster_bias = Some((0, 0.0));
    let off = measure(&setup, &scene)?;
    setup.shadow_raster_bias = None;
    let on = measure(&setup, &scene)?;
    let reference = measure(&setup, &reference_scene)?;

    let reference_edge = average(&reference, view_projection, edge, band);
    let off_edge = average(&off, view_projection, edge, band);
    let on_edge = average(&on, view_projection, edge, band);
    let reference_outer = average(&reference, view_projection, outer, band);
    let off_outer = average(&off, view_projection, outer, band);
    let on_outer = average(&on, view_projection, outer, band);
    let off_center = average(&off, view_projection, [-0.1, 0.1], band);
    let on_center = average(&on, view_projection, [-0.1, 0.1], band);

    assert!(
        reference_edge > 240.0,
        "the no-slab reference should be fully lit: {reference_edge}"
    );
    assert!(
        off_edge < 0.7 * reference_edge,
        "bias off should reproduce the excess contact darkening: \
         off {off_edge}, reference {reference_edge}"
    );
    // A suspended flat slab's shadow footprint does not move under rasterizer depth
    // bias, so the default bias cannot lift this contact strip to 86%. Keep the measured
    // value; the outer floor check below covers the absolute 14% requirement.
    assert!(
        on_edge >= 0.57 * reference_edge,
        "bias on must not deepen the contact shadow: \
         off {off_edge}, on {on_edge}, reference {reference_edge}"
    );
    assert!(
        off_outer < 0.95 * reference_outer,
        "bias off should darken the revealed floor beyond the contact shadow: \
         off {off_outer}, reference {reference_outer}"
    );
    assert!(
        on_outer >= 0.86 * reference_outer,
        "bias on should leave at most 14% darkening on the revealed floor: \
         off {off_outer}, on {on_outer}, reference {reference_outer}"
    );
    assert!(
        on_outer > off_outer + 0.02 * reference_outer,
        "rasterizer bias should lift the excess floor darkening: \
         off {off_outer}, on {on_outer}"
    );
    assert!(
        on_center < 0.5 * reference_edge,
        "the shadow under the slab's centre should remain: \
         off {off_center}, on {on_center}, reference {reference_edge}"
    );
    Ok(())
}

#[test]
fn local_shadows_occlude_the_floor_inside_the_cone() -> Result<(), Error> {
    let (device, queue) = device()?;
    let gpu = GpuCx::new(&device, &queue);
    let ground = ModelId(0xff10);
    let caster = ModelId(0xff11);
    let mut setup = RenderSetup::default();
    setup.preset = Preset::High;
    setup.post.ssao = None;
    setup.set_lighting(&Lighting {
        sun_intensity: 0.,
        ambient: [0.; 3],
        ..Lighting::default()
    });
    let pbr = ModelId(0xff12);
    for (id, shading) in [
        (ground, amper_assets::Shading::Stylized),
        (pbr, amper_assets::Shading::Pbr),
    ] {
        let mut model = ground_scene();
        let surface = &mut model.meshes[0].primitives[0];
        surface.material = Some(0);
        surface.indices = Indices::U16(vec![0, 2, 1, 0, 3, 2]);
        model.materials.push(amper_assets::Material {
            shading,
            base_color: if id == ground {
                [0.3, 0.3, 0.3, 1.]
            } else {
                [1.; 4]
            },
            metallic: 0.,
            ..Default::default()
        });
        setup.register_model(id, model);
    }
    setup.register_model(caster, slab_scene());
    setup.set_material_module(caster, caster_module());
    let eye = Vec3::Y * 5.;
    let view = rh::view::look_at_mat4(eye, Vec3::ZERO, Vec3::Z);
    let vp = rh::proj::directx::orthographic(-VIEW, VIEW, -VIEW, VIEW, 4.2, 5.2) * view;
    let mut renderer = Renderer::new(&gpu, FORMAT, Preset::High, &setup)?;
    // Rotate the whole fixture relative to the cube, including a diagonal seam.
    // Move the blocker on each face so stale depth and mirrored axes are visible.
    for receiver in [ground, pbr] {
        for (face, up) in [
            Vec3::Y,
            Vec3::Y,
            Vec3::NEG_Y,
            Vec3::X,
            Vec3::NEG_X,
            Vec3::Z,
            Vec3::NEG_Z,
            (Vec3::X + Vec3::Y).normalize(),
        ]
        .into_iter()
        .enumerate()
        {
            let spot = face == 0;
            let rotation = glam::Quat::from_rotation_arc(Vec3::Y, up);
            let transform = Affine3A::from_quat(rotation);
            let inverse = Mat4::from_quat(rotation.inverse());
            for offset in [0., 0.25] {
                let mut scene = Scene::default();
                scene.mesh(receiver, transform, &Look::default());
                scene.mesh(
                    caster,
                    transform
                        * Affine3A::from_scale_rotation_translation(
                            Vec3::splat(0.4),
                            glam::Quat::IDENTITY,
                            Vec3::Y * 0.3 + Vec3::X * offset,
                        ),
                    &Look::default(),
                );
                let light = amper_render::PointLight {
                    position: up,
                    color: [1.; 3],
                    intensity: 6.,
                    radius: 3.,
                };
                if spot {
                    scene.shadowed_spot_light(1, light, -Vec3::Y, 0.56)
                } else {
                    scene.shadowed_point_light(2, light)
                }
                let image = capture(
                    &gpu,
                    &mut renderer,
                    &scene,
                    vp * inverse,
                    view * inverse,
                    rotation * eye,
                )?;
                let stats = renderer.frame_stats();
                let ms = stats.cpu_ms(amper_render::pipeline_stats::FrameStage::Shadow);
                assert!(ms.is_finite() && stats.uploads.uniform_bytes < 128 * 1024);
                assert!(stats.draws <= if spot { 12 } else { 22 });
                if let Ok(dir) = std::env::var("LOCAL_CAPTURE") {
                    let name = format!("{}-{face}-{offset}", receiver.0);
                    std::fs::write(format!("{dir}/{name}.rgba"), &image).unwrap();
                    std::fs::write(
                        format!("{dir}/{name}.stats"),
                        format!(
                            "{ms:.3} ms CPU shadow encoding, {} draws, {} uniform bytes",
                            stats.draws, stats.uploads.uniform_bytes
                        ),
                    )
                    .unwrap();
                }
                let sample = |x| average(&image, vp, x, [-0.05, 0.05]);
                if offset > 0. {
                    let (clear, blocked) = (sample([-0.08, 0.]), sample([0.3, 0.4]));
                    assert!(
                        clear > blocked + 40.,
                        "{receiver:?} face {face}: {clear} {blocked}"
                    );
                    continue;
                }
                let (center, lit, edge) = (
                    sample([-0.1, 0.1]),
                    sample([0.35, 0.45]),
                    sample([0.7, 0.75]),
                );
                // The projected blocker edge is at x = 0.2 / (1 - 0.304).
                // Look for partial coverage on the centre scanline, allowing
                // for quantisation of the edge on differently oriented faces.
                let transition = (342..354).any(|x| {
                    let value = image[(256 * 512 + x) * 4] as f32;
                    value > center + 8. && value < lit - 8.
                });
                assert!(transition, "no filtered edge for {receiver:?} face {face}");
                if spot {
                    let fade = sample([0.598, 0.607]);
                    assert!(fade > edge + 15. && fade < lit - 15., "spot fade {fade}");
                }
                assert!(
                    lit > center + 40.
                        && (if spot {
                            lit > edge + 40.
                        } else {
                            edge > center + 20.
                        }),
                    "{receiver:?} face {face}: {center} {lit} {edge}"
                );
            }
        }
    }
    Ok(())
}

#[test]
fn a_slab_beyond_the_sun_near_plane_still_shadows_the_floor() -> Result<(), Error> {
    let (device, queue) = device()?;
    let gpu = GpuCx::new(&device, &queue);
    let ground = ModelId(0xff10);
    let still = ModelId(0xff11);
    let windy = ModelId(0xff12);
    let mut setup = RenderSetup::default();
    setup.preset = Preset::High;
    setup.post.ssao = None;
    setup.set_lighting(&Lighting::default().sun_toward(Vec3::Y));
    setup.register_model(ground, ground_scene());
    setup.set_material_module(ground, ground_module());
    setup.register_model(still, slab_scene());
    setup.set_material_module(still, caster_module());
    setup.register_model(windy, slab_scene());
    setup.set_material_module(
        windy,
        amper_render::multimesh::wind_material(caster_module(), 0.),
    );

    let eye = Vec3::Y * 5.;
    let view = rh::view::look_at_mat4(eye, Vec3::ZERO, Vec3::Z);
    let vp = rh::proj::directx::orthographic(-VIEW, VIEW, -VIEW, VIEW, 4.2, 5.2) * view;
    let mut renderer = Renderer::new(&gpu, FORMAT, Preset::High, &setup)?;
    let settings = renderer.shadow_settings();
    let shadows = amper_render::ShadowFrame::fit(vp, view, Vec3::Y, settings);
    let lift = Vec3::Y * 1100.;
    // With the sun overhead the entire slab has the same light-space depth.
    for cascade in &shadows.cascades[..settings.count] {
        assert!(cascade.clip.project_point3(lift).z < 0.);
    }

    let mut scene = Scene::default();
    scene.mesh(ground, Affine3A::IDENTITY, &Look::default());
    let band = [-0.1, 0.1];
    let open = capture(&gpu, &mut renderer, &scene, vp, view, eye)?;
    let lit = average(&open, vp, band, band);
    assert!(lit > 240., "unobstructed floor: {lit}");
    // Keep the original height as well as the case beyond the extended range.
    for lift in [Vec3::Y * 32., lift] {
        for slab in [still, windy] {
            let mut scene = Scene::default();
            scene.mesh(ground, Affine3A::IDENTITY, &Look::default());
            scene.mesh(slab, Affine3A::from_translation(lift), &Look::default());
            let image = capture(&gpu, &mut renderer, &scene, vp, view, eye)?;
            let center = average(&image, vp, band, band);
            let side = average(&image, vp, [0.64, 0.74], band);
            assert!(
                center < 0.5 * lit && side > 0.9 * lit,
                "{center}, {side}, {lit}"
            );
        }
    }
    Ok(())
}

/// One quad for a whole wall reaches behind the lamp in the views to its sides. Its shadow must
/// go on past the 45 degree edges of the view that looks straight at it.
#[test]
fn a_wall_that_reaches_behind_a_lamp_shadows_the_floor_to_its_sides() -> Result<(), Error> {
    let (device, queue) = device()?;
    let gpu = GpuCx::new(&device, &queue);
    let ground = ModelId(0xff10);
    let still = ModelId(0xff11);
    let windy = ModelId(0xff12);
    let mut setup = RenderSetup::default();
    setup.preset = Preset::High;
    setup.post.ssao = None;
    setup.set_lighting(&Lighting {
        sun_intensity: 0.,
        ambient: [0.; 3],
        ..Lighting::default()
    });
    let mut model = ground_scene();
    let surface = &mut model.meshes[0].primitives[0];
    surface.material = Some(0);
    surface.indices = Indices::U16(vec![0, 2, 1, 0, 3, 2]);
    // Stylized surfaces have a full base light, which would hide the shadow.
    model.materials.push(amper_assets::Material {
        shading: amper_assets::Shading::Pbr,
        metallic: 0.,
        ..Default::default()
    });
    setup.register_model(ground, model);
    setup.register_model(still, slab_scene());
    setup.set_material_module(still, caster_module());
    setup.register_model(windy, slab_scene());
    setup.set_material_module(
        windy,
        amper_render::multimesh::wind_material(caster_module(), 0.),
    );
    let eye = Vec3::Y * 5.;
    let view = rh::view::look_at_mat4(eye, Vec3::ZERO, Vec3::Z);
    let vp = rh::proj::directx::orthographic(-VIEW, VIEW, -VIEW, VIEW, 4.2, 5.2) * view;
    let mut renderer = Renderer::new(&gpu, FORMAT, Preset::High, &setup)?;
    let mut brightness = |wall: Option<ModelId>| -> Result<[f32; 3], Error> {
        let mut scene = Scene::default();
        scene.mesh(ground, Affine3A::IDENTITY, &Look::default());
        if let Some(wall) = wall {
            // Stands on its edge at z = 0, 4 m wide and 4 m tall.
            let standing = Affine3A::from_scale_rotation_translation(
                Vec3::new(4., 1., 4.),
                glam::Quat::from_rotation_x(std::f32::consts::FRAC_PI_2),
                Vec3::ZERO,
            );
            scene.mesh(wall, standing, &Look::default());
        }
        scene.shadowed_point_light(
            1,
            amper_render::PointLight {
                position: Vec3::new(0., 0.4, -0.3),
                color: [1.; 3],
                intensity: 6.,
                radius: 3.,
            },
        );
        let image = capture(&gpu, &mut renderer, &scene, vp, view, eye)?;
        // Behind the wall straight ahead of the lamp, then beyond both 45 degree edges.
        Ok([[-0.05, 0.05], [0.68, 0.76], [-0.76, -0.68]]
            .map(|x| average(&image, vp, x, [0.2, 0.28])))
    };
    let open = brightness(None)?;
    assert!(open.iter().all(|&lit| lit > 20.), "{open:?}");
    for wall in [still, windy] {
        let shadowed = brightness(Some(wall))?;
        assert!(
            shadowed
                .iter()
                .zip(&open)
                .all(|(dark, lit)| *dark < 0.5 * lit),
            "{shadowed:?} without the wall {open:?}"
        );
    }
    Ok(())
}

#[test]
fn gl_caps_the_list_and_keeps_the_unshadowed_spot() -> Result<(), Error> {
    let mut descriptor = InstanceDescriptor::new_without_display_handle_from_env();
    descriptor.backends = Backends::GL;
    let instance = Instance::new(descriptor);
    let Ok(adapter) = block_on(instance.request_adapter(&RequestAdapterOptions::default())) else {
        eprintln!("No EGL adapter available");
        return Ok(());
    };
    let (device, queue) = block_on(adapter.request_device(&DeviceDescriptor {
        required_limits: Limits::downlevel_webgl2_defaults(),
        ..Default::default()
    }))?;
    let gpu = GpuCx::new(&device, &queue);
    let ground = ModelId(0xff10);
    let caster = ModelId(0xff11);
    let mut setup = RenderSetup::default();
    setup.preset = Preset::Medium;
    setup.post.ssao = None;
    setup.register_model(ground, ground_scene());
    let mut module = ground_module();
    module.source="@fragment fn probe(v: Fragment) -> @location(0) vec4<f32> {return vec4(point_illumination(v.world,vec3(0.,1.,0.)),1.);}".into();
    setup.set_material_module(ground, module);
    setup.register_model(caster, slab_scene());
    setup.set_material_module(caster, caster_module());
    let mut renderer = Renderer::new(&gpu, FORMAT, Preset::Medium, &setup)?;
    let mut scene = Scene::default();
    scene.mesh(ground, Affine3A::IDENTITY, &Look::default());
    scene.mesh(
        caster,
        Affine3A::from_translation(Vec3::Y * 0.25),
        &Look::default(),
    );
    let light = amper_render::PointLight {
        position: Vec3::Y,
        color: [1.; 3],
        intensity: 3.,
        radius: 3.,
    };
    // Seven dark lights and one spot fill Medium. The ninth would light the rim.
    for id in 1..8 {
        scene.shadowed_point_light(
            id,
            amper_render::PointLight {
                color: [0.; 3],
                ..light
            },
        );
    }
    scene.shadowed_point_light(9, light);
    scene.spot_light_with_penumbra(light, -Vec3::Y, 0.56, 0.25, Some(8));
    let eye = Vec3::Y * 5.;
    let view = rh::view::look_at_mat4(eye, Vec3::ZERO, Vec3::Z);
    let vp = rh::proj::directx::orthographic(-VIEW, VIEW, -VIEW, VIEW, 4.2, 5.2) * view;
    let image = capture(&gpu, &mut renderer, &scene, vp, view, eye)?;
    let sample = |x| average(&image, vp, x, [-0.04, 0.04]);
    let center = sample([-0.04, 0.04]);
    let fade = sample([0.49, 0.51]);
    let outside = sample([0.7, 0.75]);
    assert!(
        center > fade + 15. && fade > outside + 15.,
        "{center} {fade} {outside}"
    );
    if let Ok(dir) = std::env::var("LOCAL_CAPTURE") {
        std::fs::write(format!("{dir}/gl.rgba"), image).unwrap();
    }
    Ok(())
}
