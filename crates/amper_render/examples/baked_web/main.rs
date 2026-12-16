#[cfg(not(target_arch = "wasm32"))]
fn main() {
    println!("Build for wasm32-unknown-unknown");
}
#[cfg(target_arch = "wasm32")]
#[path = "../../tests/baked/mod.rs"]
mod baked;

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
        web_sys::console::error_1(&info.to_string().into())
    }));
    wasm_bindgen_futures::spawn_local(async {
        draw().await.unwrap();
    });
}
#[cfg(target_arch = "wasm32")]
async fn draw() -> Result<(), amper_client_core::Error> {
    use wasm_bindgen::JsCast;
    const SIDE: u32 = 128;
    use amper_assets::Assets;
    use amper_client_core::PaletteArena;
    use amper_render::{FrameGpu, GpuCx, Preset, Renderer, SceneOverlays, wgpu::*};
    use glam::{Vec3, camera::rh};
    let window = web_sys::window().unwrap();
    let gl = cfg!(feature = "webgl2");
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
    let mut config = surface.get_default_config(&adapter, SIDE, SIDE).unwrap();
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
    let preset = match window.location().hash().unwrap_or_default().as_str() {
        "#Mobile" => Preset::Mobile,
        "#Medium" => Preset::Medium,
        _ => Preset::High,
    };
    for metal in [0, 1] {
        let (setup, zero, lit) = baked::setup(preset, metal)?;
        let mut renderer = Renderer::new(&gpu, config.format, preset, &setup)?;
        for step in 0..4 {
            if metal != 0 || step != 0 {
                next_step().await;
            }
            let mut scene = baked::scene(if step < 2 { -16 } else { 16 });
            scene.baked_gi = Some(if step % 2 == 0 {
                zero.clone()
            } else {
                lit.clone()
            });
            let eye = Vec3::Y * 10.;
            let view = rh::view::look_at_mat4(eye, Vec3::ZERO, Vec3::NEG_Z);
            let projection = rh::proj::directx::orthographic(-1., 1., -1., 1., 1., 12.);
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
            web_sys::console::log_1(
                &format!("Presented {:?} {metal} {step}", adapter.get_info().backend).into(),
            );
        }
    }
    Ok(())
}
