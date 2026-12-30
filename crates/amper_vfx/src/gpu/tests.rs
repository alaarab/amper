use super::*;
use crate::{Anchor, Anchored, DataPath, SpawnParams, Vfx};
use amper_assets::Assets;
use amper_client_core::{Error, PaletteArena};
use amper_render::{FrameGpu, RenderSetup, Renderer, Scene, SceneOverlays};
use glam::Mat4;
use std::time::{Duration, Instant};

fn effect(n: u32, alpha: bool) -> Result<Vfx, Error> {
    let mut fx = Vfx::with_capacity(1);
    let blend = if alpha { "alpha" } else { "additive" };
    let json = serde_json::json!({
 "recipe":"mist","life":2,"anchor":"point","priority":"ambient","clock":"world",
 "layers":[{"burst":{"count":n,"size":[[0,0.012],[1,0.001]],"blend":blend,"speed":[0.1,0.4],
 "gpu":{"emission":{"sphere":0.3},"trail":0.02,"turbulence":0.05,"collision":true}}}]});
    fx.load_recipes(&DataPath::from_bytes(
        "mist.json",
        serde_json::to_vec(&json)?,
        0,
    ))?;
    let pos = Vec3::Z * 0.5;
    let handle = fx.spawn(
        fx.recipe("mist").unwrap(),
        Anchor::Point(pos),
        &SpawnParams {
            seed: 123,
            ..Default::default()
        },
    );
    let i = fx.instances.get_mut(handle).unwrap();
    i.resolved = Some(Anchored::point(pos));
    i.layer_ages.fill(0.4);
    Ok(fx)
}

#[test]
fn shader_and_budget() -> Result<(), Error> {
    crate::validate_wgsl("GPU particles", include_str!("../gpu.wgsl"))?;
    assert_eq!(budgets(Preset::Mobile), (32768, 0));
    assert_eq!(budgets(Preset::Medium), (262144, 4096));
    assert_eq!(budgets(Preset::High), (1048576, 16384));
    Ok(())
}

#[test]
fn fallback_and_priority() -> Result<(), Error> {
    let mut fx = effect(100000, false)?;
    let view = crate::batch::View::new(Mat4::IDENTITY, None);
    fx.build_quads(&view, Preset::High);
    assert_eq!(fx.batch.placed().count(), 64);
    fx.compute.enabled = true;
    fx.compute.remaining = 100000;
    fx.build_quads(&view, Preset::High);
    assert_eq!(fx.batch.placed().count(), 0);
    assert_eq!(fx.gpu_particle_slots(), 100000);
    for (priority, bound, style) in [
        ("major", false, "{}"),
        ("critical", false, "{}"),
        ("ambient", true, "{}"),
        ("minor", false, r#"{"queue":3024}"#),
        ("minor", false, r#"{"shape":"spark"}"#),
        ("ambient", false, r#"{"motion":"swirl"}"#),
        ("ambient", false, r#"{"motion":"pulse"}"#),
    ] {
        let mut layer: serde_json::Value = serde_json::from_str(style)?;
        layer["count"] = 100.into();
        layer["gpu"] = serde_json::json!({});
        let source = serde_json::json!({
            "recipe":"mist", "life":2, "anchor":"point", "clock":"world",
            "priority":priority, "state_bound":bound, "layers":[{"burst":layer}]
        });
        fx.load_recipes(&DataPath::from_bytes(
            "mist.json",
            serde_json::to_vec(&source)?,
            0,
        ))?;
        assert!(!fx.recipes.values().any(needs_pipelines), "{source}");
        fx.compute.reset(Preset::High);
        fx.build_quads(&view, Preset::High);
        assert_eq!(fx.gpu_particle_slots(), 0, "{source}");
        assert_eq!(fx.batch.placed().count(), 64, "{source}");
    }
    Ok(())
}

#[test]
fn overlap_dims_secondary_death_and_accent_rgb_only() -> Result<(), Error> {
    let mut fx = effect(2, false)?;
    let json = br#"{"recipe":"mist","life":2,"anchor":"point","priority":"minor","clock":"world",
        "layers":[
            {"burst":{"count":2,"secondary":[1,0.5,0.25,0.5],
                "gpu":{"death":{"count":1,"life":1,"speed":0,"size":1,"color":[0.5,1,0.25,0.5]}}}},
            {"emitter":{"count":2,"volume":[0,0,0],"secondary":[1,0.5,0.25]}},
            {"flipbook":{"atlas":"sheet","grid":[1,1],"fps":1}}
        ]}"#;
    fx.load_recipes(&DataPath::from_bytes("mist.json", &json[..], 0))?;
    fx.register_texture("sheet", [1, 1], vec![255; 4])?;
    let view = crate::batch::View::new(Mat4::IDENTITY, None);
    fx.build_quads(&view, Preset::High);
    let full: Vec<_> = fx.batch.placed().map(|(_, tint, _)| tint).collect();
    assert_eq!(full.len(), 5);
    fx.instances.get_mut(fx.active[0]).unwrap().overlap_gain = Some(0.25);
    fx.build_quads(&view, Preset::High);
    assert_eq!(fx.batch.placed().count(), full.len());
    for ((_, tint, _), [r, g, b, a]) in fx.batch.placed().zip(full) {
        assert_eq!(tint, [r * 0.25, g * 0.25, b * 0.25, a]);
    }

    fx.compute.enabled = true;
    fx.compute.reset(Preset::High);
    fx.build_quads(&view, Preset::High);
    let data = &fx.compute.jobs[0].data;
    assert_eq!(data[11], [0.25, 0.25, 0.25, 1.]);
    assert_eq!(data[12], [0.25, 0.125, 0.0625, 0.5]);
    assert_eq!(data[16], [0.125, 0.25, 0.0625, 0.5]);
    Ok(())
}

#[test]
fn orthographic_alpha_layer_uses_camera_distance() -> Result<(), Error> {
    let mut fx = effect(3, true)?;
    let camera = Mat4::from_translation(-Vec3::Z * 4.);
    let projection = glam::camera::rh::proj::directx::orthographic(-1., 1., -1., 1., 0.1, 20.);
    let view = crate::batch::View::new(projection * camera, Some(camera));
    fx.compute.enabled = true;
    fx.compute.reset(Preset::High);
    fx.build_quads(&view, Preset::High);
    assert_eq!(fx.compute.jobs[0].draw.depth, 3.5);
    Ok(())
}

#[test]
fn sorted_particles() -> Result<(), Error> {
    render(&[3, 257, 2049], true, 2)
}

#[test]
#[ignore = "benchmark completed frames on the local adapter"]
fn benchmark() -> Result<(), Error> {
    render(&[100000, 1000000], false, 6)?;
    render(&[100000, 1000000], true, 3)
}

fn render(counts: &[u32], alpha: bool, frames: u32) -> Result<(), Error> {
    let instance = Instance::default();
    let Ok(adapter) =
        pollster::block_on(instance.request_adapter(&RequestAdapterOptions::default()))
    else {
        assert!(std::env::var_os("CI").is_none());
        return Ok(());
    };
    eprintln!("{:?}", adapter.get_info());
    let (device, queue) = pollster::block_on(adapter.request_device(&DeviceDescriptor {
        required_limits: Limits::downlevel_defaults(),
        ..Default::default()
    }))?;
    let gpu = GpuCx::new(&device, &queue);
    let format = TextureFormat::Rgba8UnormSrgb;
    let mut renderer = Renderer::new(&gpu, format, Preset::High, &RenderSetup::default())?;
    let output = device
        .create_texture(&TextureDescriptor {
            label: Some("particle benchmark"),
            size: Extent3d {
                width: 640,
                height: 360,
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
    let scene = Scene::default();
    let palettes = PaletteArena::new(1, 1);
    let frame = FrameGpu {
        time: Default::default(),
        size: [640, 360],
        scene: &scene,
        palettes: &palettes,
        view_projection: Mat4::IDENTITY,
        view: None,
        eye: None,
        render_scale: 1.,
    };
    let assets = Assets::default();
    for &count in counts {
        let mut fx = effect(count, alpha)?;
        let mut total = Duration::ZERO;
        let mut previous = None;
        let bench = frames > 2;
        if !bench {
            let before = gpu.collector.counts();
            fx.warmup(&gpu, &mut renderer, format)?;
            let warmed = gpu.collector.counts();
            assert_eq!(warmed.compute, before.compute + 2);
            assert!(fx.compute.resources.as_ref().unwrap().slots.is_empty());
        }
        let warmed = gpu.collector.counts();
        for iteration in 0..=frames {
            // wall-clock: real time for the ignored completed-frame benchmark only.
            let start = bench.then(Instant::now);
            if bench {
                fx.instances
                    .get_mut(fx.active[0])
                    .unwrap()
                    .layer_ages
                    .fill(0.4 + iteration as f32 / 60.);
            }
            let mut encoder = device.create_command_encoder(&Default::default());
            renderer.encode(
                &gpu,
                &mut encoder,
                &output,
                &frame,
                &assets,
                SceneOverlays {
                    vfx: Some(&mut fx),
                    ui: None,
                },
            )?;
            if !bench {
                let after = gpu.collector.counts();
                assert_eq!((after.compute, after.vfx), (warmed.compute, warmed.vfx));
            }
            assert_eq!(fx.gpu_particle_slots(), count);
            assert!(fx.gpu_particle_bytes() < 56 * count.next_power_of_two() as u64 + 8192);
            let readback = (!bench).then(|| {
                let keys = &fx.compute.resources.as_ref().unwrap().slots[0].keys;
                let buffer = device.create_buffer(&BufferDescriptor {
                    label: None,
                    size: keys.size(),
                    usage: BufferUsages::COPY_DST | BufferUsages::MAP_READ,
                    mapped_at_creation: false,
                });
                encoder.copy_buffer_to_buffer(keys, 0, &buffer, 0, keys.size());
                buffer
            });
            let submission = queue.submit([encoder.finish()]);
            if let Some(buffer) = &readback {
                buffer.slice(..).map_async(MapMode::Read, |r| r.unwrap());
            }
            device.poll(PollType::Wait {
                submission_index: Some(submission),
                timeout: Some(Duration::from_secs(30)),
            })?;
            if iteration > 0
                && let Some(start) = start
            {
                total += start.elapsed();
            }
            if let Some(buffer) = readback {
                let bytes = buffer.slice(..).get_mapped_range()?.to_vec();
                let values: Vec<f32> = bytes
                    .as_chunks::<8>()
                    .0
                    .iter()
                    .map(|b| f32::from_ne_bytes(b[..4].try_into().unwrap()))
                    .collect();
                assert!(values.windows(2).all(|v| v[0] >= v[1]));
                assert!(values[0] > values[count as usize - 1] && values[count as usize - 1] > -1.);
                if let Some(old) = previous.replace(bytes.clone()) {
                    assert_eq!(old, bytes);
                }
            }
        }
        if bench {
            eprintln!(
                "{count} particles (alpha={alpha}): {:?}/frame, {} resident bytes",
                total / frames,
                fx.gpu_particle_bytes()
            );
        }
    }
    Ok(())
}

#[test]
fn rejects_bad_shapes_and_gradients() {
    for json in [
        r#"{"emission":{"mesh":[]}}"#,
        r#"{"emission":{"mesh":[[[0,0,0],[1,0,0],[2,0,0]]]}}"#,
        r#"{"emission":{"ring":[2,1]}}"#,
        r#"{"colors":[[0.5,1,1,1,1],[0.4,1,1,1,1]]}"#,
        r#"{"death":{"count":17,"life":1,"speed":2,"size":1,"color":[1,1,1,1]}}"#,
    ] {
        assert!(
            serde_json::from_str::<Options>(json)
                .unwrap()
                .validate()
                .is_err(),
            "{json}"
        );
    }
}

#[test]
fn mesh_gradient_and_death_on_device() -> Result<(), Error> {
    let instance = Instance::default();
    let Ok(adapter) =
        pollster::block_on(instance.request_adapter(&RequestAdapterOptions::default()))
    else {
        assert!(std::env::var_os("CI").is_none());
        return Ok(());
    };
    let (device, queue) = pollster::block_on(adapter.request_device(&DeviceDescriptor::default()))?;
    let gpu = GpuCx::new(&device, &queue);
    // Match the renderer's resolved depth encoding on both multisampled
    // and single-sample presets. 0xbfffff / 0xffffff is just below 0.75.
    for (preset, format, texel) in [
        (Preset::High, TextureFormat::R32Float, 0.75f32.to_ne_bytes()),
        (
            Preset::Medium,
            TextureFormat::R32Float,
            0.75f32.to_ne_bytes(),
        ),
        (
            Preset::Medium,
            TextureFormat::Rgba8Unorm,
            [191, 255, 255, 255],
        ),
    ] {
        let depth = device.create_texture(&TextureDescriptor {
            label: None,
            size: Extent3d {
                width: 1,
                height: 1,
                depth_or_array_layers: 1,
            },
            mip_level_count: 1,
            sample_count: 1,
            dimension: TextureDimension::D2,
            format,
            usage: TextureUsages::COPY_DST | TextureUsages::TEXTURE_BINDING,
            view_formats: &[],
        });
        queue.write_texture(
            depth.as_image_copy(),
            &texel,
            TexelCopyBufferLayout::default(),
            depth.size(),
        );
        let scene = SceneGpu {
            sun: Default::default(),
            points: &[],
            cones: &[],
            preset,
            samples: preset.samples(),
            depth_format: TextureFormat::Depth32Float,
            scene_depth: &depth.create_view(&Default::default()),
            vfx_capture_depth: None,
            size: [1, 1],
            view: None,
        };
        let mut fx = effect(1, false)?;
        let source =
            br#"{"recipe":"mist","life":2,"anchor":"point","priority":"minor","clock":"world",
 "layers":[{"burst":{"count":100,"size":[[0,1],[1,0]],"life":[1,1],"speed":[0,0],"velocity":[0,0,1],
 "gpu":{"emission":{"mesh":[[[0,0,0],[0.1,0,0],[0,0.1,0]],[[0.2,0,0],[0.8,0,0],[0.2,0.6,0]]]},
 "trail":0.1,"collision":true,"colors":[[0,1,0,0,1],[1,0,1,0,1]],
 "death":{"count":1,"speed":0,"life":0.5,"size":1,"color":[0,0,1,1]}}}}]}"#;
        fx.load_recipes(&DataPath::from_bytes("mist.json", &source[..], 0))?;
        let view = crate::batch::View::new(Mat4::IDENTITY, None);
        let buffer = device.create_buffer(&BufferDescriptor {
            label: None,
            size: 200 * 48,
            usage: BufferUsages::MAP_READ | BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        let mut first = vec![];
        for (step, age) in [0.2, 0.5, 1., 1.5, 0.2, 0.9].into_iter().enumerate() {
            fx.instances
                .get_mut(fx.active[0])
                .unwrap()
                .layer_ages
                .fill(age);
            fx.compute.begin(&device, scene.preset);
            fx.build_quads(&view, scene.preset);
            assert_eq!(fx.gpu_particle_slots(), 200);
            let bytes = fx.compute.upload(&gpu, &scene, &[]);
            assert_eq!(bytes, (148 + if step == 0 { 6 } else { 0 }) * 16);
            let mut encoder = device.create_command_encoder(&Default::default());
            fx.compute.encode(&mut encoder);
            let particles = &fx.compute.resources.as_ref().unwrap().slots[0].particles;
            encoder.copy_buffer_to_buffer(particles, 0, &buffer, 0, buffer.size());
            queue.submit([encoder.finish()]);
            buffer
                .slice(..)
                .map_async(MapMode::Read, |result| result.unwrap());
            device.poll(PollType::Wait {
                submission_index: None,
                timeout: Some(Duration::from_secs(30)),
            })?;
            let mapped = buffer.slice(..).get_mapped_range()?;
            let rows: &[[f32; 12]] = bytemuck::cast_slice(&mapped);
            match step {
                0 => {
                    first = mapped.to_vec();
                    assert!(rows.iter().step_by(2).filter(|p| p[0] >= 0.2).count() > 80);
                    assert!((rows[0][2] - 0.7).abs() < 0.001 && (rows[0][6] - 0.6).abs() < 0.001);
                    assert!((rows[0][3] - 0.8).abs() < 0.001 && (rows[0][9] - 0.2).abs() < 0.001);
                    assert_eq!(rows[1][11], 0.);
                }
                1 => assert!((0.68..=0.75).contains(&rows[0][2])),
                2 => {
                    assert_eq!(rows[0][11], 0.);
                    assert_eq!(rows[1][10], 1.);
                    assert!(rows[1][2] <= 0.75);
                }
                4 => assert_eq!(first, mapped.to_vec()),
                5 => assert!((rows[0][2] - 0.75).abs() < 0.001),
                _ => assert!(rows.iter().all(|p| p[11] == 0.)),
            }
            drop(mapped);
            buffer.unmap();
        }
    }
    Ok(())
}

fn view_depth(device: &Device) -> TextureView {
    device
        .create_texture(&TextureDescriptor {
            label: None,
            size: Extent3d::default(),
            mip_level_count: 1,
            sample_count: 1,
            dimension: TextureDimension::D2,
            format: TextureFormat::R32Float,
            usage: TextureUsages::TEXTURE_BINDING,
            view_formats: &[],
        })
        .create_view(&Default::default())
}

fn view_scene(scene_depth: &TextureView) -> SceneGpu<'_> {
    SceneGpu {
        sun: Default::default(),
        points: &[],
        cones: &[],
        preset: Preset::High,
        samples: 4,
        depth_format: TextureFormat::Depth32Float,
        scene_depth,
        vfx_capture_depth: None,
        size: [1, 1],
        view: None,
    }
}

#[test]
fn emitters_keep_their_storage_when_an_earlier_one_ends() -> Result<(), Error> {
    let instance = Instance::default();
    let Ok(adapter) =
        pollster::block_on(instance.request_adapter(&RequestAdapterOptions::default()))
    else {
        assert!(std::env::var_os("CI").is_none());
        return Ok(());
    };
    let (device, queue) = pollster::block_on(adapter.request_device(&DeviceDescriptor::default()))?;
    let gpu = GpuCx::new(&device, &queue);
    let depth = view_depth(&device);
    let scene = view_scene(&depth);
    let mut fx = Vfx::with_capacity(1);
    let layers = [100, 200, 300].map(|n| serde_json::json!({"burst": {"count": n, "gpu": {}}}));
    let recipe = serde_json::json!({
        "recipe": "mist", "life": 2, "anchor": "point", "priority": "ambient", "clock": "world",
        "layers": layers
    });
    let recipe = serde_json::to_vec(&recipe)?;
    fx.load_recipes(&DataPath::from_bytes("mist.json", recipe, 0))?;
    let pos = Vec3::Z * 0.5;
    let handle = fx.spawn(
        fx.recipe("mist").unwrap(),
        Anchor::Point(pos),
        &Default::default(),
    );
    let mist = fx.instances.get_mut(handle).unwrap();
    mist.resolved = Some(Anchored::point(pos));
    mist.layer_ages.fill(0.4);
    let view = crate::batch::View::new(Mat4::IDENTITY, None);
    let upload = |fx: &mut Vfx, ended: usize| {
        fx.compute.begin(&device, scene.preset);
        fx.build_quads(&view, scene.preset);
        let counts: Vec<_> = fx.compute.jobs.iter().map(|job| job.count).collect();
        assert_eq!(counts, [100, 200, 300]);
        fx.compute.jobs.drain(..ended);
        fx.compute.upload(&gpu, &scene, &[]);
        let slots = &fx.compute.resources.as_ref().unwrap().slots;
        slots
            .iter()
            .map(|slot| slot.particles.clone())
            .collect::<Vec<_>>()
    };
    let all = upload(&mut fx, 0);
    assert!(upload(&mut fx, 1) == all[1..], "the other two keep theirs");
    assert_eq!(upload(&mut fx, 0).len(), 3);
    fx.release_view_memory();
    assert!(fx.compute.resources.as_ref().unwrap().slots.is_empty());
    assert_eq!(
        upload(&mut fx, 0).len(),
        3,
        "the next frame makes them again"
    );
    Ok(())
}

#[test]
fn paused_birth_keeps_its_first_pose() {
    let layer = crate::recipe::QuadLayer {
        gpu: Some(Box::new(Options {
            world_space: true,
            ..Default::default()
        })),
        ..Default::default()
    };
    let mut paths = Vec::new();
    for position in [Vec3::X, Vec3::Y] {
        Path::record(&mut paths, 0, &layer, 1., 0., Anchored::point(position));
    }
    assert_eq!(paths[0].points.len(), 1);
    assert_eq!(paths[0].points[0].position, Vec3::X);
}

#[test]
fn a_teleport_holds_the_old_pose_until_the_jump() {
    let layer = crate::recipe::QuadLayer {
        gpu: Some(Box::new(Options {
            world_space: true,
            ..Default::default()
        })),
        ..Default::default()
    };
    let mut paths = Vec::new();
    // Closer than the normal thinning interval on both sides of the jump.
    for (age, x) in [(0., 0.), (1., 1.), (2., 101.), (3., 102.)] {
        Path::record(
            &mut paths,
            0,
            &layer,
            120.,
            age,
            Anchored::point(Vec3::X * x),
        );
    }
    for (birth, x) in [(0.5, 0.5), (1.5, 1.), (2., 101.), (2.5, 101.5)] {
        assert_eq!(paths[0].sample(&layer, 3., 3. - birth).0.x, x);
    }
}

#[test]
fn world_space_particles_stay_where_the_emitter_left_them() -> Result<(), Error> {
    use amper_client_core::{FrameTime, RigId, SocketId, Sockets, Timelines};
    struct NoRigs;
    impl Sockets for NoRigs {
        fn root(&self, _: RigId) -> Option<glam::Affine3A> {
            None
        }
        fn socket(&self, _: RigId, _: SocketId) -> Option<glam::Affine3A> {
            None
        }
    }
    let instance = Instance::default();
    let Ok(adapter) =
        pollster::block_on(instance.request_adapter(&RequestAdapterOptions::default()))
    else {
        assert!(std::env::var_os("CI").is_none());
        return Ok(());
    };
    let (device, queue) = pollster::block_on(adapter.request_device(&DeviceDescriptor::default()))?;
    let gpu = GpuCx::new(&device, &queue);
    let depth = device.create_texture(&TextureDescriptor {
        label: None,
        size: Extent3d::default(),
        mip_level_count: 1,
        sample_count: 1,
        dimension: TextureDimension::D2,
        format: TextureFormat::R32Float,
        usage: TextureUsages::TEXTURE_BINDING,
        view_formats: &[],
    });
    let scene = SceneGpu {
        sun: Default::default(),
        points: &[],
        cones: &[],
        preset: Preset::High,
        samples: 4,
        depth_format: TextureFormat::Depth32Float,
        scene_depth: &depth.create_view(&Default::default()),
        vfx_capture_depth: None,
        size: [1, 1],
        view: None,
    };
    for world_space in [true, false] {
        // The burst flies ahead at one metre per second. The stream only drops its particles.
        let recipe = serde_json::json!({
            "recipe": "wake", "life": 5, "anchor": "point", "clock": "world", "priority": "minor",
            "layers": [
                {"burst": {"count": 4, "life": [4, 4], "speed": [0, 0], "velocity": [0, 0, -1],
                    "size": 0.1, "gpu": {"world_space": world_space}}},
                {"emitter": {"count": 64, "life": [1, 1], "speed": [0, 0], "size": 0.1,
                    "gpu": {"world_space": world_space, "emission": {"mesh":
                        [[[0, 0, 0], [0.001, 0, 0], [0, 0.001, 0]]]}}}}
            ]
        });
        let mut fx = Vfx::with_capacity(1);
        let recipe = serde_json::to_vec(&recipe)?;
        fx.load_recipes(&DataPath::from_bytes("wake.json", recipe, 0))?;
        // The emitter moves along X at one metre per second. It faces X only at the start.
        let anchor = |time: f32| Anchor::Velocity {
            pos: Vec3::X * time,
            vel: if time == 0. { Vec3::X } else { Vec3::Z },
        };
        let wake = fx.recipe("wake").unwrap();
        let handle = fx.spawn(wake, anchor(0.), &SpawnParams::default());
        let mut timelines = Timelines::new(1);
        for index in 0..=8 {
            let time = index as f32 * 0.25;
            let frame = FrameTime {
                index,
                now: f64::from(time),
                dt: 0.25,
                real_dt: 0.25,
                ..Default::default()
            };
            fx.keep(handle, anchor(time), &Default::default());
            timelines.begin(frame);
            fx.update(frame, &timelines, &NoRigs);
            timelines.end_frame();
        }
        fx.compute.begin(&device, scene.preset);
        fx.build_quads(&crate::batch::View::new(Mat4::IDENTITY, None), scene.preset);
        fx.compute.upload(&gpu, &scene, &[]);
        let mut encoder = device.create_command_encoder(&Default::default());
        fx.compute.encode(&mut encoder);
        let buffer = device.create_buffer(&BufferDescriptor {
            label: None,
            size: 68 * 48,
            usage: BufferUsages::MAP_READ | BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        let slots = &fx.compute.resources.as_ref().unwrap().slots;
        encoder.copy_buffer_to_buffer(&slots[0].particles, 0, &buffer, 0, 4 * 48);
        encoder.copy_buffer_to_buffer(&slots[1].particles, 0, &buffer, 4 * 48, 64 * 48);
        queue.submit([encoder.finish()]);
        buffer
            .slice(..)
            .map_async(MapMode::Read, |result| result.unwrap());
        device.poll(PollType::Wait {
            submission_index: None,
            timeout: Some(Duration::from_secs(30)),
        })?;
        let mapped = buffer.slice(..).get_mapped_range()?;
        let rows: &[[f32; 12]] = bytemuck::cast_slice(&mapped);
        let (burst, stream) = rows.split_at(4);
        for p in burst {
            let z = if world_space { 0. } else { 2. };
            assert!((p[0] - 2.).abs() < 0.01 && (p[2] - z).abs() < 0.01, "{p:?}");
        }
        for p in stream {
            // Without a gradient alpha is the square root of the life that is left.
            let age = 1. - p[11] * p[11];
            let x = if world_space { 2. - age } else { 2. };
            assert!((p[0] - x).abs() < 0.02, "{world_space} {age} {p:?}");
        }
    }
    Ok(())
}

/// A mark on the ground and a soft particle find the floor with one sample and with four.
#[test]
fn ground_quads_and_soft_particles_look_the_same_with_four_samples_on_mobile() -> Result<(), Error>
{
    use amper_render::{Look, ModelId, primitives};
    use glam::{Affine3A, Quat};
    let instance = Instance::default();
    let Ok(adapter) =
        pollster::block_on(instance.request_adapter(&RequestAdapterOptions::default()))
    else {
        assert!(std::env::var_os("CI").is_none());
        return Ok(());
    };
    let (device, queue) = pollster::block_on(adapter.request_device(&DeviceDescriptor::default()))?;
    let gpu = GpuCx::new(&device, &queue);
    let format = TextureFormat::Rgba8Unorm;
    let floor = ModelId(921);
    let size = Extent3d {
        width: 128,
        height: 128,
        depth_or_array_layers: 1,
    };
    let draw = |what: &str, mobile_msaa: bool| -> Result<Vec<u8>, Error> {
        let mut setup = RenderSetup::default();
        let mut ground = primitives::sphere(24, 16);
        ground.meshes[0].primitives[0].material = Some(0);
        ground.materials.push(amper_assets::Material {
            shading: amper_assets::Shading::Pbr,
            base_color: [0.1, 0.1, 0.1, 1.],
            ..Default::default()
        });
        setup.register_model(floor, ground);
        setup.mobile_msaa = mobile_msaa;
        let mut renderer = Renderer::new(&gpu, format, Preset::Mobile, &setup)?;
        renderer.set_main_view_scale(Some(1.));
        let mut scene = Scene::default();
        scene.mesh(
            floor,
            Affine3A::from_scale_rotation_translation(
                Vec3::new(9., 0.01, 9.),
                Quat::IDENTITY,
                Vec3::ZERO,
            ),
            &Look::default(),
        );
        let mut fx = Vfx::with_capacity(1);
        match what {
            "ground" => fx.frame_quads.push(crate::Quad {
                right: Vec3::X,
                up: -Vec3::Z,
                tint: [0., 0., 1., 1.],
                projection_height: 0.3,
                ..Default::default()
            }),
            "soft" => {
                fx.load_recipes(&DataPath::from_bytes(
                    "puff.json",
                    br#"{"recipe":"puff","life":2,"anchor":"point","priority":"ambient",
 "clock":"world","layers":[{"burst":{"count":1,"size":[[0,2],[1,2]],"speed":[0,0]}}]}"#
                        .to_vec(),
                    0,
                ))?;
                let at = Vec3::Y * 0.4;
                let puff = fx.recipe("puff").unwrap();
                let handle = fx.spawn(puff, Anchor::Point(at), &SpawnParams::default());
                let i = fx.instances.get_mut(handle).unwrap();
                i.resolved = Some(Anchored::point(at));
                i.layer_ages.fill(0.4);
                fx.batch.particles.soft_distance = 4.;
            }
            _ => {}
        }
        let target = device.create_texture(&TextureDescriptor {
            label: None,
            size,
            mip_level_count: 1,
            sample_count: 1,
            dimension: TextureDimension::D2,
            format,
            usage: TextureUsages::RENDER_ATTACHMENT | TextureUsages::COPY_SRC,
            view_formats: &[],
        });
        let buffer = device.create_buffer(&BufferDescriptor {
            label: None,
            size: 128 * 128 * 4,
            usage: BufferUsages::MAP_READ | BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        let eye = Vec3::new(0., 6., 5.);
        let view = glam::camera::rh::view::look_at_mat4(eye, Vec3::ZERO, Vec3::Y);
        let projection = glam::camera::rh::proj::directx::perspective(0.6, 1., 0.1, 60.);
        let mut encoder = device.create_command_encoder(&Default::default());
        renderer.encode(
            &gpu,
            &mut encoder,
            &target.create_view(&Default::default()),
            &FrameGpu {
                time: Default::default(),
                size: [128, 128],
                scene: &scene,
                palettes: &PaletteArena::new(1, 1),
                view_projection: projection * view,
                view: Some(view),
                eye: Some(eye),
                render_scale: 1.,
            },
            &Assets::default(),
            SceneOverlays {
                vfx: Some(&mut fx),
                ui: None,
            },
        )?;
        encoder.copy_texture_to_buffer(
            target.as_image_copy(),
            TexelCopyBufferInfo {
                buffer: &buffer,
                layout: TexelCopyBufferLayout {
                    offset: 0,
                    bytes_per_row: Some(128 * 4),
                    rows_per_image: None,
                },
            },
            size,
        );
        let submission = queue.submit([encoder.finish()]);
        buffer.slice(..).map_async(MapMode::Read, |r| r.unwrap());
        device.poll(PollType::Wait {
            submission_index: Some(submission),
            timeout: Some(Duration::from_secs(30)),
        })?;
        Ok(buffer.slice(..).get_mapped_range()?.to_vec())
    };
    let apart = |a: &[u8], b: &[u8]| {
        let pixels = a.as_chunks::<4>().0.iter().zip(b.as_chunks::<4>().0);
        pixels
            .filter(|(a, b)| a.iter().zip(*b).any(|(a, b)| a.abs_diff(*b) > 6))
            .count()
    };
    let bare = draw("bare", false)?;
    let mut wrong = Vec::new();
    for what in ["ground", "soft"] {
        let (one, four) = (draw(what, false)?, draw(what, true)?);
        assert!(apart(&one, &bare) > 400, "{what} shows with one sample");
        let differ = apart(&one, &four);
        wrong.extend((differ >= 150).then_some((what, differ)));
    }
    assert!(wrong.is_empty(), "pixels that differ: {wrong:?}");
    Ok(())
}

#[test]
fn moving_camera_with_scatter_and_particles() -> Result<(), Error> {
    use amper_render::{
        CameraEffects, Look, ModelId, PointLight, Reflections, gi,
        multimesh::{MultiMesh, Placement},
        primitives, sky,
    };
    use glam::{Affine3A, Quat};
    let instance = Instance::default();
    let Ok(adapter) =
        pollster::block_on(instance.request_adapter(&RequestAdapterOptions::default()))
    else {
        assert!(std::env::var_os("CI").is_none());
        return Ok(());
    };
    let size = Extent3d {
        width: 320,
        height: 192,
        depth_or_array_layers: 1,
    };
    let format = TextureFormat::Rgba8UnormSrgb;
    let sky = sky::Sky::default().load(|_| unreachable!())?;
    let model = ModelId(920);
    let mut sphere = primitives::sphere(24, 16);
    sphere.meshes[0].primitives[0].material = Some(0);
    sphere.materials.push(amper_assets::Material {
        shading: amper_assets::Shading::Pbr,
        base_color: [0.8, 0.24, 0.08, 1.],
        roughness: 0.32,
        metallic: 0.1,
        lobes: amper_assets::Lobes {
            clearcoat: 1.,
            coat_roughness: 0.15,
            scattering: 0.5,
            transmittance: 0.65,
            ..Default::default()
        },
        ..Default::default()
    });
    let group = Arc::new(MultiMesh::new(
        (-5..=5).map(|i| {
            Placement::new(
                Affine3A::from_scale_rotation_translation(
                    Vec3::splat(0.22),
                    Quat::IDENTITY,
                    Vec3::new(i as f32 * 0.32, -0.67, 0.),
                ),
                [1.; 4],
                [0.; 4],
            )
        }),
        1.,
        1.2,
        0.,
    ));
    for (preset, mobile_msaa) in [
        (Preset::Mobile, false),
        (Preset::Mobile, true),
        (Preset::Medium, false),
        (Preset::High, false),
    ] {
        let (device, queue) = pollster::block_on(adapter.request_device(&DeviceDescriptor {
            required_limits: Limits::downlevel_defaults(),
            ..Default::default()
        }))?;
        let gpu = GpuCx::new(&device, &queue);
        let mut setup = RenderSetup::default();
        setup.register_model(model, sphere.clone());
        setup.post.bloom = Some(Default::default());
        setup.mobile_msaa = mobile_msaa;
        let reflections = Reflections {
            screen_space: true,
            ..Default::default()
        };
        setup.stock_material = reflections.stock_material(&device);
        setup.reflections = Some(reflections);
        let mut renderer = Renderer::new(&gpu, format, preset, &setup)?;
        renderer.set_camera_effects(CameraEffects {
            taa: true,
            shutter_angle: 90.,
            dof: Some(Default::default()),
            sharpening: 0.2,
            spatial_upscale: false,
            object_blur_only: false,
        });
        let target = device.create_texture(&TextureDescriptor {
            label: Some("combined scene"),
            size,
            mip_level_count: 1,
            sample_count: 1,
            dimension: TextureDimension::D2,
            format,
            usage: TextureUsages::RENDER_ATTACHMENT | TextureUsages::COPY_SRC,
            view_formats: &[],
        });
        let output = target.create_view(&Default::default());
        let buffer = device.create_buffer(&BufferDescriptor {
            label: None,
            size: 320 * 192 * 4,
            usage: BufferUsages::MAP_READ | BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        let mut scene = Scene::default();
        let hidden = Arc::new(MultiMesh::new(
            [Placement::new(
                Affine3A::from_scale_rotation_translation(
                    Vec3::splat(0.6),
                    Quat::IDENTITY,
                    Vec3::new(0.95, -0.2, 0.),
                ),
                [1.; 4],
                [0.; 4],
            )],
            1.,
            1.2,
            0.,
        ));
        let mut fx = effect(512, false)?;
        let assets = Assets::default();
        let palettes = PaletteArena::new(1, 1);
        let mut first = None;
        let mut samples = Vec::new();
        for i in 0..16 {
            let eye = Vec3::new((i as f32 - 7.) * 0.08, 0.35, 3.);
            let view = glam::camera::rh::view::look_at_mat4(eye, Vec3::ZERO, Vec3::Y);
            let view_projection =
                glam::camera::rh::proj::directx::perspective(0.8, 320. / 192., 0.1, 30.) * view;
            scene.clear();
            scene.set_sky(&sky);
            scene.gi_volume = Some((gi::Volume::default(), gi::DebugView::Off));
            scene.gi_solids.push(gi::Solid {
                center: Vec3::new(0., -0.8, 0.),
                half_extent: Vec3::new(2., 0.1, 2.),
                albedo: Vec3::new(0.3, 0.8, 0.4),
            });
            let lamp = PointLight {
                position: Vec3::new(-1., 1., -1.),
                color: [1.; 3],
                intensity: 6.,
                radius: 5.,
            };
            scene.light(lamp);
            scene.shadowed_spot_light(
                2,
                PointLight {
                    position: Vec3::new(0., 2., 1.),
                    ..lamp
                },
                -Vec3::Y,
                0.8,
            );
            scene.mesh(
                model,
                Affine3A::from_translation(Vec3::new(-0.46, -0.4, 0.)),
                &Look::default(),
            );
            group.submit(&mut scene, model, [0.; 3], None);
            // The second group is behind a fully covered tile. A jittered
            // camera comparison would expose it above the visible row.
            hidden.submit(
                &mut scene,
                model,
                [0.; 3],
                Some(&amper_render::multimesh::Occlusion {
                    size: [1, 1],
                    farthest: &[0.2],
                    view_projection,
                }),
            );
            let frame = FrameGpu {
                time: Default::default(),
                size: [320, 192],
                scene: &scene,
                palettes: &palettes,
                view_projection,
                view: Some(view),
                eye: Some(eye),
                render_scale: 1.,
            };
            fx.instances
                .get_mut(fx.active[0])
                .unwrap()
                .layer_ages
                .fill(0.4 + i as f32 / 60.);
            // wall-clock: completed frame time including submission and GPU work.
            let start = Instant::now();
            let mut encoder = device.create_command_encoder(&Default::default());
            renderer.encode(
                &gpu,
                &mut encoder,
                &output,
                &frame,
                &assets,
                SceneOverlays {
                    vfx: Some(&mut fx),
                    ui: None,
                },
            )?;
            let capture = i == 6 || i == 15;
            if capture {
                encoder.copy_texture_to_buffer(
                    target.as_image_copy(),
                    TexelCopyBufferInfo {
                        buffer: &buffer,
                        layout: TexelCopyBufferLayout {
                            offset: 0,
                            bytes_per_row: Some(320 * 4),
                            rows_per_image: None,
                        },
                    },
                    size,
                );
            }
            let submission = queue.submit([encoder.finish()]);
            if capture {
                buffer.slice(..).map_async(MapMode::Read, |r| r.unwrap());
            }
            device.poll(PollType::Wait {
                submission_index: Some(submission),
                timeout: Some(Duration::from_secs(30)),
            })?;
            if capture {
                let pixels = buffer.slice(..).get_mapped_range()?.to_vec();
                buffer.unmap();
                if let Some(dir) = std::env::var_os("AMPER_COMBINED_CAPTURE") {
                    std::fs::write(
                        std::path::PathBuf::from(dir).join(format!("combined-{preset:?}-{i}.rgba")),
                        &pixels,
                    )?;
                }
                // Both the large sphere and the separate row of instanced
                // spheres must survive post processing and camera motion.
                let copper = |rows: std::ops::Range<usize>| {
                    pixels[rows.start * 1280..rows.end * 1280]
                        .as_chunks::<4>()
                        .0
                        .iter()
                        .filter(|p| p[0].saturating_sub(p[2]) > 24)
                        .count()
                };
                assert!(copper(60..110) > 1500, "{preset:?} lost the sphere");
                assert!(copper(126..152) > 1000, "{preset:?} lost the scatter row");
                let exposed = (76..106)
                    .flat_map(|y| (213..249).map(move |x| (320 * y + x) * 4))
                    .filter(|&p| pixels[p].saturating_sub(pixels[p + 2]) > 30)
                    .count();
                assert!(exposed < 80, "{preset:?} exposed {exposed} hidden pixels");
                if device.adapter_info().backend != Backend::Gl {
                    assert!(fx.gpu_particle_slots() > 0);
                }
                if let Some(old) = first.replace(pixels.clone()) {
                    assert!(old != pixels);
                }
            } else if i > 6 {
                samples.push(start.elapsed());
            }
        }
        // Eight completed frames between the two readbacks.
        samples.sort();
        let median = (samples[3] + samples[4]) / 2;
        let bytes = device
            .generate_allocator_report()
            .map(|report| report.allocations.iter().map(|a| a.size).sum::<u64>());
        eprintln!(
            "combined {preset:?} median {:?}, allocated GPU bytes {bytes:?}",
            median
        );
        assert!(median < Duration::from_millis(500));
        if let Some(bytes) = bytes {
            let mib = match preset {
                Preset::Mobile if mobile_msaa => 48,
                Preset::Mobile => 32,
                Preset::Medium => 64,
                _ => 128,
            };
            assert!(bytes > 0 && bytes < mib * 1024 * 1024);
        }
    }
    Ok(())
}
