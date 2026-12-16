//! End-to-end checks for both depth encodings and persistent froxel history.
use crate::{
    Anchor, ParticleSettings, ParticleStyle, RecipeDesc, SpawnParams, Vfx, VolumeParticles,
};
use amper_assets::Assets;
use amper_client_core::{Error, PaletteArena, RigId, SocketId, Sockets, Timelines};
use amper_render::{
    FogSettings, FrameGpu, GpuCx, Look, ModelId, PointLight, Preset, RenderSetup, Renderer, Scene,
    SceneOverlays, primitives, wgpu::*,
};
use glam::{Affine3A, Mat4, Vec3};

struct Empty;
impl Sockets for Empty {
    fn root(&self, _: RigId) -> Option<Affine3A> {
        None
    }
    fn socket(&self, _: RigId, _: SocketId) -> Option<Affine3A> {
        None
    }
}

fn red(
    gpu: &GpuCx<'_>,
    renderer: &mut Renderer,
    scene: &Scene,
    vfx: Option<&mut Vfx>,
    offset: f32,
) -> Result<u8, Error> {
    let size = Extent3d {
        width: 64,
        height: 64,
        depth_or_array_layers: 1,
    };
    let output = gpu.device.create_texture(&TextureDescriptor {
        label: None,
        size,
        mip_level_count: 1,
        sample_count: 1,
        dimension: TextureDimension::D2,
        format: TextureFormat::Rgba8Unorm,
        usage: TextureUsages::RENDER_ATTACHMENT | TextureUsages::COPY_SRC,
        view_formats: &[],
    });
    let mut encoder = gpu.device.create_command_encoder(&Default::default());
    let vp = Mat4::from_translation(Vec3::X * offset) * Mat4::from_scale(Vec3::new(1., 1., -1.));
    renderer.encode(
        gpu,
        &mut encoder,
        &output.create_view(&Default::default()),
        &FrameGpu {
            time: Default::default(),
            size: [64; 2],
            scene,
            palettes: &PaletteArena::new(0, 0),
            view_projection: vp,
            view: Some(Mat4::IDENTITY),
            eye: None,
            render_scale: 1.,
        },
        &Assets::default(),
        SceneOverlays {
            vfx: vfx.map(|fx| fx as &mut dyn amper_render::PassContributor),
            ui: None,
        },
    )?;
    let buffer = gpu.device.create_buffer(&BufferDescriptor {
        label: None,
        size: 4,
        usage: BufferUsages::COPY_DST | BufferUsages::MAP_READ,
        mapped_at_creation: false,
    });
    encoder.copy_texture_to_buffer(
        TexelCopyTextureInfo {
            origin: Origin3d { x: 32, y: 32, z: 0 },
            ..output.as_image_copy()
        },
        TexelCopyBufferInfo {
            buffer: &buffer,
            layout: Default::default(),
        },
        Extent3d {
            width: 1,
            height: 1,
            depth_or_array_layers: 1,
        },
    );
    gpu.queue.submit([encoder.finish()]);
    let slice = buffer.slice(..);
    slice.map_async(MapMode::Read, |r| r.unwrap());
    gpu.device.poll(PollType::wait_indefinitely())?;
    Ok(slice.get_mapped_range()?[0])
}

fn mist_particle() -> Result<Vfx, Error> {
    let mut fx = Vfx::default();
    let mist = fx.define_recipe(
        "mist",
        RecipeDesc::ambient(VolumeParticles {
            style: ParticleStyle {
                color: Some([0.4; 4]),
                ..Default::default()
            },
            half_extents: Vec3::ZERO,
            count: 1,
            size: [1.; 2],
            ..Default::default()
        }),
    )?;
    fx.spawn(
        mist,
        Anchor::Point(Vec3::NEG_Z * 0.25),
        &SpawnParams::default(),
    );
    let mut timelines = Timelines::new(0);
    timelines.begin(Default::default());
    fx.update(Default::default(), &timelines, &Empty);
    Ok(fx)
}

#[test]
fn soft_intersections_and_reprojected_light_removal() -> Result<(), Error> {
    let mut desc = InstanceDescriptor::new_without_display_handle_from_env();
    desc.backends = Backends::VULKAN;
    let instance = Instance::new(desc);
    let adapter = pollster::block_on(instance.request_adapter(&RequestAdapterOptions {
        force_fallback_adapter: true,
        ..Default::default()
    }))?;
    let (device, queue) = pollster::block_on(adapter.request_device(&Default::default()))?;
    let gpu = GpuCx::new(&device, &queue);
    let mut setup = RenderSetup::default();
    setup.set_clear_color([0., 0., 0., 1.]);
    let id = ModelId(1);
    setup.register_model(id, primitives::cuboid());
    setup.set_material_module(id, primitives::unlit_material([0.; 3]));
    let mut scene = Scene::default();
    // Nearest face at z=-0.5, particle at -0.25.
    scene.mesh(
        id,
        Affine3A::from_translation(Vec3::new(0., -0.5, -1.)),
        &Look {
            color: [0.; 3],
            ..Default::default()
        },
    );
    let mut fx = mist_particle()?;
    fx.submit_scene(&mut scene);
    for preset in [Preset::Medium, Preset::High] {
        let mut renderer = Renderer::new(&gpu, TextureFormat::Rgba8Unorm, preset, &setup)?;
        fx.set_particle_settings(ParticleSettings::default());
        let full = red(&gpu, &mut renderer, &scene, Some(&mut fx), 0.)?;
        fx.set_particle_settings(ParticleSettings {
            soft_distance: 0.5,
            ..Default::default()
        });
        let half = red(&gpu, &mut renderer, &scene, Some(&mut fx), 0.)?;
        assert!(
            full > 20 && full.abs_diff(half.saturating_mul(2)) < 5,
            "{preset:?}: {full} {half}"
        );
    }

    setup.fog = Some(FogSettings {
        distance: 1.,
        density: 1.,
        height_falloff: 0.,
        ambient: Vec3::ZERO,
        shafts: 0.,
        ..Default::default()
    });
    let mut renderer = Renderer::new(&gpu, TextureFormat::Rgba8Unorm, Preset::High, &setup)?;
    let mut lit = Scene::default();
    lit.light(PointLight {
        position: Vec3::NEG_Z * 0.5,
        color: [1.; 3],
        intensity: 1.,
        radius: 5.,
    });
    let bright = red(&gpu, &mut renderer, &lit, None, 0.)?;
    let dark = red(&gpu, &mut renderer, &Scene::default(), None, 0.04)?;
    assert!(bright > 100 && dark < 3, "light off: {bright} -> {dark}");
    // An overhead blocker moves into the sun path without covering the
    // centre pixel. Constant density must not preserve the old illumination.
    setup.set_material_module(id, primitives::lit_material_shadowed([0.; 3]));
    // Only the fourth tile covers the camera ray. Enable surface PCSS so
    // the volume must still sample real depth with a nonzero penumbra scale.
    let settings = amper_render::ShadowSettings {
        count: 4,
        sun_radius: 0.055,
        strength: 1.,
        ..amper_render::ShadowSettings::for_preset(Preset::High)
    };
    setup.set_shadow_settings(Preset::High, settings);
    let tile = |center: Vec3| {
        amper_render::ShadowFrame::fit_box(
            center - Vec3::splat(2.),
            center + Vec3::splat(2.),
            Vec3::Y,
            settings,
        )
        .cascades[0]
    };
    let mut shadows = amper_render::ShadowFrame {
        cascades: [tile(Vec3::X * 10.); 4],
    };
    shadows.cascades[3] = tile(Vec3::ZERO);
    setup.frame_inputs.shadows = Some(shadows);
    setup.fog.as_mut().unwrap().shafts = 12.;
    let mut renderer = Renderer::new(&gpu, TextureFormat::Rgba8Unorm, Preset::High, &setup)?;
    let open = red(&gpu, &mut renderer, &Scene::default(), None, 0.)?;
    let mut blocked = Scene::default();
    blocked.mesh(
        id,
        Affine3A::from_translation(Vec3::new(0., 0.4, -0.5))
            * Affine3A::from_scale(Vec3::new(1.5, 0.2, 1.5)),
        &Look::default(),
    );
    let shade = red(&gpu, &mut renderer, &blocked, None, 0.)?;
    assert!(open > 70 && shade < 5, "moving shadow: {open} -> {shade}");
    Ok(())
}

#[test]
fn regression_particle_spot() -> Result<(), Error> {
    let mut desc = InstanceDescriptor::new_without_display_handle_from_env();
    desc.backends = Backends::VULKAN;
    let instance = Instance::new(desc);
    let adapter = pollster::block_on(instance.request_adapter(&RequestAdapterOptions {
        force_fallback_adapter: true,
        ..Default::default()
    }))?;
    let (device, queue) = pollster::block_on(adapter.request_device(&Default::default()))?;
    let gpu = GpuCx::new(&device, &queue);
    let mut setup = RenderSetup::default();
    setup.set_clear_color([0., 0., 0., 1.]);
    let mut fx = mist_particle()?;

    fx.set_particle_settings(ParticleSettings {
        lit: true,
        ..Default::default()
    });
    let mut renderer = Renderer::new(&gpu, TextureFormat::Rgba8Unorm, Preset::Medium, &setup)?;
    let mut sample = |direction, penumbra| -> Result<u8, Error> {
        let mut scene = Scene::default();
        scene.spot_light_with_penumbra(
            PointLight {
                position: Vec3::ZERO,
                color: [1.; 3],
                intensity: 4.,
                radius: 2.,
            },
            direction,
            0.5,
            penumbra,
            None,
        );
        fx.submit_scene(&mut scene);
        red(&gpu, &mut renderer, &scene, Some(&mut fx), 0.)
    };
    let inside = sample(Vec3::NEG_Z, 0.)?;
    let outside = sample(Vec3::Z, 0.)?;
    let edge = sample(Vec3::new(0.4, 0., -1.), 0.5)?;
    assert!(
        inside > edge && edge > outside && inside > outside.saturating_add(20),
        "{inside} {edge} {outside}"
    );
    Ok(())
}
