#![allow(
    clippy::disallowed_methods,
    reason = "The desktop host schedules fixed ticks from wall time"
)]
use super::{Keys, Level};
use amper_2d::Renderer2D;
use std::{
    sync::Arc,
    time::{Duration, Instant},
};
use wgpu::{
    util::{DeviceExt, TextureDataOrder},
    *,
};
use winit::{
    application::ApplicationHandler,
    event::WindowEvent,
    event_loop::{ActiveEventLoop, EventLoop},
    keyboard::{KeyCode::*, PhysicalKey},
    window::{Window, WindowId},
};

struct Gpu {
    d: Device,
    q: Queue,
    r: Renderer2D,
}
impl Gpu {
    fn new(adapter: &Adapter, surface: Option<&Surface<'_>>) -> Self {
        let (d, q) =
            pollster::block_on(adapter.request_device(&DeviceDescriptor::default())).unwrap();
        let format = surface.map_or(TextureFormat::Rgba8UnormSrgb, |s| {
            s.get_capabilities(adapter).formats[0]
        });
        // Three 8 by 8 tiles share the same diffuse atlas.
        let art = [
            "WWWWWWWW ..WWWW.. ...YY...",
            "WWWWWWWW .WWWWWW. ..YWWY..",
            "BBBBBBBB .WWKKKKW .YWWWWY.",
            "BDBBBBDB .WWKWKWK YWWWWYYY",
            "BBBBBBBB .WWKKKKW YWWYYYYY",
            "BBBDDBBB .PPPPPP. .YYYYYY.",
            "BBBBBBBB ..WWWW.. ..YYYY..",
            "DDDDDDDD .WW..WW. ...YY...",
        ];
        let bytes: Vec<u8> = art
            .iter()
            .flat_map(|s| s.bytes())
            .filter(|&c| c != b' ')
            .flat_map(|c| match c {
                b'W' => [255, 255, 240, 255],
                b'K' => [20, 26, 55, 255],
                b'P' => [255, 85, 100, 255],
                b'B' => [132, 147, 188, 255],
                b'D' => [78, 89, 138, 255],
                b'Y' => [255, 192, 32, 255],
                _ => [0; 4],
            })
            .collect();
        let atlas = d
            .create_texture_with_data(
                &q,
                &TextureDescriptor {
                    label: Some("Lantern Run"),
                    size: Extent3d {
                        width: 24,
                        height: 8,
                        depth_or_array_layers: 1,
                    },
                    mip_level_count: 1,
                    sample_count: 1,
                    dimension: TextureDimension::D2,
                    format: TextureFormat::Rgba8UnormSrgb,
                    usage: TextureUsages::TEXTURE_BINDING,
                    view_formats: &[],
                },
                TextureDataOrder::LayerMajor,
                &bytes,
            )
            .create_view(&Default::default());
        let r = Renderer2D::new(&d, format, &atlas, &atlas);
        Self { d, q, r }
    }
    fn draw(&mut self, level: &Level, texture: &Texture) -> CommandEncoder {
        let mut encoder = self.d.create_command_encoder(&Default::default());
        self.r.draw(
            &self.d,
            &self.q,
            &mut encoder,
            &texture.create_view(&Default::default()),
            LoadOp::Clear(Color {
                r: 0.014,
                g: 0.025,
                b: 0.075,
                a: 1.,
            }),
            &mut level.draw(),
        );
        encoder
    }
    fn capture(&mut self, path: &str) {
        let size = Extent3d {
            width: 640,
            height: 360,
            depth_or_array_layers: 1,
        };
        let output = self.d.create_texture(&TextureDescriptor {
            label: None,
            size,
            mip_level_count: 1,
            sample_count: 1,
            dimension: TextureDimension::D2,
            format: TextureFormat::Rgba8UnormSrgb,
            usage: TextureUsages::RENDER_ATTACHMENT | TextureUsages::COPY_SRC,
            view_formats: &[],
        });
        let mut level = Level::new();
        for _ in 0..20 {
            level.tick(&mut Keys::default());
        }
        let mut encoder = self.draw(&level, &output);
        let buf = self.d.create_buffer(&BufferDescriptor {
            label: None,
            size: 640 * 360 * 4,
            usage: BufferUsages::COPY_DST | BufferUsages::MAP_READ,
            mapped_at_creation: false,
        });
        encoder.copy_texture_to_buffer(
            output.as_image_copy(),
            TexelCopyBufferInfo {
                buffer: &buf,
                layout: TexelCopyBufferLayout {
                    bytes_per_row: Some(640 * 4),
                    ..Default::default()
                },
            },
            size,
        );
        let id = self.q.submit([encoder.finish()]);
        buf.slice(..).map_async(MapMode::Read, |r| r.unwrap());
        self.d
            .poll(PollType::Wait {
                submission_index: Some(id),
                timeout: Some(Duration::from_secs(15)),
            })
            .unwrap();
        let mut png = png::Encoder::new(std::fs::File::create(path).unwrap(), 640, 360);
        png.set_color(png::ColorType::Rgba);
        png.write_header()
            .unwrap()
            .write_image_data(&buf.slice(..).get_mapped_range().unwrap())
            .unwrap();
    }
}
struct Display {
    window: Arc<Window>,
    gpu: Gpu,
    surface: Surface<'static>,
    config: SurfaceConfiguration,
}
struct App {
    display: Option<Display>,
    level: Level,
    keys: Keys,
    next: Instant,
}
impl ApplicationHandler for App {
    fn resumed(&mut self, event_loop: &ActiveEventLoop) {
        let window = Arc::new(
            event_loop
                .create_window(
                    Window::default_attributes()
                        .with_title(
                            "Lantern Run   |   Arrows move   Space jump   Down drop   R restart",
                        )
                        .with_inner_size(winit::dpi::LogicalSize::new(960, 540)),
                )
                .unwrap(),
        );
        let selected = pollster::block_on(amper_render::instance::create(
            InstanceDescriptor::new_without_display_handle_from_env,
            async |instance| {
                let surface = instance.create_surface(window.clone())?;
                let adapter = instance
                    .request_adapter(&RequestAdapterOptions {
                        compatible_surface: Some(&surface),
                        ..Default::default()
                    })
                    .await?;
                Ok::<_, Box<dyn std::error::Error>>((adapter, surface))
            },
        ))
        .unwrap();
        let surface = selected.target;
        let adapter = selected.adapter;
        let gpu = Gpu::new(&adapter, Some(&surface));
        let size = window.inner_size();
        let config = surface
            .get_default_config(&adapter, size.width.max(1), size.height.max(1))
            .unwrap();
        surface.configure(&gpu.d, &config);
        window.request_redraw();
        self.display = Some(Display {
            window,
            gpu,
            surface,
            config,
        });
        self.next = Instant::now();
    }
    fn window_event(&mut self, event_loop: &ActiveEventLoop, _: WindowId, event: WindowEvent) {
        let Some(d) = &mut self.display else { return };
        match event {
            WindowEvent::CloseRequested => event_loop.exit(),
            WindowEvent::Focused(false) => self.keys = Keys::default(),
            WindowEvent::KeyboardInput { event, .. } if !event.repeat => {
                let held = event.state.is_pressed();
                if let PhysicalKey::Code(key) = event.physical_key {
                    match key {
                        ArrowLeft => self.keys.left = held,
                        ArrowRight => self.keys.right = held,
                        ArrowDown => self.keys.down = held,
                        Space if held => self.keys.jump = true,
                        KeyR if held => self.level = Level::new(),
                        Escape => event_loop.exit(),
                        _ => {}
                    }
                }
            }
            WindowEvent::Resized(size) => {
                d.config.width = size.width.max(1);
                d.config.height = size.height.max(1);
                d.surface.configure(&d.gpu.d, &d.config);
            }
            WindowEvent::RedrawRequested => {
                let now = Instant::now();
                self.next = self.next.max(now - Duration::from_millis(100));
                while self.next <= now {
                    self.level.tick(&mut self.keys);
                    self.next += Duration::from_secs_f64(1. / 60.);
                }
                d.window.request_redraw();
                match d.surface.get_current_texture() {
                    CurrentSurfaceTexture::Success(frame)
                    | CurrentSurfaceTexture::Suboptimal(frame) => {
                        let encoder = d.gpu.draw(&self.level, &frame.texture);
                        d.gpu.q.submit([encoder.finish()]);
                        d.gpu.q.present(frame);
                    }
                    CurrentSurfaceTexture::Lost | CurrentSurfaceTexture::Outdated => {
                        d.surface.configure(&d.gpu.d, &d.config)
                    }
                    _ => {}
                }
            }
            _ => {}
        }
    }
}

pub fn run() {
    if let Some(path) = std::env::args().nth(1) {
        let selected = amper_render::instance::offscreen().unwrap();
        Gpu::new(&selected.adapter, None).capture(&path);
        return;
    }
    EventLoop::new()
        .unwrap()
        .run_app(&mut App {
            display: None,
            level: Level::new(),
            keys: Keys::default(),
            next: Instant::now(),
        })
        .unwrap();
}
