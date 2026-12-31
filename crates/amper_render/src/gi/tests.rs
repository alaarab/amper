use super::*;
use std::time::Duration;

const SIDE: u32 = 96;
const SIZE: u64 = SIDE as u64 * SIDE as u64 * 16;

// Run the actual material resolve on the visible surfaces of an open-front room.
const IMAGE: &str = r"
@group(0) @binding(1) var<storage,read_write> pixels:array<vec4f>;
@compute @workgroup_size(8,8)
fn image(@builtin(global_invocation_id) id:vec3u){
    let uv=(vec2f(id.xy)+0.5)/96.*2.-1.;
    if frame.gi[423].z>0. {
        let ground=vec3f(uv.x*8.,0.,uv.y*8.);
        pixels[id.x+96u*id.y]=vec4f(gi_sample(ground,vec3f(0.,1.,0.)),1.);
        return;
    }
    let d=vec3f(uv.x,-uv.y,-2.);
    let t=min(3.,2./max(abs(d.x),abs(d.y)));
    let p=vec3f(0.,0.,4.)+d*t;
    var n=vec3f(0.,0.,1.);
    if t<3. {
        n=select(vec3f(0.,-sign(d.y),0.),vec3f(-sign(d.x),0.,0.),abs(d.x)>abs(d.y));
    }
    // Pixel centres on a crease belong to one face. Keep the sample
    // inside that face so roundoff cannot put it in the neighbouring wall.
    let surface=clamp(p,vec3f(-1.9999),vec3f(1.9999));
    let irradiance=gi_sample(surface,n);
    var albedo=vec3f(0.78);
    if n.x>0. {albedo=vec3f(1.,0.,0.);}
    if n.x<0. {albedo=vec3f(0.,1.,0.);}
    let color=select(irradiance*albedo,irradiance,frame.gi[1].w>0.);
    pixels[id.x+96u*id.y]=vec4f(color,1.);
}";
fn room() -> Vec<Solid> {
    let wall = |center, half_extent, albedo| Solid {
        center,
        half_extent,
        albedo,
    };
    let white = Vec3::splat(0.78);
    vec![
        wall(-Vec3::X * 2.1, Vec3::new(0.1, 2., 2.), Vec3::X),
        wall(Vec3::X * 2.1, Vec3::new(0.1, 2., 2.), Vec3::Y),
        wall(-Vec3::Y * 2.1, Vec3::new(2., 0.1, 2.), white),
        wall(Vec3::Y * 2.1, Vec3::new(2., 0.1, 2.), white),
        wall(-Vec3::Z * 2.1, Vec3::new(2., 2., 0.1), white),
    ]
}
fn save(name: &str, pixels: &[[f32; 4]]) {
    if let Ok(dir) = std::env::var("AMPER_GI_CAPTURE") {
        let file = std::fs::File::create(format!("{dir}/{name}.png")).unwrap();
        let mut png = png::Encoder::new(file, SIDE, SIDE);
        png.set_color(png::ColorType::Rgb);
        png.set_depth(png::BitDepth::Eight);
        let rgb: Vec<_> = pixels
            .iter()
            .flat_map(|p| p[..3].iter().map(|x| (255. * (x / (1. + x)).sqrt()) as u8))
            .collect();
        png.write_header().unwrap().write_image_data(&rgb).unwrap();
    }
}

#[test]
fn cornell() {
    let mut desc = InstanceDescriptor::new_without_display_handle_from_env();
    desc.backends = Backends::VULKAN | Backends::METAL;
    let instance = Instance::new(desc);
    let adapter = pollster::block_on(instance.request_adapter(&Default::default())).unwrap();
    eprintln!("{:?}", adapter.get_info());
    let (d, q) = pollster::block_on(adapter.request_device(&DeviceDescriptor {
        required_features: adapter.features() & Features::TIMESTAMP_QUERY,
        ..Default::default()
    }))
    .unwrap();
    let gpu = GpuCx::new(&d, &q);
    let shader = include_str!("../../shaders/gi_resolve.wgsl");
    let src = format!(
        "struct TestFrame {{gi:array<vec4f,768>,}} @group(0) @binding(0) var<uniform> frame:TestFrame; {shader} {IMAGE}"
    );
    // The second pipeline is the form a D3D12 device compiles: one shared call into each grid.
    // Every image below is resolved through both, and they must agree.
    let d3d12 = crate::geometry::d3d12_wgsl(std::borrow::Cow::Borrowed(&src));
    assert_ne!(d3d12, src);
    let pipelines = [src.as_str(), &d3d12].map(|source| {
        let module = d.create_shader_module(ShaderModuleDescriptor {
            label: None,
            source: ShaderSource::Wgsl(source.into()),
        });
        d.create_compute_pipeline(&ComputePipelineDescriptor {
            label: None,
            layout: None,
            module: &module,
            entry_point: None,
            compilation_options: Default::default(),
            cache: None,
        })
    });
    let buffer = |size, usage| {
        d.create_buffer(&BufferDescriptor {
            size,
            usage,
            mapped_at_creation: false,
            label: None,
        })
    };
    let frame = buffer(2 * BYTES, BufferUsages::UNIFORM | BufferUsages::COPY_DST);
    let pixels = buffer(SIZE, BufferUsages::STORAGE | BufferUsages::COPY_SRC);
    let staging = buffer(SIZE, BufferUsages::COPY_DST | BufferUsages::MAP_READ);
    let groups = pipelines.each_ref().map(|pipeline| {
        d.create_bind_group(&BindGroupDescriptor {
            label: None,
            layout: &pipeline.get_bind_group_layout(0),
            entries: &[
                BindGroupEntry {
                    binding: 0,
                    resource: frame.as_entire_binding(),
                },
                BindGroupEntry {
                    binding: 1,
                    resource: pixels.as_entire_binding(),
                },
            ],
        })
    });
    let resolve_with = |form: usize| {
        let mut e = d.create_command_encoder(&Default::default());
        {
            let mut pass = e.begin_compute_pass(&Default::default());
            pass.set_pipeline(&pipelines[form]);
            pass.set_bind_group(0, &groups[form], &[]);
            pass.dispatch_workgroups(SIDE / 8, SIDE / 8, 1);
        }
        e.copy_buffer_to_buffer(&pixels, 0, &staging, 0, SIZE);
        let (tx, rx) = std::sync::mpsc::channel();
        let cmd = e.finish();
        let index = q.submit([cmd]);
        staging
            .slice(..)
            .map_async(MapMode::Read, move |r| tx.send(r).unwrap());
        d.poll(PollType::Wait {
            submission_index: Some(index),
            timeout: Some(Duration::from_secs(20)),
        })
        .unwrap();
        rx.recv_timeout(Duration::from_secs(5)).unwrap().unwrap();
        let result =
            bytemuck::cast_slice::<u8, [f32; 4]>(&staging.slice(..).get_mapped_range().unwrap())
                .to_vec();
        staging.unmap();
        result
    };
    let resolve = || {
        let image = resolve_with(0);
        for (pixel, (separate, shared)) in image.iter().zip(resolve_with(1)).enumerate() {
            for channel in 0..4 {
                let (a, b) = (separate[channel], shared[channel]);
                assert!(
                    (a - b).abs() <= 1e-5 * a.abs().max(1.),
                    "pixel {pixel}: {separate:?} with separate calls, {shared:?} with a shared call"
                );
            }
        }
        image
    };

    // Exercise the actual material resolve with no probe support. The only
    // possible contribution is the sky above locally exposed terrain.
    let mut terrain = crate::Scene::default();
    let a = Vec3::new(-8., 0., -8.);
    let b = Vec3::new(8., 0., -8.);
    let c = Vec3::new(-8., 0., 8.);
    let d_corner = Vec3::new(8., 0., 8.);
    terrain
        .gi_terrain
        .extend([([a, c, b], Vec3::ONE), ([b, c, d_corner], Vec3::ONE)]);
    let mut field = voxels::Field::default();
    let assets = amper_assets::Assets::default();
    let building = std::sync::Arc::new(crate::primitives::cuboid());
    let mut baseline = Vec::new();
    for (name, x) in [
        ("bare", None),
        ("distant", Some(500.)),
        ("building", Some(1.)),
        ("removed", None),
        ("roof", None),
    ] {
        terrain.gi_meshes.clear();
        if let Some(x) = x {
            terrain.gi_meshes.push(StaticMesh {
                model: building.clone(),
                revision: 0,
                transform: glam::Affine3A::from_translation(Vec3::new(x, 0., 1.)),
            });
        }
        field.update(&terrain, &assets, Vec3::ZERO, Volume::default());
        let mut rows = [[0f32; 4]; 768];
        rows[0][3] = 1.;
        rows[332..420].copy_from_slice(field.visibility());
        rows[376][..3].copy_from_slice(&[0.25, 0.5, 1.]);
        rows[423] = [0., 128., 1., 0.];
        if name == "roof" {
            rows[3][0] = 1.;
            rows[4] = [1., 2., 1., 0.];
            rows[5] = [1., 0.1, 1., 0.];
        }
        q.write_buffer(&frame, 0, bytemuck::cast_slice(&rows));
        let image = resolve();
        save(&format!("stream-{name}"), &image);
        if name == "bare" {
            assert!(image.iter().all(|p| p[2] == 1.));
            baseline = image;
        } else if matches!(name, "building" | "roof") {
            assert_eq!(image[54 * 96 + 54][2], 0.);
            assert_eq!(image[..48 * 96], baseline[..48 * 96]);
        } else {
            assert_eq!(image, baseline);
        }
    }
    q.write_buffer(&frame, 420 * 16, bytemuck::cast_slice(&[[0f32; 4]; 348]));
    let camera = std::cell::Cell::new(Vec3::Z * 4.);
    let render = |gi: &mut Gi, x: f32, frames: usize| {
        let light = PointLight {
            position: Vec3::new(x, 0.3, 0.),
            color: [1.; 3],
            radius: 8.,
            intensity: 12.,
        };
        for _ in 0..frames {
            let mut e = d.create_command_encoder(&Default::default());
            gi.encode(
                &q,
                &mut e,
                &View {
                    eye: camera.get(),
                    ..Default::default()
                },
                &[light],
                (&frame, 0),
                false,
            );
            q.submit([e.finish()]);
        }
        resolve()
    };
    for preset in [Preset::Mobile, Preset::Medium, Preset::High] {
        let Some(mut gi) = Gi::new(
            &gpu,
            preset,
            Volume {
                half_extent: Vec3::splat(2.),
                ..Default::default()
            },
            &room(),
        )
        .unwrap() else {
            assert_eq!(preset, Preset::Mobile);
            continue;
        };
        assert!(gi.buffer_bytes() < 280 * 1024);
        let timer = gi.timer.take();
        gi.volume.budget_us = 100_000;
        let first = render(&mut gi, -1.3, 1);
        gi.volume.budget_us = 1000;
        let left = render(&mut gi, -1.3, 95);
        if preset == Preset::Medium {
            // All probes ran at full ray count on frame one. Later bounces
            // illuminate neutral surfaces beyond the first reflection.
            assert!(left[48 * 96 + 26][0] > first[48 * 96 + 26][0]);
        }
        let right = render(&mut gi, 1.3, 96);
        let a = 48 * 96 + 26;
        let b = 48 * 96 + 69;
        eprintln!("{preset:?} {:?} {:?}", left[a], right[b]);
        save(&format!("{preset:?}-left"), &left);
        save(&format!("{preset:?}-right"), &right);
        assert!(left[a][0] > left[a][1] * 1.3 && right[b][1] > right[b][0] * 1.3);
        assert!(left[a][0] > right[a][0] * 1.5);

        for _ in 0..300 {
            let image = render(&mut gi, 1.3, 1);
            assert!(
                image
                    .iter()
                    .zip(&right)
                    .all(|(p, q)| p.iter().zip(q).all(|(x, y)| (x - y).abs() < 0.005))
            );
        }
        let mut walls = room();
        walls.push(Solid {
            center: Vec3::ZERO,
            half_extent: Vec3::new(0.005, 3., 3.),
            albedo: Vec3::splat(0.8),
        });
        gi.set_solids(&walls).unwrap();
        let sealed = render(&mut gi, -1.3, 1);
        for row in sealed.as_chunks::<96>().0 {
            assert!(row[48..].iter().all(|p| p[..3].iter().all(|c| *c < 0.001)));
        }
        save(&format!("{preset:?}-sealed"), &sealed);
        assert!(
            sealed[a][0] > 0.1 && sealed[b][..3].iter().all(|x| *x < 0.001),
            "{:?}",
            sealed[b]
        );
        walls.last_mut().unwrap().center.x = -0.25;
        gi.set_solids(&walls).unwrap();
        let moved = render(&mut gi, -1.3, 1);
        assert!(
            moved
                .as_chunks::<96>()
                .0
                .iter()
                .all(|row| row[48..].iter().all(|p| p[..3].iter().all(|x| *x < 0.001)))
        );
        gi.set_solids(&room()).unwrap();
        let open = render(&mut gi, 1.3, 1);
        assert!(open[b][1] > 0.1);
        gi.debug = DebugView::Irradiance;
        save(
            &format!("{preset:?}-irradiance"),
            &render(&mut gi, -1.3, 96),
        );
        gi.debug = DebugView::Probes;
        save(&format!("{preset:?}-probes"), &render(&mut gi, -1.3, 1));
        gi.debug = DebugView::Off;
        let before = render(&mut gi, -1.3, 1);
        gi.volume.half_extent.x = 2.001;
        let after = render(&mut gi, -1.3, 1);
        assert!((before[a][0] - after[a][0]).abs() < 0.02);
        gi.volume.half_extent.x = 20.;
        gi.volume.budget_us = 1000;
        let mut last = 0.;
        for i in 0..32 {
            camera.set(Vec3::new(0.35 + i as f32 * 0.01, 0., 4.));
            let pan = render(&mut gi, -1.3, 1);
            let energy = pan[48 * 96 + 48][0];
            assert!(energy > 0.);
            assert!(pan[48 * 96 + 6][0] > 0.001 && pan[48 * 96 + 89][1] > 0.001);
            if i > 0 {
                assert!((last - energy).abs() < 0.1);
            }
            last = energy;
            if i == 14 || i == 16 {
                save(&format!("{preset:?}-pan-{i}"), &pan);
            }
        }
        camera.set(Vec3::new(50., 0., 4.));
        let away = render(&mut gi, -1.3, 1);
        assert_eq!(away[48 * 96 + 48][0], 0.);
        camera.set(Vec3::Z * 4.);
        assert!(render(&mut gi, -1.3, 1)[48 * 96 + 48][0] > 0.);
        gi.volume.budget_us = 1000;
        // With the same camera, rays and moving occluder, secondary
        // illumination must survive consecutive proxy edits.
        let mut single = Gi::new(&gpu, preset, gi.volume, &room()).unwrap().unwrap();
        single.timer = None;
        single.bounce = 0.;
        let mut moving = room();
        moving.push(Solid {
            center: Vec3::ZERO,
            half_extent: Vec3::splat(0.16),
            albedo: Vec3::splat(0.7),
        });
        let mut extra = 0.;
        for i in 0..24 {
            camera.set(Vec3::new(0.4 + i as f32 * 0.01, 0., 4.));
            moving.last_mut().unwrap().center = Vec3::new(0.6 + i as f32 * 0.02, -1.2, 0.2);
            gi.set_solids(&moving).unwrap();
            single.set_solids(&moving).unwrap();
            let x = -1.2 + i as f32 * 0.02;
            let full = render(&mut gi, x, 1);
            let direct = render(&mut single, x, 1);
            if i >= 16 {
                extra += full[a][0] - direct[a][0];
            }
        }
        assert!(
            extra > 0.01,
            "{preset:?} lost secondary bounce during motion: {extra}"
        );
        gi.set_solids(&room()).unwrap();
        camera.set(Vec3::Z * 4.);
        // Cold start with the minimum allowance. Only the ceiling can
        // supply red, only the floor supplies blue, and the walls green.
        let mut sparse = Gi::new(
            &gpu,
            preset,
            Volume {
                half_extent: Vec3::splat(2.),
                budget_us: 1,
                ..Default::default()
            },
            &[],
        )
        .unwrap()
        .unwrap();
        sparse.timer = None;
        moving[0].albedo = Vec3::Y;
        moving[2].albedo = Vec3::Z;
        moving[3].albedo = Vec3::X;
        moving[4].albedo = Vec3::ZERO;
        for i in 0..128 {
            let x = (i as f32 * 0.05).sin() * 0.15;
            moving.last_mut().unwrap().center = Vec3::new(1.6 + x, -1.5, 0.);
            sparse.set_solids(&moving).unwrap();
            camera.set(Vec3::new(x, 0., 4.));
            let image = render(&mut sparse, x, 1);
            if i >= 32 {
                let center = image[48 * 96 + 48];
                assert!(
                    center[..3].iter().all(|c| *c > 0.001),
                    "{preset:?} frame {i}: {center:?}"
                );
            }
            if i == 127 {
                save(&format!("{preset:?}-minimum"), &image);
            }
        }
        camera.set(Vec3::Z * 4.);
        // Isolate sky and emission from the point light by placing it out of range.
        let mut field = Gi::new(
            &gpu,
            preset,
            Volume {
                half_extent: Vec3::splat(2.),
                budget_us: 100_000,
                ..Default::default()
            },
            &[],
        )
        .unwrap()
        .unwrap();
        field.timer = None;
        field.sky = Vec3::ONE;
        let open = render(&mut field, 100., 2);
        let mut scene = crate::Scene::default();
        let assets = amper_assets::Assets::default();
        let mut roof = crate::primitives::plane();
        roof.meshes[0].primitives[0].material = Some(0);
        let mat = amper_assets::Material {
            emissive: [1., 0., 0.],
            emissive_strength: 2.,
            ..Default::default()
        };
        roof.materials.push(mat);
        scene.gi_meshes.push(StaticMesh {
            model: roof.into(),
            revision: 1,
            transform: glam::Affine3A::from_scale_rotation_translation(
                Vec3::splat(32.),
                glam::Quat::IDENTITY,
                Vec3::Y * 2.,
            ),
        });
        field.sync(&scene, &assets, camera.get(), &q);
        let covered = render(&mut field, 100., 12);
        let sample = 48 + 48 * 96;
        assert!(covered[sample][1] < open[sample][1] * 0.5, "sky occlusion");
        assert!(
            covered[sample][0] > covered[sample][1] + 0.1,
            "surface emission"
        );
        scene.gi_meshes[0].transform.translation.x = 40.;
        field.sync(&scene, &assets, camera.get(), &q);
        let cleared = render(&mut field, 100., 12);
        assert!(
            cleared[sample][1] > open[sample][1] * 0.9,
            "old cells remain"
        );
        if preset == Preset::Medium {
            // Move a full cell per frame on the smallest allowance. Count
            // valid samples on the newly exposed edge, not only the image centre.
            let mut travel = Gi::new(
                &gpu,
                preset,
                Volume {
                    half_extent: Vec3::splat(100.),
                    budget_us: 100_000,
                    ..Default::default()
                },
                &[],
            )
            .unwrap()
            .unwrap();
            travel.timer = None;
            travel.rays = 16;
            travel.sky = Vec3::ONE;
            camera.set(Vec3::ZERO);
            render(&mut travel, 100., 1);
            travel.volume.budget_us = 1;
            for frame in 1..=20 {
                camera.set(Vec3::X * frame as f32);
                render(&mut travel, 100., 1);
                let request = BakeRequest::default();
                let mut encoder = d.create_command_encoder(&Default::default());
                travel.capture(&d, &mut encoder, request.clone());
                let submitted = q.submit([encoder.finish()]);
                d.poll(PollType::Wait {
                    submission_index: Some(submitted),
                    timeout: Some(Duration::from_secs(20)),
                })
                .unwrap();
                let json = request.get().unwrap().as_ref().unwrap().to_json();
                let snapshot: serde_json::Value = serde_json::from_str(&json).unwrap();
                let probes = snapshot["probes"].as_array().unwrap();
                for pair in probes[76..332].as_chunks::<2>().0 {
                    assert!(
                        pair[0][3].as_f64().unwrap() > 0. && pair[1][0].as_f64().unwrap() > 0.25,
                        "frame {frame}"
                    );
                }
            }
            camera.set(Vec3::Z * 4.);
        }
        gi.timer = timer;
        if gi.timer.is_some() {
            let mut times = Vec::new();
            for _ in 0..31 {
                render(&mut gi, -1.3, 1);
                if let Some(t) = gi.last_update_ns() {
                    times.push(t);
                }
            }
            assert!(!times.is_empty());
            times.sort_unstable();
            let median = times[times.len() / 2];
            eprintln!(
                "{preset:?}: median compute {median} ns, {} bytes",
                gi.buffer_bytes()
            );
            // Software Vulkan is a correctness runner. Hardware must keep
            // the median near the requested millisecond, with query slack.
            let ceiling = if adapter.get_info().device_type == DeviceType::Cpu {
                20_000_000
            } else {
                3_000_000
            };
            assert!(median < ceiling);
        }
    }
}

#[test]
fn gameplay() -> Result<(), amper_client_core::Error> {
    use crate::{
        FrameGpu, Lighting, Look, ModelId, RenderSetup, Renderer, Scene, SceneOverlays, primitives,
    };
    use amper_assets::Assets;
    use amper_client_core::{FrameTime, PaletteArena};
    use glam::{Affine3A, Quat, camera::rh};
    let mut desc = InstanceDescriptor::new_without_display_handle_from_env();
    desc.backends = Backends::VULKAN | Backends::METAL;
    let instance = Instance::new(desc);
    let adapter = pollster::block_on(instance.request_adapter(&Default::default()))?;
    let features = adapter.features()
        & (Features::TIMESTAMP_QUERY | Features::TIMESTAMP_QUERY_INSIDE_ENCODERS);
    let (d, q) = pollster::block_on(adapter.request_device(&DeviceDescriptor {
        required_features: features,
        ..Default::default()
    }))?;
    let gpu = GpuCx::new(&d, &q);
    let assets = Assets::default();
    let palettes = PaletteArena::new(0, 0);
    let format = TextureFormat::Rgba8Unorm;
    let size = Extent3d {
        width: 1280,
        height: 720,
        depth_or_array_layers: 1,
    };
    let image = d.create_texture(&TextureDescriptor {
        label: Some("GI room"),
        size,
        mip_level_count: 1,
        sample_count: 1,
        dimension: TextureDimension::D2,
        format,
        usage: TextureUsages::RENDER_ATTACHMENT | TextureUsages::COPY_SRC,
        view_formats: &[],
    });
    let target = image.create_view(&Default::default());
    let buffer = |size, usage| {
        d.create_buffer(&BufferDescriptor {
            label: None,
            size,
            usage,
            mapped_at_creation: false,
        })
    };
    let bytes = u64::from(size.width * size.height) * 4;
    let readback = buffer(bytes, BufferUsages::MAP_READ | BufferUsages::COPY_DST);
    let times = features
        .contains(Features::TIMESTAMP_QUERY_INSIDE_ENCODERS)
        .then(|| {
            (
                d.create_query_set(&QuerySetDescriptor {
                    label: None,
                    count: 2,
                    ty: QueryType::Timestamp,
                }),
                buffer(16, BufferUsages::QUERY_RESOLVE | BufferUsages::COPY_SRC),
            )
        });
    let map = |len: u64| -> Result<Vec<u8>, amper_client_core::Error> {
        let (tx, rx) = std::sync::mpsc::channel();
        readback
            .slice(..len)
            .map_async(MapMode::Read, move |r| tx.send(r).unwrap());
        d.poll(PollType::Wait {
            submission_index: None,
            timeout: Some(Duration::from_secs(30)),
        })?;
        rx.recv_timeout(Duration::from_secs(2))??;
        let data = readback.slice(..len).get_mapped_range()?.to_vec();
        readback.unmap();
        Ok(data)
    };
    let mut walls = room();
    for i in 0..19 {
        walls.push(Solid {
            center: Vec3::new(-1.8 + i as f32 * 0.2, -1.92, -0.8),
            half_extent: Vec3::splat(0.08),
            albedo: Vec3::splat(0.5),
        });
    }
    // Bake and benchmark the same triangles as the lit scene. The explicit
    // analytic blocker path is exercised separately in the Cornell test.
    let geometry: Vec<_> = walls
        .iter()
        .map(|wall| {
            let mut cube = primitives::cuboid();
            cube.meshes[0].primitives[0].material = Some(0);
            cube.materials.push(amper_assets::Material {
                base_color: wall.albedo.extend(1.).to_array(),
                ..Default::default()
            });
            std::sync::Arc::new(cube)
        })
        .collect();
    let mut mobile_bake = None;
    for preset in [Preset::High, Preset::Medium, Preset::Mobile] {
        let mut setup = RenderSetup {
            preset,
            ..Default::default()
        };
        setup.set_lighting(&Lighting {
            sun_intensity: 0.,
            ambient: [0.; 3],
            ..Default::default()
        });
        let model = ModelId(100);
        setup.register_model(model, primitives::cuboid());
        setup.set_material_module(model, primitives::lit_material_with(Default::default()));
        let mut renderer = Renderer::new(&gpu, format, preset, &setup)?;
        let mut scene = Scene::default();
        let mut costs = [0.; 2];
        let mut baseline = 0;
        for (pass, cost) in costs.iter_mut().enumerate() {
            let mut samples = Vec::new();
            for step in 0..6 {
                scene.clear();
                let eye = Vec3::new(step as f32 * 0.02, 0., 4.);
                if pass == 1 {
                    scene.gi_volume = Some((
                        Volume {
                            half_extent: Vec3::splat(2.),
                            gain: 1.,
                            ..Default::default()
                        },
                        DebugView::Off,
                    ));

                    if preset == Preset::Mobile {
                        scene.gi_bake = mobile_bake.clone();
                    }
                    if step == 5 && preset == Preset::High {
                        scene.gi_capture = Some(BakeRequest::default());
                    }
                }
                for (wall, mesh) in walls.iter().zip(&geometry) {
                    let transform = Affine3A::from_scale_rotation_translation(
                        wall.half_extent * 2.,
                        Quat::IDENTITY,
                        wall.center - Vec3::Y * wall.half_extent.y,
                    );
                    if pass == 1 {
                        scene.gi_meshes.push(StaticMesh {
                            model: mesh.clone(),
                            revision: 1,
                            transform,
                        });
                    }
                    scene.mesh(
                        model,
                        transform,
                        &Look {
                            color: wall.albedo.to_array(),
                            ..Default::default()
                        },
                    );
                }
                for i in 0..8 {
                    scene.light(PointLight {
                        position: Vec3::new(-1.4 + step as f32 * 0.06, i as f32 * 0.1, 0.),
                        color: [1.; 3],
                        radius: 8.,
                        intensity: 0.55,
                    });
                }
                let view = rh::view::look_at_mat4(eye, Vec3::ZERO, Vec3::Y);
                let proj = rh::proj::directx::perspective(0.96, 1280. / 720., 0.1, 30.);
                let mut e = d.create_command_encoder(&Default::default());
                if let Some((query, _)) = &times {
                    e.write_timestamp(query, 0);
                }
                renderer.encode(
                    &gpu,
                    &mut e,
                    &target,
                    &FrameGpu {
                        time: FrameTime {
                            now: f64::from(step) / 60.,
                            ..Default::default()
                        },
                        size: [1280, 720],
                        scene: &scene,
                        palettes: &palettes,
                        view_projection: proj * view,
                        view: Some(view),
                        eye: Some(eye),
                        render_scale: 1.,
                    },
                    &assets,
                    SceneOverlays::default(),
                )?;
                if let Some((query, buf)) = &times {
                    e.write_timestamp(query, 1);
                    e.resolve_query_set(query, 0..2, buf, 0);
                    e.copy_buffer_to_buffer(buf, 0, &readback, 0, 16);
                }
                q.submit([e.finish()]);
                if times.is_some() {
                    let [start, end] = bytemuck::pod_read_unaligned::<[u64; 2]>(&map(16)?);
                    if step > 0 {
                        samples.push(end.saturating_sub(start));
                    }
                }
            }
            if !samples.is_empty() {
                samples.sort_unstable();
                *cost = samples[2] as f64 * f64::from(q.get_timestamp_period()) / 1e6;
            }
            let mut e = d.create_command_encoder(&Default::default());
            e.copy_texture_to_buffer(
                image.as_image_copy(),
                TexelCopyBufferInfo {
                    buffer: &readback,
                    layout: TexelCopyBufferLayout {
                        offset: 0,
                        bytes_per_row: Some(1280 * 4),
                        rows_per_image: Some(720),
                    },
                },
                size,
            );
            q.submit([e.finish()]);
            let rgba = map(bytes)?;
            if let Ok(dir) = std::env::var("AMPER_GI_CAPTURE") {
                let file = std::fs::File::create(format!("{dir}/{preset:?}-room-{pass}.png"))?;
                let mut png = png::Encoder::new(file, size.width, size.height);
                png.set_color(png::ColorType::Rgba);
                png.write_header()?.write_image_data(&rgba)?;
            }
            if let Some(req) = &scene.gi_capture {
                let json = req
                    .get()
                    .expect("GPU completed")
                    .as_ref()
                    .unwrap()
                    .to_json();
                mobile_bake = Some(std::sync::Arc::new(Bake::from_json(&json).unwrap()));
                if let Ok(dir) = std::env::var("AMPER_GI_CAPTURE") {
                    std::fs::write(format!("{dir}/probes.gi.json"), json)?;
                }
            }
            let energy = rgba
                .as_chunks::<4>()
                .0
                .iter()
                .map(|p| u64::from(p[0]) + u64::from(p[1]) + u64::from(p[2]))
                .sum::<u64>();
            if pass == 0 {
                baseline = energy;
            } else {
                assert!(energy > baseline, "{preset:?} {baseline} {energy}");
            }
        }
        eprintln!("{preset:?} 720p off/on {costs:?} ms");
        if times.is_some() && preset != Preset::Mobile {
            let allowed = match (adapter.get_info().device_type, preset) {
                // A shared processor may be half as fast as the day before. The share stays: the
                // lighting makes the frame 1.8 to 2.9 times as long.
                (DeviceType::Cpu, _) => costs[0] * 2.5,
                (_, Preset::Medium) => 4.,
                _ => 6.,
            };
            assert!(costs[1] - costs[0] < allowed, "{preset:?} 720p {costs:?}");
        }
    }
    Ok(())
}

#[test]
fn world_shares_budget_and_yields_to_an_authored_room() {
    let mut scene = crate::Scene {
        gi_open_world: true,
        gi_volume: Some((Volume::default(), DebugView::Off)),
        ..Default::default()
    };
    let [Some((near, _)), Some((far, _))] = grids(&scene) else {
        panic!()
    };
    assert_eq!(near.budget_us + far.budget_us, 1000);
    assert_eq!(far.spacing, 9. * near.spacing);
    scene.gi_secondary = Some(Volume {
        spacing: 0.25,
        ..Default::default()
    });
    assert_eq!(grids(&scene)[1].unwrap().0.spacing, 0.25);
}

#[test]
fn unusable_boxes_and_volumes_are_left_out() {
    let numbered = |i: usize| Solid {
        center: Vec3::X * i as f32,
        half_extent: Vec3::ONE,
        albedo: Vec3::splat(0.5),
    };
    let mut solids: Vec<_> = (0..MAX_SOLIDS).map(numbered).collect();
    assert_eq!(*usable_solids(&solids), solids);
    solids.push(numbered(MAX_SOLIDS));
    assert_eq!(*usable_solids(&solids), solids[..MAX_SOLIDS]);
    // Two that cannot be used make room for the last one.
    solids[3].half_extent.y = 0.;
    solids[7].albedo.x = f32::NAN;
    let used = usable_solids(&solids);
    assert_eq!(used.len(), MAX_SOLIDS - 1);
    assert_eq!(used.last(), solids.last());
    assert!(used.iter().all(valid));

    let good = Volume::default();
    let bad = Volume {
        half_extent: Vec3::ZERO,
        budget_us: 7,
        ..good
    };
    assert!(usable_volume(bad, None).is_none());
    let kept = usable_volume(bad, Some(good)).unwrap();
    assert_eq!((kept.half_extent, kept.budget_us), (good.half_extent, 7));
}

#[test]
fn unusable_gi_input_does_not_end_the_frame() -> Result<(), amper_client_core::Error> {
    use crate::{FrameGpu, RenderSetup, Renderer, Scene, SceneOverlays};
    let mut desc = InstanceDescriptor::new_without_display_handle_from_env();
    desc.backends = Backends::VULKAN | Backends::METAL;
    let instance = Instance::new(desc);
    let adapter = pollster::block_on(instance.request_adapter(&Default::default()))?;
    let (d, q) = pollster::block_on(adapter.request_device(&DeviceDescriptor {
        ..Default::default()
    }))?;
    let gpu = GpuCx::new(&d, &q);
    let format = TextureFormat::Rgba8Unorm;
    let target = d
        .create_texture(&TextureDescriptor {
            label: None,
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
        .create_view(&Default::default());
    let mut renderer = Renderer::new(&gpu, format, Preset::High, &RenderSetup::default())?;
    let good = Volume::default();
    let bad = Volume {
        center: Vec3::NAN,
        ..good
    };
    let boxes = vec![room()[0]; MAX_SOLIDS + 1];
    // Refused before there is a grid, then valid with too many boxes, then refused again.
    for volume in [bad, good, bad] {
        let capture = BakeRequest::default();
        let scene = Scene {
            gi_volume: Some((volume, DebugView::Off)),
            gi_solids: boxes.clone(),
            gi_capture: Some(capture.clone()),
            ..Default::default()
        };
        let mut encoder = d.create_command_encoder(&Default::default());
        renderer.encode(
            &gpu,
            &mut encoder,
            &target,
            &FrameGpu {
                time: Default::default(),
                size: [64; 2],
                scene: &scene,
                palettes: &amper_client_core::PaletteArena::new(0, 0),
                view_projection: glam::Mat4::IDENTITY,
                view: None,
                eye: Some(Vec3::ZERO),
                render_scale: 1.,
            },
            &amper_assets::Assets::default(),
            SceneOverlays::default(),
        )?;
        q.submit([encoder.finish()]);
        if volume.validate().is_err() {
            assert!(capture.get().is_some_and(Result::is_err), "answered");
        }
    }
    Ok(())
}
