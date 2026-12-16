//! Capture the loading bay with and without projected materials.
use amper_assets::{Assets, Material, Shading};
use amper_client_core::{Error, PaletteArena};
use amper_render::{
    Decal, FrameGpu, GpuCx, Lighting, Look, ModelId, Preset, RenderSetup, Renderer, Scene,
    SceneOverlays, primitives, wgpu::*,
};
use glam::{Affine3A, Quat, Vec3, camera::rh};
use pollster::block_on;

const FORMAT: TextureFormat = TextureFormat::Rgba8Unorm;

fn render(
    gpu: &GpuCx<'_>,
    renderer: &mut Renderer,
    scene: &Scene,
    width: u32,
) -> Result<Vec<u8>, Error> {
    let height = width * 9 / 16;
    let now = 0.0;
    let overlays = SceneOverlays::default();
    let size = Extent3d {
        width,
        height,
        depth_or_array_layers: 1,
    };
    let image = gpu.device.create_texture(&TextureDescriptor {
        label: Some("decal readback"),
        size,
        mip_level_count: 1,
        sample_count: 1,
        dimension: TextureDimension::D2,
        format: FORMAT,
        usage: TextureUsages::RENDER_ATTACHMENT | TextureUsages::COPY_SRC,
        view_formats: &[],
    });
    let buffer = gpu.device.create_buffer(&BufferDescriptor {
        label: Some("decal readback"),
        size: (width * height * 4).into(),
        usage: BufferUsages::MAP_READ | BufferUsages::COPY_DST,
        mapped_at_creation: false,
    });
    let mut encoder = gpu
        .device
        .create_command_encoder(&CommandEncoderDescriptor::default());
    let eye = Vec3::new(4., 5., 10.);
    let view = rh::view::look_at_mat4(eye, Vec3::new(-0.2, 1.10, 0.5), Vec3::Y);
    let projection = rh::proj::directx::orthographic(-5.12, 5.12, -2.88, 2.88, 0.1, 30.);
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
            palettes: &PaletteArena::new(0, 0),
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
        timeout: Some(std::time::Duration::from_secs(45)),
    })?;
    rx.recv_timeout(std::time::Duration::from_secs(45))??;
    Ok(slice.get_mapped_range()?.to_vec())
}

fn bay() -> (RenderSetup, Scene) {
    let mut setup = RenderSetup::default();
    setup.set_lighting(&Lighting::default().sun_toward(Vec3::new(-0.5, 0.8, 0.65)));
    let mut scene = Scene::default();
    for (i, color) in [
        [0.23, 0.29, 0.33, 1.],
        [0.13, 0.2, 0.25, 1.],
        [0.05, 0.08, 0.1, 1.],
        [0.55, 0.21, 0.065, 1.],
        [0.85, 0.44, 0.12, 1.],
    ]
    .into_iter()
    .enumerate()
    {
        let mut model = primitives::cuboid();
        model.meshes[0].primitives[0].material = Some(0);
        model.materials.push(Material {
            shading: Shading::Pbr,
            base_color: color,
            metallic: 0.06,
            roughness: 0.78,
            ..Default::default()
        });
        setup.register_model(ModelId(i as u32 + 1), model);
    }
    let mut block = |id, x, y, z, w, h, d| {
        scene.mesh(
            ModelId(id),
            Affine3A::from_scale_rotation_translation(
                Vec3::new(w, h, d),
                Quat::IDENTITY,
                Vec3::new(x, y, z),
            ),
            &Look::default(),
        )
    };
    block(3, 0., -0.25, 2., 30., 0.22, 20.);
    for i in -5..6 {
        let x = i as f32 * 2.;
        for j in 0..5 {
            block(1, x, -0.2, -1. + j as f32 * 2., 1.987, 0.2, 1.987);
        }
        block(2, x, 0., -2.2, 1.98, 8., 0.4);
        block(3, x + 1., 0., -2.19, 0.04, 8., 0.35);
    }
    block(3, 0., 0., -2., 24., 0.19, 0.16);
    block(3, 0., 3.15, -2., 24., 0.1, 0.13);
    block(4, 1.65, 0.04, 0., 1.8, 1.7, 1.8);
    for i in 0..6 {
        block(4, 1.65, 1.8, -0.7 + i as f32 * 0.28, 1.68, 0.028, 0.267);
    }
    for x in [1.05, 2.25] {
        block(5, x, 1.83, 0., 0.12, 0.035, 1.72);
    }
    for y in [0., 1.64] {
        block(3, 1.65, y, 0., 1.94, 0.16, 1.94);
    }
    for x in [0.8, 2.5] {
        for z in [-0.85, 0.85] {
            block(5, x, 0.16, z, 0.16, 1.48, 0.16);
        }
    }
    for i in 1..5 {
        block(3, 1.65, i as f32 * 0.29 + 0.16, 0., 1.81, 0.015, 1.81);
    }
    (setup, scene)
}

fn marks(setup: &mut RenderSetup) -> Result<[Decal; 6], Error> {
    use amper_assets::TextureUsage::*;
    let mut layer = |name: &str, usage| {
        setup.decal_layer(
            name,
            usage,
            &std::fs::read(format!("examples/assets/decals/{name}.png"))?,
        )
    };
    let floor = Quat::from_rotation_x(-std::f32::consts::FRAC_PI_2);
    let stamp = |center, rotation, w, h, albedo_map| Decal {
        center,
        rotation,
        half_size: Vec3::new(w, h, 0.14),
        albedo_map,
        ..Default::default()
    };
    Ok([
        stamp(
            Vec3::new(-4., 1.53, -2.),
            Quat::IDENTITY,
            0.91,
            0.91,
            layer("sign", Color)?,
        ),
        Decal {
            emission_map: layer("embers", Color)?,
            emission_energy: 2.8,
            ..stamp(
                Vec3::new(-1.62, 1.4, -2.),
                Quat::IDENTITY,
                0.96,
                0.96,
                layer("char", Color)?,
            )
        },
        Decal {
            orm_map: layer("orm", Data)?,
            ..stamp(
                Vec3::new(1.3, 0., 2.9),
                floor,
                1.9,
                1.15,
                layer("water", Color)?,
            )
        },
        stamp(
            Vec3::new(-1.65, 0., 1.45),
            floor * Quat::from_rotation_z(-0.38),
            0.8,
            1.55,
            layer("boots", Color)?,
        ),
        Decal {
            normal_map: layer("normal", Normal)?,
            ..stamp(
                Vec3::new(-3.35, 0., 0.),
                floor,
                1.2,
                1.2,
                layer("crack", Color)?,
            )
        },
        Decal {
            half_size: Vec3::new(0.97, 0.32, 1.),
            ..stamp(
                Vec3::new(2.55, 0.95, 0.9),
                Quat::from_rotation_y(std::f32::consts::FRAC_PI_4),
                1.,
                1.,
                layer("stripe", Color)?,
            )
        },
    ])
}

fn main() -> Result<(), Error> {
    let adapter = amper_render::instance::offscreen()?.adapter;
    let (device, queue) = block_on(adapter.request_device(&DeviceDescriptor::default()))?;
    let gpu = GpuCx::new(&device, &queue);
    let (mut setup, mut scene) = bay();
    let decals = marks(&mut setup)?;
    eprintln!(
        "Decal atlas including mips: {} GPU bytes",
        setup.decal_atlas_bytes()
    );
    let mut renderer = Renderer::new(&gpu, FORMAT, Preset::High, &setup)?;
    std::fs::create_dir_all(".scratch")?;
    for name in ["before", "after"] {
        if name == "after" {
            for d in decals {
                scene.decal(d);
            }
        }
        let pixels = render(&gpu, &mut renderer, &scene, 1280)?;
        let mut ppm = b"P6\n1280 720\n255\n".to_vec();
        for rgba in pixels.as_chunks::<4>().0 {
            ppm.extend_from_slice(&rgba[..3]);
        }
        std::fs::write(format!(".scratch/decals-{name}.ppm"), ppm)?;
    }
    Ok(())
}
