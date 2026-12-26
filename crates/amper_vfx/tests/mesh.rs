#![cfg(any(target_os = "linux", target_os = "macos"))]

use amper_assets::Assets;
use amper_client_core::{
    DataPath, Error, FrameTime, PaletteArena, RigId, SocketId, Sockets, Timelines,
};
use amper_render::{FrameGpu, GpuCx, Preset, RenderSetup, Renderer, Scene, SceneOverlays, wgpu::*};
use amper_vfx::{Anchor, SpawnParams, Vfx};
use glam::{Affine3A, Vec3, camera::rh};
use pollster::block_on;
use serde_json::{Value, json};

struct NoRigs;

impl Sockets for NoRigs {
    fn root(&self, _: RigId) -> Option<Affine3A> {
        None
    }

    fn socket(&self, _: RigId, _: SocketId) -> Option<Affine3A> {
        None
    }
}
const SIDE: u32 = 64;
const FORMAT: TextureFormat = TextureFormat::Rgba8Unorm;

fn device() -> Result<(Device, Queue), Error> {
    let mut descriptor = InstanceDescriptor::new_without_display_handle_from_env();
    descriptor.backends = Backends::VULKAN | Backends::METAL;
    let instance = Instance::new(descriptor);
    let adapter = block_on(instance.request_adapter(&RequestAdapterOptions {
        force_fallback_adapter: cfg!(target_os = "linux"),
        ..Default::default()
    }))?;
    let info = adapter.get_info();
    eprintln!("{} ({:?})", info.name, info.backend);
    Ok(block_on(adapter.request_device(&DeviceDescriptor {
        required_limits: Limits::downlevel_defaults(),
        ..Default::default()
    }))?)
}

fn capture(
    gpu: &GpuCx<'_>,
    renderer: &mut Renderer,
    scene: &Scene,
    effects: Option<&mut Vfx>,
) -> Result<Vec<u8>, Error> {
    let size = Extent3d {
        width: SIDE,
        height: SIDE,
        depth_or_array_layers: 1,
    };
    let image = gpu.device.create_texture(&TextureDescriptor {
        label: Some("VFX mesh readback"),
        size,
        mip_level_count: 1,
        sample_count: 1,
        dimension: TextureDimension::D2,
        format: FORMAT,
        usage: TextureUsages::RENDER_ATTACHMENT | TextureUsages::COPY_SRC,
        view_formats: &[],
    });
    let buffer = gpu.device.create_buffer(&BufferDescriptor {
        label: Some("VFX mesh readback"),
        size: (SIDE * SIDE * 4).into(),
        usage: BufferUsages::MAP_READ | BufferUsages::COPY_DST,
        mapped_at_creation: false,
    });
    let mut encoder = gpu
        .device
        .create_command_encoder(&CommandEncoderDescriptor::default());
    let (eye, up) = if effects.is_some() {
        (Vec3::Y * 4., Vec3::NEG_Z)
    } else {
        (Vec3::Z * 4., Vec3::Y)
    };
    let view = rh::view::look_at_mat4(eye, Vec3::ZERO, up);
    let projection = rh::proj::directx::orthographic(-1.0, 1.0, -1.0, 1.0, 0.1, 10.0);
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
        SceneOverlays {
            vfx: effects.map(|fx| fx as &mut dyn amper_render::PassContributor),
            ui: None,
        },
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

fn render(preset: Preset, slots: &[Value], cap: f32) -> Result<f32, Error> {
    let mut materials = json!({"background":{"blend":"opaque","color":[0.4,0.4,0.4]}});
    let mut boxes = vec![json!({"material":"background","center":[0,-1,0],"size":[3,0.1,3]})];
    for (index, slot) in slots.iter().enumerate() {
        let name = index.to_string();
        materials[&name] = slot.clone();
        boxes.push(json!({"material":name,"center":[0,index as f32 * 0.3,0],"size":[1,0.1,1]}));
    }
    let recipe = json!({"recipe":"probe","anchor":"event","clock":"world","life":1,"priority":"minor",
        "layers":[{"mesh":{"materials":materials,"boxes":boxes,"coverage_cap":cap}}]});
    let mut fx = Vfx::with_capacity(1);
    fx.load_recipes(&DataPath::from_bytes(
        "test.json",
        recipe.to_string().into_bytes(),
        0,
    ))?;
    let mut setup = RenderSetup::default();
    fx.prepare_meshes(&mut setup, 100, |_| Ok(None))?;
    fx.spawn(
        fx.recipe("probe").unwrap(),
        Anchor::Point(Vec3::ZERO),
        &SpawnParams::default(),
    );
    let time = FrameTime::default();
    let mut timelines = Timelines::new(1);
    timelines.begin(time);
    fx.update(time, &timelines, &NoRigs);
    let mut scene = Scene::default();
    fx.submit_scene(&mut scene);
    let (device, queue) = device()?;
    let gpu = GpuCx::new(&device, &queue);
    let mut renderer = Renderer::new(&gpu, FORMAT, preset, &setup)?;
    let image = capture(&gpu, &mut renderer, &scene, None)?;
    let mean = |start: usize| {
        let mut sum = 0.;
        for y in 24..40 {
            for x in start..start + 8 {
                sum += f32::from(image[(y * SIDE as usize + x) * 4]);
            }
        }
        sum / 128.
    };
    Ok(mean(28) / mean(4))
}

#[test]
fn a_box_with_an_unknown_material_does_not_discard_the_valid_box_or_bundle() -> Result<(), Error> {
    let recipes = json!({"recipes":[
        {"recipe":"probe","anchor":"event","clock":"world","life":1,"priority":"minor",
         "layers":[{"mesh":{"materials":{"glass":{"blend":"opaque"}},"boxes":[
            {"material":"glas","center":[0,0,0],"size":[1,1,1]},
            {"material":"glass","center":[1,0,0],"size":[1,1,1]}]}}]},
        {"recipe":"other","anchor":"event","clock":"world","life":1,"priority":"minor",
         "layers":[{"quad":{"shape":"glow"}}]}
    ]});
    let path = DataPath::from_bytes("test.json", recipes.to_string().into_bytes(), 0);
    let mut fx = Vfx::with_capacity(1);
    fx.load_recipes(&path)?;
    assert!(fx.recipe("other").is_some());
    let (next, _) = fx.prepare_meshes(&mut RenderSetup::default(), 100, |_| Ok(None))?;
    assert_eq!(next, 101);
    assert_eq!(fx.recipe_models(fx.recipe("probe").unwrap()).count(), 1);
    Ok(())
}

#[test]
fn legacy_alpha_keeps_its_emission_bias() -> Result<(), Error> {
    let alpha = json!({"blend":"alpha","color":[0.1,0.1,0.1],"opacity":0.5});
    let ratio = render(Preset::High, &[alpha], 0.)?;
    // Both sides of the box add 0.1 * 0.30 * 0.5 over 0.4.
    assert!((ratio - 1.075).abs() < 0.02, "{ratio}");
    Ok(())
}

#[test]
fn dark_alpha_over_attenuates_the_background() -> Result<(), Error> {
    let smoke = json!({"blend":"alpha_over","color":[0.0,0.0,0.0],"opacity":0.5});
    let ratio = render(Preset::High, &[smoke], 0.)?;
    assert!((ratio - 0.25).abs() < 0.03, "{ratio}");
    let grey = json!({"blend":"alpha_over","color":[0.1,0.1,0.1],"opacity":0.5});
    let ratio = render(Preset::High, &[grey], 0.)?;
    // The two faces leave 25% of the background and contribute 75% grey.
    assert!((ratio - 0.4375).abs() < 0.03, "{ratio}");
    Ok(())
}

#[test]
fn overlapping_additive_slots_sum() -> Result<(), Error> {
    let glow = json!({"blend":"additive","emission":0.05});
    let one = render(Preset::High, std::slice::from_ref(&glow), 0.)?;
    let two = render(Preset::High, &[glow.clone(), glow], 0.)?;
    assert!(
        one > 1.15 && ((two - 1.) / (one - 1.) - 2.).abs() < 0.1,
        "{one} {two}"
    );
    Ok(())
}

#[test]
fn emission_limit_raises_capped_light_only_in_hdr() -> Result<(), Error> {
    let core = json!({"blend":"additive","emission":4.0});
    let mut limited = core.clone();
    limited["emission_limit"] = json!(3.0);
    for preset in [Preset::High, Preset::Medium] {
        let base = render(preset, std::slice::from_ref(&core), 0.05)?;
        let raised = render(preset, std::slice::from_ref(&limited), 0.05)?;
        if preset.is_high() {
            assert!(raised / base > 1.3, "{raised} {base}");
        } else {
            assert!((raised / base - 1.).abs() < 0.02, "{raised} {base}");
        }
    }
    Ok(())
}

#[test]
fn opaque_limit_replaces_the_hdr_multiplier_cap() -> Result<(), Error> {
    let mut slot = json!({"blend":"opaque","color":[0.2,0.2,0.2],"emission":4.0});
    let base = render(Preset::High, std::slice::from_ref(&slot), 0.)?;
    assert!((base - 0.64).abs() < 0.02, "{base}");
    slot["emission_limit"] = json!(3.0);
    let raised = render(Preset::High, std::slice::from_ref(&slot), 0.)?;
    assert!((raised - 1.5).abs() < 0.03, "{raised}");
    let ldr = render(Preset::Medium, &[slot], 0.)?;
    assert!((ldr - base).abs() < 0.03, "{ldr} {base}");
    Ok(())
}

#[test]
fn impact_pixels() -> Result<(), Error> {
    struct Pose(f32);
    impl Sockets for Pose {
        fn root(&self, _: RigId) -> Option<Affine3A> {
            Some(Affine3A::IDENTITY)
        }
        fn socket(&self, _: RigId, id: SocketId) -> Option<Affine3A> {
            let z = if id.0 == 0 { -0.5 } else { 0.5 + self.0 * 0.5 };
            Some(Affine3A::from_translation(Vec3::new(self.0, 0.1, z)))
        }
    }
    let (device, queue) = device()?;
    let gpu = GpuCx::new(&device, &queue);
    let mut fx = Vfx::with_capacity(8);
    fx.load_recipes(&DataPath::from_bytes(
        "impacts.json",
        &include_bytes!("../recipes/impacts.json")[..],
        0,
    ))?;
    let ground = json!({"recipe":"floor","life":10,"priority":"minor","clock":"world","anchor":"event","layers":[{"mesh":{"materials":{"floor":{"blend":"opaque","color":[0.4,0.4,0.4]}},"boxes":[{"material":"floor","center":[0,0,-0.06],"size":[3,3,0.1]}]}}]});
    fx.load_recipes(&DataPath::from_bytes(
        "floor.json",
        ground.to_string().into_bytes(),
        0,
    ))?;
    let mut setup = RenderSetup::default();
    fx.prepare_meshes(&mut setup, 100, |_| Ok(None))?;
    let mut renderer = Renderer::new(&gpu, FORMAT, Preset::High, &setup)?;
    let point = Anchor::Point(Vec3::ZERO);
    fx.spawn(fx.recipe("floor").unwrap(), point, &Default::default());
    let mut clocks = Timelines::default();
    let mut draw = |name: &str, age: f32| -> Result<Vec<u8>, Error> {
        let anchor = if name == "sweep" {
            Anchor::Socket {
                rig: RigId(0),
                socket: SocketId(0),
                upright: false,
            }
        } else {
            point
        };
        let h = fx.spawn_at_age(fx.recipe(name).unwrap(), anchor, &Default::default(), age);
        for x in [-0.55, 0.55] {
            let time = FrameTime {
                dt: 0.01,
                ..Default::default()
            };
            clocks.begin(time);
            fx.update(time, &clocks, &Pose(x));
            clocks.end_frame();
        }
        let mut scene = Scene::default();
        fx.submit_scene(&mut scene);
        let pixels = capture(&gpu, &mut renderer, &scene, Some(&mut fx))?;
        fx.stop(h);
        if let Some(dir) = std::env::var_os("AMPER_IMPACT_CAPTURE") {
            let mut ppm = b"P6\n64 64\n255\n".to_vec();
            for pixel in pixels.as_chunks::<4>().0 {
                ppm.extend_from_slice(&pixel[..3]);
            }
            std::fs::write(
                std::path::PathBuf::from(dir).join(format!("{name}-{age}.ppm")),
                ppm,
            )?;
        }
        Ok(pixels)
    };
    let sweep = draw("sweep", 0.)?;
    let small = draw("shockwave", 0.08)?;
    let ring = draw("shockwave", 0.2)?;
    let scorch = draw("scorch", 0.)?;
    let faded = draw("scorch", 1.3)?;
    let blood = draw("blood", 0.)?;
    let pixel = |img: &[u8], x: usize, y: usize, c: usize| i32::from(img[(y * 64 + x) * 4 + c]);
    let mid = |img: &[u8], c| pixel(img, 32, 32, c);
    assert!(mid(&sweep, 2) > pixel(&sweep, 2, 2, 2) + 30);
    assert!(pixel(&small, 40, 32, 0) > pixel(&small, 47, 32, 0) + 20);
    assert!(pixel(&ring, 47, 32, 0) > mid(&ring, 0) + 20);
    assert!(mid(&scorch, 0) + 30 < mid(&faded, 0));
    assert!(mid(&blood, 0) > mid(&blood, 1) + 30);
    Ok(())
}
