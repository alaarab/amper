#![cfg(any(target_os = "linux", target_os = "macos"))]
#![allow(clippy::disallowed_methods, reason = "time the GPU benchmark")]
use amper_client_core::Error;
use amper_render::{
    Preset,
    multimesh::{Surface, *},
    wgpu::{util::DeviceExt, *},
};
use glam::{Affine3A, Mat4, Vec3};
use pollster::block_on;
const SIDE: u32 = 64;
const FORMAT: TextureFormat = TextureFormat::Rgba8Unorm;

fn device() -> Result<(Device, Queue), Error> {
    device_with(Features::empty())
}

fn device_with(required_features: Features) -> Result<(Device, Queue), Error> {
    device_limited(required_features, Limits::downlevel_defaults())
}

fn device_limited(
    required_features: Features,
    required_limits: Limits,
) -> Result<(Device, Queue), Error> {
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
        required_limits,
        ..Default::default()
    }))?)
}

fn capture(
    device: &Device,
    queue: &Queue,
    surface: Surface,
    time: f32,
    cheap: bool,
    bench: bool,
) -> Result<Vec<u8>, Error> {
    let water = matches!(surface, Surface::Water);
    let vp = if water {
        Mat4::from_cols_array(&[
            1., 0., 0., 0., 0., 0.35, 0.1, 0., 0., 1., 0., 0., 0., 0., 0.5, 1.,
        ])
    } else {
        Mat4::IDENTITY
    };
    let env = Environment {
        view_projection: vp.to_cols_array_2d(),
        wind: [1., 0., 1., 0.6],
        water: [time, 0.14, 0.4, 0.17],
    };
    let buffer_init = |usage, contents: &[u8]| {
        device.create_buffer_init(&util::BufferInitDescriptor {
            usage,
            contents,
            label: None,
        })
    };
    let settings = buffer_init(BufferUsages::UNIFORM, bytemuck::bytes_of(&env));
    let mut positions = Vec::new();
    let mut indices = Vec::new();
    for j in 0..=32u32 {
        for i in 0..=32u32 {
            let x = i as f32 / 16. - 1.;
            let y = j as f32 / 16.;
            positions.push(if water {
                [x, 0., y - 1.]
            } else {
                [x * (0.18 - 0.07 * y), y, 0.]
            });
            if i < 32 && j < 32 {
                let n = j * 33 + i;
                indices.extend([n, n + 1, n + 33, n + 1, n + 34, n + 33]);
            }
        }
    }
    if bench {
        positions = vec![[0., 0., 0.], [0.005, 0., 0.], [0., 0.005, 0.]];
        indices = vec![0, 1, 2];
    }
    let vertices = buffer_init(BufferUsages::VERTEX, bytemuck::cast_slice(&positions));
    let index = buffer_init(BufferUsages::INDEX, bytemuck::cast_slice(&indices));
    let items = (0..if bench { 100_000 } else { 1 }).map(|n| {
        let t = if bench {
            Vec3::new(
                (n % 400) as f32 / 200. - 1.,
                (n / 400) as f32 / 125. - 1.,
                0.5,
            )
        } else if water {
            Vec3::ZERO
        } else {
            Vec3::new(-0.3, -1., 0.5)
        };
        Placement::new(
            Affine3A::from_translation(t),
            if water { [1.; 4] } else { [0.2, 0.8, 0.3, 1.] },
            if water {
                [0.5, 0., 0., 0.5]
            } else {
                [2., 0., 0.6, 0.11]
            },
        )
    });
    let mesh = MultiMesh::new(
        items,
        0.2,
        if bench { 0.01 } else { 2. },
        if bench { 0. } else { 1. },
    );
    if bench {
        assert_eq!(mesh.gpu_bytes(), 8_000_000);
        assert_eq!(
            mesh.visible(vp, 64, Preset::High, &[0.], |_| false)
                .map(|(r, _)| r.len())
                .sum::<usize>(),
            100000
        );
    }
    let batch = mesh.bake(
        device,
        &[Level {
            indices: 0..indices.len() as u32,
            error: 0.,
        }],
    );
    let pipeline = pipeline(device, FORMAT, None, surface, Preset::High, cheap);
    let size = Extent3d {
        width: SIDE,
        height: SIDE,
        depth_or_array_layers: 1,
    };
    let tex = |usage, format| {
        device.create_texture(&TextureDescriptor {
            label: None,
            size,
            mip_level_count: 1,
            sample_count: 1,
            dimension: TextureDimension::D2,
            format,
            usage,
            view_formats: &[],
        })
    };
    let image = tex(
        TextureUsages::COPY_SRC | TextureUsages::RENDER_ATTACHMENT,
        FORMAT,
    );
    let view = image.create_view(&Default::default());
    let input = |data: &[u8], format| {
        let t = tex(
            TextureUsages::TEXTURE_BINDING | TextureUsages::COPY_DST,
            format,
        );
        queue.write_texture(
            t.as_image_copy(),
            data,
            TexelCopyBufferLayout {
                offset: 0,
                bytes_per_row: Some(SIDE * 4),
                rows_per_image: None,
            },
            size,
        );
        t.create_view(&Default::default())
    };
    let pattern: Vec<u8> = (0..4096)
        .flat_map(|n| [255, if n % 8 < 4 { 0 } else { 255 }, 0, 255])
        .collect();
    let scene = input(&pattern, FORMAT);
    let depths: Vec<f32> = (0..4096).map(|n| 1. + (n % 64) as f32 / 64.).collect();
    let depth = input(bytemuck::cast_slice(&depths), TextureFormat::R32Float);
    let mut entries = vec![BindGroupEntry {
        binding: 0,
        resource: settings.as_entire_binding(),
    }];
    if water && !cheap {
        entries.extend([
            BindGroupEntry {
                binding: 1,
                resource: BindingResource::TextureView(&scene),
            },
            BindGroupEntry {
                binding: 2,
                resource: BindingResource::TextureView(&depth),
            },
        ]);
    }
    let group = device.create_bind_group(&BindGroupDescriptor {
        label: None,
        layout: &pipeline.get_bind_group_layout(0),
        entries: &entries,
    });
    let buffer = device.create_buffer(&BufferDescriptor {
        label: None,
        size: 16384,
        usage: BufferUsages::MAP_READ | BufferUsages::COPY_DST,
        mapped_at_creation: false,
    });
    let mut encoder = device.create_command_encoder(&Default::default());
    // wall-clock: real time for the ignored 100k benchmark.
    let start = bench.then(std::time::Instant::now);
    let frames = if bench { 10 } else { 1 };
    for frame in 0..frames {
        let mut pass = encoder.begin_render_pass(&RenderPassDescriptor {
            color_attachments: &[Some(RenderPassColorAttachment {
                view: &view,
                resolve_target: None,
                depth_slice: None,
                ops: Operations {
                    load: LoadOp::Clear(Color::BLACK),
                    store: StoreOp::Store,
                },
            })],
            ..Default::default()
        });
        pass.set_pipeline(&pipeline);
        pass.set_bind_group(0, &group, &[]);
        pass.set_vertex_buffer(0, vertices.slice(..));
        pass.set_index_buffer(index.slice(..), IndexFormat::Uint32);
        batch.draw(&mut pass, vp, SIDE, Preset::High, |_| false);
        drop(pass);
        if frame + 1 < frames {
            queue.submit([encoder.finish()]);
            encoder = device.create_command_encoder(&Default::default());
        }
    }
    let (width, height) = (SIDE, SIDE);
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
    let submit = queue.submit([encoder.finish()]);
    let slice = buffer.slice(..);
    let (tx, rx) = std::sync::mpsc::sync_channel(1);
    slice.map_async(MapMode::Read, move |result| tx.send(result).unwrap());
    device.poll(PollType::Wait {
        submission_index: Some(submit),
        timeout: Some(std::time::Duration::from_secs(60)),
    })?;
    rx.recv_timeout(std::time::Duration::from_secs(60))??;
    if let Some(start) = start {
        let average = start.elapsed() / frames;
        eprintln!("100k frame including readback {average:?}");
        assert!(
            average < std::time::Duration::from_secs(1),
            "Over one second per software frame"
        );
    }
    let pixels = slice.get_mapped_range()?.to_vec();
    if let Ok(dir) = std::env::var("SCATTER_CAPTURE") {
        let name = if water {
            "water"
        } else if bench {
            "bench"
        } else {
            "wind"
        };
        std::fs::write(format!("{dir}/{name}-{time}-{cheap}.rgba"), &pixels)?;
    }
    Ok(pixels)
}

#[test]
fn scatter_images() -> Result<(), Error> {
    let (d, q) = device()?;
    let render = |surface, t, cheap| capture(&d, &q, surface, t, cheap, false);
    let wind = render(Surface::Wind, 0., false)?;
    let gust = render(Surface::Wind, 1., false)?;
    assert_ne!(wind, gust);
    assert_eq!(wind[16128..], gust[16128..]);
    let water = render(Surface::Water, 0., false)?;
    let low = render(Surface::Water, 0., true)?;
    assert_ne!(water, low);
    let pixel = |x: usize| water[(32 * 64 + x) * 4];
    assert!(pixel(5) > pixel(55));
    assert!(pixel(0) < pixel(5));
    assert!(low[4 * (32 * 64 + 14) + 1] > low[4 * (32 * 64 + 52) + 1]);
    // A displaced bright stripe crosses into a dark texel near mid-depth.
    let displaced =
        (10..54).any(|y| (32..48).any(|x| x % 8 < 4 && water[(y * 64 + x) * 4 + 1] > 102));
    assert!(displaced, "refraction never shifted a bright stripe");
    let tip = |pixels: &[u8]| {
        pixels[..8 * 256]
            .as_chunks::<4>()
            .0
            .iter()
            .enumerate()
            .filter_map(|(i, p)| (p[1] > 100).then_some(i % 64))
            .max()
            .unwrap()
    };
    assert!(tip(&gust) > tip(&wind) + 5);
    Ok(())
}
#[test]
#[ignore = "measure on an idle GPU host"]
fn scatter_100k() -> Result<(), Error> {
    let (d, q) = device()?;
    let pixels = capture(&d, &q, Surface::Solid, 0., false, true)?;
    assert!(pixels.as_chunks::<4>().0.iter().any(|p| p[1] > 100));
    Ok(())
}
#[test]
fn scatter_visibility() {
    let mesh = MultiMesh::new(
        [-4., -0.1, 1.05].map(|x| {
            Placement::new(
                Affine3A::from_translation(Vec3::new(x, 0., 0.5)),
                [1.; 4],
                [0.; 4],
            )
        }),
        1.,
        0.1,
        0.,
    );
    let levels = [0., 0.01, 0.03];
    assert_eq!(
        mesh.visible(Mat4::IDENTITY, 200, Preset::High, &levels, |c| c.min.x < 0.)
            .collect::<Vec<_>>(),
        vec![(2..3, 1)]
    );
    assert_eq!(
        mesh.visible(Mat4::IDENTITY, 200, Preset::Mobile, &levels, |_| false)
            .map(|(_, lod)| lod)
            .collect::<Vec<_>>(),
        vec![2, 2]
    );
}

#[test]
fn scatter_occlusion() {
    let mesh = MultiMesh::new(
        [Placement::new(
            Affine3A::from_translation(Vec3::Z * 0.5),
            [1.; 4],
            [0.; 4],
        )],
        2.,
        0.1,
        0.,
    );
    let count = |farthest: &[f32]| {
        let depth = Occlusion {
            size: [2, 2],
            farthest,
            view_projection: Mat4::IDENTITY,
        };
        mesh.visible(Mat4::IDENTITY, 64, Preset::High, &[0.], |chunk| {
            depth.hidden(chunk)
        })
        .count()
    };
    assert_eq!(count(&[0.2; 4]), 0);
    assert_eq!(count(&[1., 0.2, 0.2, 0.2]), 1);
    assert_eq!(count(&[0.4; 4]), 1);
}

/// A four metre square of scene water around the origin.
fn water_quad(d: &Device) -> SceneBatch {
    let mesh = MultiMesh::new(
        [Placement::new(
            Affine3A::IDENTITY,
            [1.; 4],
            [0., 0., 0., 1.],
        )],
        16.,
        3.,
        1.,
    );
    let batch = mesh.bake(
        d,
        &[Level {
            indices: 0..6,
            error: 0.,
        }],
    );
    let buffer = |usage, contents: &[u8]| {
        d.create_buffer_init(&util::BufferInitDescriptor {
            label: None,
            usage,
            contents,
        })
    };
    SceneBatch::new(
        batch,
        buffer(
            BufferUsages::VERTEX,
            bytemuck::cast_slice(&[[-2f32, 0., -2.], [2., 0., -2.], [2., 0., 2.], [-2., 0., 2.]]),
        ),
        buffer(
            BufferUsages::INDEX,
            bytemuck::cast_slice(&[0u32, 2, 1, 0, 3, 2]),
        ),
        Surface::Water,
    )
}

#[test]
fn scatter_scene_pass() -> Result<(), Error> {
    use amper_assets::Assets;
    use amper_client_core::PaletteArena;
    use amper_render::{
        FrameGpu, GpuCx, PassContributor, RenderSetup, Renderer, Scene, SceneOverlays,
    };
    let (d, q) = device()?;
    let gpu = GpuCx::new(&d, &q);
    let size = Extent3d {
        width: SIDE,
        height: SIDE,
        depth_or_array_layers: 1,
    };
    let image = d.create_texture(&TextureDescriptor {
        label: None,
        size,
        mip_level_count: 1,
        sample_count: 1,
        dimension: TextureDimension::D2,
        format: FORMAT,
        usage: TextureUsages::RENDER_ATTACHMENT | TextureUsages::COPY_SRC,
        view_formats: &[],
    });
    let view = image.create_view(&Default::default());
    let mut water = water_quad(&d);
    let eye = Vec3::new(0., 2., 1.);
    let camera = glam::camera::rh::view::look_at_mat4(eye, Vec3::ZERO, Vec3::Y);
    let vp = glam::camera::rh::proj::directx::perspective(0.9, 1., 0.1, 100.) * camera;
    let id = amper_render::ModelId(14);
    let mut setup = RenderSetup::default();
    setup.register_model(id, amper_render::primitives::cuboid());
    setup.set_material_module(
        id,
        wind_material(
            amper_render::primitives::lit_material_shadowed([1.; 3]),
            0.3,
        ),
    );
    let group = std::sync::Arc::new(MultiMesh::new(
        [Placement::new(
            Affine3A::IDENTITY,
            [0.2, 0.9, 0.3, 1.],
            [0.5, 0., 0.16, 0.04],
        )],
        4.,
        1.,
        0.3,
    ));
    let mut scene = Scene::default();
    scene.set_game_uniform(bytemuck::cast_slice(&[1f32, 0., 1., 0.4]));
    group.submit(&mut scene, id, [0., 0.01, 0.03], None);
    for preset in [Preset::High, Preset::Medium, Preset::Mobile] {
        let mut renderer = Renderer::new(&gpu, FORMAT, preset, &setup)?;
        let mut previous = Vec::new();
        for frame in 0..2 {
            let mut encoder = d.create_command_encoder(&Default::default());
            renderer.encode(
                &gpu,
                &mut encoder,
                &view,
                &FrameGpu {
                    time: amper_client_core::FrameTime {
                        now: f64::from(frame),
                        ..Default::default()
                    },
                    size: [SIDE; 2],
                    scene: &scene,
                    palettes: &PaletteArena::new(0, 0),
                    view_projection: vp,
                    view: Some(camera),
                    eye: Some(eye),
                    render_scale: 1.,
                },
                &Assets::default(),
                SceneOverlays {
                    vfx: Some(&mut water),
                    ui: None,
                },
            )?;
            assert_eq!(
                renderer.frame_stats().uploads.instance_bytes > 0,
                frame == 0
            );
            assert_eq!(water.opaque_snapshot().is_some(), preset != Preset::Mobile);
            let readback = d.create_buffer(&BufferDescriptor {
                label: Some("animated scene pixels"),
                size: 16384,
                usage: BufferUsages::MAP_READ | BufferUsages::COPY_DST,
                mapped_at_creation: false,
            });
            encoder.copy_texture_to_buffer(
                image.as_image_copy(),
                TexelCopyBufferInfo {
                    buffer: &readback,
                    layout: TexelCopyBufferLayout {
                        offset: 0,
                        bytes_per_row: Some(256),
                        rows_per_image: Some(64),
                    },
                },
                size,
            );
            let submit = q.submit([encoder.finish()]);
            let slice = readback.slice(..);
            let (tx, rx) = std::sync::mpsc::sync_channel(1);
            slice.map_async(MapMode::Read, move |result| tx.send(result).unwrap());
            d.poll(PollType::Wait {
                submission_index: Some(submit),
                timeout: Some(std::time::Duration::from_secs(60)),
            })?;
            rx.recv_timeout(std::time::Duration::from_secs(60))??;
            let pixels = slice.get_mapped_range()?.to_vec();
            if frame == 1 {
                let changed = pixels
                    .iter()
                    .zip(&previous)
                    .filter(|(a, b)| a.abs_diff(**b) > 5)
                    .count();
                assert!(
                    changed > 64,
                    "{preset:?} animation changed only {changed} channels"
                );
            }
            if let Ok(dir) = std::env::var("SCATTER_CAPTURE") {
                std::fs::write(format!("{dir}/scene-{preset:?}-{frame}.rgba"), &pixels)?;
            }
            previous = pixels;
        }
    }
    Ok(())
}

#[test]
fn scene_water_compiles_once_across_sizes() -> Result<(), Error> {
    use amper_client_core::PaletteArena;
    use amper_render::{
        FrameGpu, GpuCx, PassContributor, RenderSetup, Renderer, Scene, SceneOverlays,
    };
    let (d, q) = device()?;
    let gpu = GpuCx::new(&d, &q);
    let mut water = water_quad(&d);
    let mut renderer = Renderer::new(&gpu, FORMAT, Preset::High, &RenderSetup::default())?;
    for side in [SIDE, 2 * SIDE, SIDE] {
        let output = d.create_texture(&TextureDescriptor {
            label: None,
            size: Extent3d {
                width: side,
                height: side,
                depth_or_array_layers: 1,
            },
            mip_level_count: 1,
            sample_count: 1,
            dimension: TextureDimension::D2,
            format: FORMAT,
            usage: TextureUsages::RENDER_ATTACHMENT,
            view_formats: &[],
        });
        let mut encoder = d.create_command_encoder(&Default::default());
        renderer.encode(
            &gpu,
            &mut encoder,
            &output.create_view(&Default::default()),
            &FrameGpu {
                time: Default::default(),
                size: [side; 2],
                scene: &Scene::default(),
                palettes: &PaletteArena::new(0, 0),
                view_projection: Mat4::IDENTITY,
                view: None,
                eye: None,
                render_scale: 1.,
            },
            &amper_assets::Assets::default(),
            SceneOverlays {
                vfx: Some(&mut water),
                ui: None,
            },
        )?;
        q.submit([encoder.finish()]);
        assert_eq!(water.opaque_snapshot().unwrap().texture().width(), side);
        assert_eq!(gpu.collector.counts().vfx, 1, "a new size compiles none");
    }
    Ok(())
}

#[test]
fn scatter_streams_survive_reordering() -> Result<(), Error> {
    use amper_client_core::PaletteArena;
    use amper_render::{FrameGpu, GpuCx, RenderSetup, Renderer, Scene, SceneOverlays};
    let limits = Limits {
        max_buffer_size: 32 << 20,
        ..Limits::downlevel_defaults()
    };
    let (d, q) = device_limited(Features::empty(), limits)?;
    let gpu = GpuCx::new(&d, &q);
    let view = d
        .create_texture(&TextureDescriptor {
            label: None,
            size: Extent3d {
                width: SIDE,
                height: SIDE,
                depth_or_array_layers: 1,
            },
            mip_level_count: 1,
            sample_count: 1,
            dimension: TextureDimension::D2,
            format: FORMAT,
            usage: TextureUsages::RENDER_ATTACHMENT,
            view_formats: &[],
        })
        .create_view(&Default::default());
    let id = amper_render::ModelId(14);
    let mut setup = RenderSetup::default();
    setup.register_model(id, amper_render::primitives::cuboid());
    let group = |count: usize| {
        let item = Placement::new(Affine3A::IDENTITY, [1.; 4], [0.; 4]);
        std::sync::Arc::new(MultiMesh::new(vec![item; count], 4., 1., 0.))
    };
    let [a, b, c] = [1, 2, 3].map(group);
    let renderer = Renderer::new(&gpu, FORMAT, Preset::Medium, &setup)?;
    let renderer = std::cell::RefCell::new(renderer);
    let uploaded = |groups: &[&std::sync::Arc<MultiMesh>]| -> Result<usize, Error> {
        let mut scene = Scene::default();
        for group in groups {
            group.submit(&mut scene, id, [0., 0.01, 0.03], None);
        }
        let mut encoder = d.create_command_encoder(&Default::default());
        let mut renderer = renderer.borrow_mut();
        renderer.encode(
            &gpu,
            &mut encoder,
            &view,
            &FrameGpu {
                time: Default::default(),
                size: [SIDE; 2],
                scene: &scene,
                palettes: &PaletteArena::new(0, 0),
                view_projection: Mat4::IDENTITY,
                view: None,
                eye: None,
                render_scale: 1.,
            },
            &Default::default(),
            SceneOverlays::default(),
        )?;
        q.submit([encoder.finish()]);
        Ok(renderer.frame_stats().uploads.instance_bytes)
    };
    let one = uploaded(&[&a])?;
    assert!(one > 0);
    assert_eq!(uploaded(&[&a, &b])?, 2 * one);
    assert_eq!(uploaded(&[&b, &a])?, 0, "swapped");
    assert_eq!(uploaded(&[&c, &b, &a])?, 3 * one, "inserted first");
    assert_eq!(uploaded(&[&b, &a])?, 0, "first removed");
    assert_eq!(uploaded(&[&b, &c, &a])?, 3 * one, "c was dropped");
    // The same group twice needs a stream for each, and keeps both.
    assert_eq!(uploaded(&[&a, &b, &a])?, one);
    assert_eq!(uploaded(&[&a, &a, &b])?, 0);
    renderer.borrow_mut().asset_event(
        &gpu,
        amper_assets::AssetEvent::GeometryReady {
            id: amper_render::ModelId(15),
            revision: 1,
            model: std::sync::Arc::new(amper_render::primitives::cuboid()),
        },
    )?;
    assert_eq!(uploaded(&[&a, &a, &b])?, 0, "another model loaded");
    // A group that the device cannot hold is an error of the frame, like a mesh.
    let refused = uploaded(&[&group((32 << 20) / one + 1)]).unwrap_err();
    assert!(refused.to_string().contains("MultiMesh"), "{refused}");
    Ok(())
}

#[test]
fn scatter_depth_tiles() {
    let mut grid = DepthTiles::new([32, 32], Mat4::IDENTITY);
    grid.triangle([
        Vec3::new(-1., -1., 0.2),
        Vec3::new(1., -1., 0.2),
        Vec3::new(0., 1., 0.2),
    ]);
    let p = |x| {
        Placement::new(
            Affine3A::from_translation(Vec3::new(x, 0., 0.5)),
            [1.; 4],
            [0.; 4],
        )
    };
    let mesh = MultiMesh::new([p(0.), p(0.9)], 0.25, 0.05, 0.);
    let ranges = mesh
        .visible(Mat4::IDENTITY, 32, Preset::High, &[0.], |c| {
            grid.grid().hidden(c)
        })
        .collect::<Vec<_>>();
    assert_eq!(ranges, vec![(1..2, 0)]);
}

#[test]
fn scatter_shear_keeps_fine_detail() {
    let mut transform = Affine3A::IDENTITY;
    transform.matrix3.y_axis.x = 1.;
    let mesh = MultiMesh::new([Placement::new(transform, [1.; 4], [0.; 4])], 1., 0.1, 0.);
    // At 100 px per unit the longest column predicts 0.92 px, but
    // the largest singular value gives 1.05 px of projected error.
    assert_eq!(
        mesh.visible(Mat4::IDENTITY, 200, Preset::High, &[0., 0.0065], |_| false)
            .next(),
        Some((0..1, 0))
    );
}

#[test]
fn scatter_depth_displacement_keeps_fine_detail_off_axis() {
    let vp = glam::camera::rh::proj::directx::perspective(90_f32.to_radians(), 1., 0.1, 500.);
    let level = |x| {
        let transform = Affine3A::from_translation(Vec3::new(x, 0., -7.));
        let mesh = MultiMesh::new([Placement::new(transform, [1.; 4], [0.; 4])], 1., 0.1, 0.);
        mesh.visible(vp, 1000, Preset::High, &[0., 0.0125], |_| false)
            .next()
    };
    assert_eq!(level(0.), Some((0..1, 1)));
    assert_eq!(level(6.), Some((0..1, 0)));
}

#[test]
fn scatter_detail_accounts_for_horizontal_scale() {
    let item = Placement::new(Affine3A::IDENTITY, [1.; 4], [0.; 4]);
    let mesh = MultiMesh::new([item], 1., 0.1, 0.);
    let vp = Mat4::from_scale(Vec3::new(2., 1., 1.));
    assert_eq!(
        mesh.visible(vp, 200, Preset::High, &[0., 0.006], |_| false)
            .next(),
        Some((0..1, 0))
    );
}
