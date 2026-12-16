#[cfg(not(target_arch = "wasm32"))]
fn main() {
    println!("Build for wasm32-unknown-unknown");
}

#[cfg(target_arch = "wasm32")]
#[wasm_bindgen::prelude::wasm_bindgen(
    inline_js = "export function probes(){return window.probes || '';}"
)]
extern "C" {
    fn probes() -> String;
}
#[cfg(target_arch = "wasm32")]
fn main() {
    std::panic::set_hook(Box::new(|info| {
        web_sys::console::error_1(&info.to_string().into())
    }));
    wasm_bindgen_futures::spawn_local(async {
        draw().await.unwrap();
    });
}
#[cfg(target_arch = "wasm32")]
async fn draw() -> Result<(), amper_client_core::Error> {
    use amper_assets::Assets;
    use amper_client_core::PaletteArena;
    use amper_render::{
        FrameGpu, GpuCx, Look, ModelId, Preset, RenderSetup, Renderer, Scene, SceneOverlays,
        primitives, wgpu::*,
    };
    use glam::{Affine3A, Quat, Vec3, camera::rh};
    use wasm_bindgen::JsCast;
    const WIDTH: u32 = 1280;
    const HEIGHT: u32 = 720;
    let gl = cfg!(feature = "webgl2");
    let window = web_sys::window().unwrap();
    let mut setup = RenderSetup::default();
    setup.preset = Preset::Mobile;
    setup.set_lighting(&amper_render::Lighting {
        sun_intensity: 0.,
        ambient: [0.; 3],
        ..Default::default()
    });
    let model = ModelId(100);
    setup.register_model(model, primitives::cuboid());
    setup.set_material_module(model, primitives::lit_material_with(Default::default()));
    let canvas = window
        .document()
        .unwrap()
        .get_element_by_id("scene")
        .unwrap()
        .dyn_into::<web_sys::HtmlCanvasElement>()
        .unwrap();
    let mut desc = InstanceDescriptor::new_without_display_handle_from_env();
    desc.backends = if gl {
        Backends::GL
    } else {
        Backends::BROWSER_WEBGPU
    };
    let instance = Instance::new(desc);
    let surface = instance.create_surface(SurfaceTarget::Canvas(canvas))?;
    let adapter = instance
        .request_adapter(&RequestAdapterOptions {
            compatible_surface: Some(&surface),
            ..Default::default()
        })
        .await?;
    let mut config = surface.get_default_config(&adapter, WIDTH, HEIGHT).unwrap();
    config.format = surface
        .get_capabilities(&adapter)
        .formats
        .into_iter()
        .find(|f| !f.is_srgb())
        .unwrap_or(config.format);
    let (device, queue) = adapter
        .request_device(&DeviceDescriptor {
            required_limits: if gl {
                Limits::downlevel_webgl2_defaults()
            } else {
                Limits::default()
            },
            ..Default::default()
        })
        .await?;
    surface.configure(&device, &config);
    let gpu = GpuCx::new(&device, &queue);
    let mut renderer = Renderer::new(&gpu, config.format, setup.preset, &setup)?;
    let mut scene = Scene::default();

    let json = probes();
    if !json.is_empty() {
        scene.gi_bake = Some(amper_render::gi::Bake::from_json(&json)?.into());
    }
    let eye = Vec3::new(0.1, 0., 4.);
    let view = rh::view::look_at_mat4(eye, Vec3::ZERO, Vec3::Y);
    let projection = rh::proj::directx::perspective(0.96, 1280. / 720., 0.1, 30.);
    let mut wall = |center: Vec3, half: Vec3, color: Vec3| {
        scene.mesh(
            model,
            Affine3A::from_scale_rotation_translation(
                2. * half,
                Quat::IDENTITY,
                center - Vec3::Y * half.y,
            ),
            &Look {
                color: color.to_array(),
                ..Default::default()
            },
        );
    };
    wall(-Vec3::X * 2.1, Vec3::new(0.1, 2., 2.), Vec3::X);
    wall(Vec3::X * 2.1, Vec3::new(0.1, 2., 2.), Vec3::Y);
    for y in [-2.1, 2.1] {
        wall(Vec3::Y * y, Vec3::new(2., 0.1, 2.), Vec3::splat(0.78));
    }
    wall(-Vec3::Z * 2.1, Vec3::new(2., 2., 0.1), Vec3::splat(0.78));
    for i in 0..19 {
        wall(
            Vec3::new(-1.8 + i as f32 * 0.2, -1.92, -0.8),
            Vec3::splat(0.08),
            Vec3::splat(0.5),
        );
    }
    for i in 0..8 {
        scene.light(amper_render::PointLight {
            position: Vec3::new(-1.1, i as f32 * 0.1, 0.),
            color: [1.; 3],
            radius: 8.,
            intensity: 0.55,
        });
    }
    let image = match surface.get_current_texture() {
        CurrentSurfaceTexture::Success(t) | CurrentSurfaceTexture::Suboptimal(t) => t,
        _ => return Err("canvas unavailable".into()),
    };
    let mut encoder = gpu
        .device
        .create_command_encoder(&CommandEncoderDescriptor::default());
    renderer.encode(
        &gpu,
        &mut encoder,
        &image.texture.create_view(&TextureViewDescriptor::default()),
        &FrameGpu {
            time: Default::default(),
            size: [WIDTH, HEIGHT],
            scene: &scene,
            palettes: &PaletteArena::new(0, 0),
            view_projection: projection * view,
            view: Some(view),
            eye: Some(eye),
            render_scale: 1.0,
        },
        &Assets::default(),
        SceneOverlays::default(),
    )?;

    queue.submit([encoder.finish()]);
    queue.present(image);

    web_sys::console::log_1(&format!("Presented {:?}", adapter.get_info().backend).into());
    Ok(())
}
