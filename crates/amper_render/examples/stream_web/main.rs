#[cfg(target_arch = "wasm32")]
#[path = "../graphics/mod.rs"]
mod graphics;
#[cfg(target_arch = "wasm32")]
use graphics::amper_graphics;

#[cfg(not(target_arch = "wasm32"))]
#[allow(clippy::disallowed_methods)] // Offline scenery generation runs outside simulation.
fn main() -> std::io::Result<()> {
    let path = std::env::args().nth(1).expect("supply output directory");
    let height = |x: usize, z: usize| {
        let (x, z) = (x as f32, z as f32);
        15. * (x * 0.14 + 1.4 * (z * 0.08).sin()).sin()
            + 10. * (z * 0.17).cos()
            + 4. * (x * 0.4 + z * 0.32).sin()
            + 1.5 * (z * 0.72 - x * 0.64).cos()
    };
    amper_assets::terrain::stream::generate_painted(
        std::path::Path::new(&path),
        [64, 64],
        2.,
        height,
        |_, _| false,
        |x, z| {
            let h = height(x, z);
            let grass = [145., 164., 103.];
            let rock = [198., 186., 163.];
            let t = ((h - 4.) / 10.).clamp(0., 1.);
            let seed = ((x as u32) << 16) | z as u32;
            let bits = seed.wrapping_mul(0x9e3779b9);
            let bits = (bits ^ (bits >> 16)).wrapping_mul(0x85ebca6b);
            let noise = (bits >> 28) as f32 - 7.5;
            let [r, g, b] = [0, 1, 2].map(|i| (grass[i] * (1. - t) + rock[i] * t + noise) as u8);
            Some([r, g, b, 255])
        },
    )
}
#[cfg(target_arch = "wasm32")]
#[wasm_bindgen::prelude::wasm_bindgen(inline_js = "
export function frame() { return new Promise(resolve => requestAnimationFrame(now => {
    if(window.lastFrame !== undefined) window.intervals.push(now-window.lastFrame);
    window.lastFrame=now;
    resolve();
})); }
export function begin() {window.intervals=[];window.lastFrame=undefined;}
export function next_step() {
    return new Promise(resolve => document.querySelector('canvas').addEventListener('click', () => resolve(), {once:true}));
}
")]
extern "C" {
    fn begin();
    async fn frame();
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
    use amper_assets::terrain::stream::{PAGE_BYTES, Stream};
    use amper_render::terrain::stream::LandscapeStream;
    use wasm_bindgen::JsCast;
    const SIDE: u32 = 768;
    let gl = cfg!(feature = "webgl2");

    use amper_assets::Assets;
    use amper_client_core::PaletteArena;
    use amper_render::{
        FrameGpu, GpuCx, Preset, RenderSetup, Renderer, Scene, SceneOverlays, wgpu::*,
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
    let mut land = Stream::fetch("./world", 49 * PAGE_BYTES, 0.7)
        .await
        .inspect_err(|_| amper_graphics("world-failed"))?;
    let mut assets = Assets::default();
    let mut world = LandscapeStream::default();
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
        }
        begin();
        let status = window
            .document()
            .unwrap()
            .get_element_by_id("status")
            .unwrap();
        status.set_text_content(Some("Streaming terrain…"));
        let target = 256. + step as f32 * 448.;
        let mut times = Vec::new();
        let mut misses = 0;
        let mut done = false;
        let mut mesh_times = Vec::new();
        // Leave time for a request to expire and a reconnect to succeed.
        let leg = web_time::Instant::now();
        for i in 1..=14_400 {
            if leg.elapsed().as_secs() >= 60 {
                break;
            }
            frame().await;
            let start = web_time::Instant::now();
            let x = if step == 0 {
                target
            } else {
                (target - 448. + i as f32 * 8.).min(target)
            };
            let eye = Vec3::new(x, 119., 2150.);
            let view = rh::view::look_at_mat4(eye, Vec3::new(x, 0., 2048.), Vec3::Y);
            let projection = rh::proj::directx::perspective(0.82, 1., 0.2, 500.);
            scene.clear();
            let loaded = land.update([x, 2048.], 3).unwrap_or_else(|error| {
                web_sys::console::warn_1(&error.to_string().into());
                false
            });
            let mesh_start = web_time::Instant::now();
            world.draw(&mut assets, &mut scene, &land, eye, setup.preset, gl)?;
            let pages = if gl { 1 } else { 3 };
            assert!(
                world.published_bytes()
                    <= pages * amper_render::terrain::stream::LandscapeStream::MAX_PAGE_BYTES
            );
            mesh_times.push(mesh_start.elapsed().as_secs_f64() * 1000.);
            if step > 0
                && (land.height_at(x, 2048.).is_none()
                    || ![-48., 0., 48.].into_iter().all(|dx| {
                        (31..=32).all(|z| world.has_mesh([((x + dx) / 64.) as usize, z]))
                    }))
            {
                misses += 1;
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
                &assets,
                SceneOverlays::default(),
            )?;

            queue.submit([encoder.finish()]);
            queue.present(image);
            if first_frame {
                first_frame = false;
                amper_graphics(&format!("{:?}", renderer.preset()));
            }
            times.push(start.elapsed().as_secs_f64() * 1000.);
            if x == target && loaded && world.ready(&land) {
                done = true;
                mesh_times.sort_by(f64::total_cmp);
                status.set_text_content(Some(&format!(
                    "{:?} · {x} m · {}",
                    adapter.get_info().backend,
                    if step == 8 {
                        "Finished"
                    } else {
                        "Click to travel east"
                    }
                )));
                times.sort_by(f64::total_cmp);
                web_sys::console::log_1(&format!("Presented {:?}, step {step}, {} chunks, {} reserved, {} GPU payload, {} frames, CPU p95 {:.2} ms, mesh p95 {:.2} ms, misses {misses}",adapter.get_info().backend,scene.instance_count(),land.reserved_bytes(),world.gpu_bytes(),times.len(),times[times.len()*95/100],mesh_times[mesh_times.len()*95/100]).into());
                break;
            }
        }
        if !done {
            amper_graphics("world-failed");
            return Err("stream timeout".into());
        }
    }
    Ok(())
}
