#[cfg(target_arch = "wasm32")]
#[path = "../graphics/mod.rs"]
mod graphics;
#[cfg(target_arch = "wasm32")]
use graphics::amper_graphics;

#[cfg(not(target_arch = "wasm32"))]
fn main() {
    println!("Build for wasm32-unknown-unknown");
}
#[cfg(target_arch = "wasm32")]
mod field;

#[cfg(target_arch = "wasm32")]
#[wasm_bindgen::prelude::wasm_bindgen(inline_js = "
export function next_step() {
    return new Promise(resolve => document.querySelector('canvas').addEventListener('click', () => resolve(), {once:true}));
}
")]
extern "C" {
    async fn next_step();
}
#[cfg(target_arch = "wasm32")]
fn main() {
    std::panic::set_hook(Box::new(|info| {
        amper_graphics("render-failed");
        web_sys::console::error_1(&info.to_string().into())
    }));
    wasm_bindgen_futures::spawn_local(async {
        if let Err(error) = draw().await {
            web_sys::console::error_1(&error.to_string().into());
            amper_graphics("render-failed");
        }
    });
}
#[cfg(target_arch = "wasm32")]
async fn draw() -> Result<(), amper_client_core::Error> {
    use amper_render::Decal;
    use field::field;
    use wasm_bindgen::JsCast;
    const SIDE: u32 = 768;
    let gl = cfg!(feature = "webgl2");
    let shading = Shading::Stylized;
    use amper_assets::Assets;
    use amper_client_core::PaletteArena;
    use amper_render::{
        FrameGpu, GpuCx, ModelId, Preset, RenderSetup, Renderer, Scene, SceneOverlays,
        terrain::{Landscape, Shading},
        wgpu::*,
    };
    use glam::{Vec3, camera::rh};

    let mut setup = RenderSetup::default();
    let window = web_sys::window().unwrap();
    setup.preset = match window.location().hash().unwrap_or_default().as_str() {
        "#low" => Preset::Mobile,
        "#medium" => Preset::Medium,
        _ => Preset::High,
    };
    setup.set_lighting(
        &amper_render::Lighting {
            sun_color: [1., 0.91, 0.78],
            sun_intensity: 1.25,
            ambient: [0.24, 0.32, 0.43],
            ..Default::default()
        }
        .sun_toward(Vec3::new(-1., 0.85, 0.3)),
    );
    setup.set_clear_color([0.59, 0.78, 0.91, 1.]);
    let terrain = field(true)?;
    let world = Landscape::register(&mut setup, &terrain, ModelId(100), shading, gl);

    let layer = setup.decal_layer(
        "boots",
        amper_assets::TextureUsage::Color,
        include_bytes!("../../../../examples/assets/decals/boots.png"),
    )?;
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
    amper_graphics("requesting-device");
    let adapter = instance
        .request_adapter(&RequestAdapterOptions {
            compatible_surface: Some(&surface),
            ..Default::default()
        })
        .await
        .inspect_err(|_| {
            amper_graphics("adapter-failed");
        })?;
    let mut config = surface
        .get_default_config(&adapter, SIDE, SIDE)
        .ok_or("no compatible canvas configuration")?;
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
        .await
        .inspect_err(|_| {
            amper_graphics("device-failed");
        })?;
    amper_graphics("device-ready");
    if !gl {
        device.set_device_lost_callback(|_, _| amper_graphics("device-lost"));
    }
    surface.configure(&device, &config);
    let gpu = GpuCx::new(&device, &queue);
    let mut renderer = Renderer::new(&gpu, config.format, setup.preset, &setup)?;
    let mut first_frame = true;
    let mut scene = Scene::default();
    for step in 0..=8 {
        if step != 0 {
            next_step().await;
            scene.clear();
        }
        let eye = Vec3::new(117., 71., 201. + step as f32 * 5.);
        let view = rh::view::look_at_mat4(eye, Vec3::new(94., 24., 108.), Vec3::Y);
        let projection = rh::proj::directx::perspective(0.91, 1., 0.2, 400.);
        let lod = world.draw_with_lod_counts(&mut scene, projection * view, eye);

        for (x, z) in [
            (80., 162.),
            (82., 151.),
            (89., 140.),
            (99., 129.),
            (107., 118.),
            (110., 107.),
        ] {
            scene.decal(Decal {
                center: Vec3::new(x, 12., z),
                rotation: glam::Quat::from_rotation_y(-0.42)
                    * glam::Quat::from_rotation_x(-std::f32::consts::FRAC_PI_2),
                half_size: Vec3::new(5., 5., 30.),
                albedo_map: layer,
                ..Default::default()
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
                size: [SIDE; 2],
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
        if first_frame {
            first_frame = false;
            amper_graphics(&format!("{:?}", renderer.preset()));
        }
        web_sys::console::log_1(
            &format!(
                "Presented {:?}, step {step}, LOD {lod:?}, {} chunks, {} terrain bytes",
                adapter.get_info().backend,
                scene.instance_count(),
                world.gpu_bytes
            )
            .into(),
        );
    }
    Ok(())
}
