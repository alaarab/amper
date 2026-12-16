//! Draw a small pixel-art landscape to canvas.png without a window.
use amper_2d::*;
#[cfg(not(target_arch = "wasm32"))]
use std::time::Duration;
use wgpu::util::{DeviceExt, TextureDataOrder};
fn at(x: f32, y: f32) -> Affine2 {
    Affine2::from_translation(Vec2::new(x, y))
}
fn landscape() -> Canvas {
    let mut c = Canvas::new(Vec2::new(320., 180.));
    c.camera.pixel_snap = true;
    c.ambient = [0.52, 0.56, 0.75];
    let mut p = c.layer(CanvasLayer {
        fixed: true,
        ..Default::default()
    });
    for (base, h, col) in [
        (110., 70., [0.16, 0.26, 0.55, 1.]),
        (130., 46., [0.08, 0.15, 0.36, 1.]),
    ] {
        for i in 0..8 {
            let x = i as f32 * 52. - 24.;
            p.polygon(
                at(x, base),
                &[
                    Vec2::ZERO,
                    Vec2::new(44., -h + (i % 3) as f32 * 11.),
                    Vec2::new(88., 0.),
                ],
                col,
            );
        }
        p.line(at(0., base + 50.), Vec2::ZERO, Vec2::X * 320., 100., col);
    }
    for y in (132..180).step_by(6) {
        p.line(
            at(0., y as f32),
            Vec2::ZERO,
            Vec2::X * 320.,
            1.,
            [0.15, 0.36, 0.57, 1.],
        )
    }
    p.light(Light2D {
        position: Vec2::new(200., 76.),
        radius: 114.,
        height: 100.,
        rgb: [1.5, 0.88, 0.25],
    });
    let mut moon = Sprite2D::new(Vec2::new(3., 0.), Vec2::splat(8.));
    moon.size = Vec2::splat(40.);
    p.sprite(at(200., 54.), moon);
    for (x, y, w) in [(44., 134., 108.), (158., 121., 72.), (288., 140., 116.)] {
        let mut tile = Sprite2D::new(Vec2::ZERO, Vec2::splat(3.));
        tile.size = Vec2::new(w, 22.);
        p.nine_patch(at(x, y), tile, [1.; 4]);
    }
    p.burst(
        at(158., 106.),
        &Particles {
            count: [36; 2],
            speed: [10., 68.],
            life: [2.; 2],
            size: [3., 1.],
            ..Default::default()
        },
        4,
        0.6,
        Sprite2D::new(Vec2::ONE, Vec2::ONE),
    );
    c
}
#[cfg(not(target_arch = "wasm32"))]
fn main() {
    let mut c = landscape();
    let mut gpu = Capture::new();
    let pixels = gpu.render(&mut c);
    let path = std::env::args()
        .nth(1)
        .unwrap_or_else(|| "canvas.png".into());
    let mut png = png::Encoder::new(std::fs::File::create(path).unwrap(), 320, 180);
    png.set_color(png::ColorType::Rgba);
    png.write_header()
        .unwrap()
        .write_image_data(&pixels)
        .unwrap();
}
struct Capture {
    d: wgpu::Device,
    q: wgpu::Queue,
    r: Renderer2D,
}
impl Capture {
    #[cfg(not(target_arch = "wasm32"))]
    fn new() -> Self {
        Self::request(false)
    }
    #[cfg(not(target_arch = "wasm32"))]
    fn request(full_resolution: bool) -> Self {
        use wgpu::*;
        let adapter = amper_render::instance::offscreen().unwrap().adapter;
        let (d, q) = pollster::block_on(adapter.request_device(&DeviceDescriptor {
            required_limits: if full_resolution {
                Limits::downlevel_defaults().using_resolution(adapter.limits())
            } else {
                Limits::downlevel_webgl2_defaults()
            },
            ..Default::default()
        }))
        .unwrap();
        Self::with_device(d, q, TextureFormat::Rgba8Unorm)
    }
    fn with_device(d: wgpu::Device, q: wgpu::Queue, target: wgpu::TextureFormat) -> Self {
        use wgpu::*;
        let format = TextureFormat::Rgba8Unorm;
        let texture = |normal: bool| {
            let mut bytes = vec![];
            for y in 0i32..8 {
                for x in 0i32..11 {
                    let pixel: [u8; 4] = if normal {
                        [255, 128, 128, 255]
                    } else if x < 3 {
                        if y == 0 {
                            [68, 232, 190, 255]
                        } else if y == 1 && x == 1 {
                            [255, 175, 72, 255]
                        } else {
                            [84, 47, 90, 255]
                        }
                    } else if (2 * x - 13).pow(2) + (2 * y - 7).pow(2) < 61 {
                        [255, 225, 140, 255]
                    } else {
                        [0; 4]
                    };
                    bytes.extend(pixel);
                }
            }
            d.create_texture_with_data(
                &q,
                &TextureDescriptor {
                    label: None,
                    size: Extent3d {
                        width: 11,
                        height: 8,
                        depth_or_array_layers: 1,
                    },
                    mip_level_count: 1,
                    sample_count: 1,
                    dimension: TextureDimension::D2,
                    format,
                    usage: TextureUsages::TEXTURE_BINDING,
                    view_formats: &[],
                },
                TextureDataOrder::LayerMajor,
                &bytes,
            )
            .create_view(&Default::default())
        };
        let r = Renderer2D::new(&d, target, &texture(false), &texture(true));
        Self { d, q, r }
    }
    #[cfg(not(target_arch = "wasm32"))]
    fn render(&mut self, c: &mut Canvas) -> Vec<u8> {
        use wgpu::*;
        let Self { d, q, r } = self;
        let size = Extent3d {
            width: c.viewport.x as u32,
            height: c.viewport.y as u32,
            depth_or_array_layers: 1,
        };
        let output = d.create_texture(&TextureDescriptor {
            label: None,
            size,
            mip_level_count: 1,
            sample_count: 1,
            dimension: TextureDimension::D2,
            format: TextureFormat::Rgba8Unorm,
            usage: TextureUsages::RENDER_ATTACHMENT | TextureUsages::COPY_SRC,
            view_formats: &[],
        });
        let mut encoder = d.create_command_encoder(&Default::default());
        let stats = r.draw(
            d,
            q,
            &mut encoder,
            &output.create_view(&Default::default()),
            LoadOp::Clear(wgpu::Color {
                r: 0.035,
                g: 0.045,
                b: 0.15,
                a: 1.,
            }),
            c,
        );
        assert!(stats.buffer_bytes <= 4 * 1024 * 1024 + 16384);
        #[cfg(test)]
        {
            // A second pass with different uniforms must not corrupt the first.
            let mut other = landscape();
            other.ambient = [0.; 3];
            let second = d.create_texture(&TextureDescriptor {
                label: None,
                size,
                mip_level_count: 1,
                sample_count: 1,
                dimension: TextureDimension::D2,
                format: TextureFormat::Rgba8Unorm,
                usage: TextureUsages::RENDER_ATTACHMENT,
                view_formats: &[],
            });
            r.draw(
                d,
                q,
                &mut encoder,
                &second.create_view(&Default::default()),
                LoadOp::Clear(Color::BLACK),
                &mut other,
            );
        }
        let stride = size.width * 4;
        let buf = d.create_buffer(&BufferDescriptor {
            label: None,
            size: (stride * size.height) as u64,
            usage: BufferUsages::COPY_DST | BufferUsages::MAP_READ,
            mapped_at_creation: false,
        });
        encoder.copy_texture_to_buffer(
            output.as_image_copy(),
            TexelCopyBufferInfo {
                buffer: &buf,
                layout: TexelCopyBufferLayout {
                    bytes_per_row: Some(stride),
                    ..Default::default()
                },
            },
            size,
        );
        let id = q.submit([encoder.finish()]);
        buf.slice(..).map_async(MapMode::Read, |r| r.unwrap());
        d.poll(PollType::Wait {
            submission_index: Some(id),
            timeout: Some(Duration::from_secs(15)),
        })
        .unwrap();
        buf.slice(..).get_mapped_range().unwrap().to_vec()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn image(c: &mut Canvas) -> impl Fn(usize, usize) -> [u8; 4] + use<> {
        let bytes = Capture::new().render(c);
        move |x, y| bytes[(64 * y + x) * 4..][..4].try_into().unwrap()
    }
    fn scene() -> Canvas {
        let mut c = Canvas::new(Vec2::splat(64.));
        c.camera.center = Vec2::splat(32.);
        c.camera.pixel_snap = true;
        c
    }
    const GREEN: [u8; 4] = [68, 232, 190, 255];
    const GOLD: [u8; 4] = [255, 175, 72, 255];
    fn dot() -> Sprite2D {
        let mut s = Sprite2D::new(Vec2::ONE, Vec2::ONE);
        s.size = Vec2::splat(8.);
        s
    }
    #[test]
    fn sheet_patch_and_snap() {
        let mut c = scene();
        let mut p = c.layer(Default::default());
        let anim = AnimatedSprite2D {
            sprite: Sprite2D {
                region: [Vec2::ZERO, Vec2::ONE],
                ..dot()
            },
            columns: 3,
            frames: 6,
            fps: 4.,
            looping: true,
        };
        p.sprite(at(10.4, 10.), anim.at(1.));
        p.sprite(at(20., 10.), anim.at(1.5));
        let mut s = Sprite2D::new(Vec2::ZERO, Vec2::splat(3.));
        s.size = Vec2::splat(24.);
        p.nine_patch(at(32., 32.), s, [1.; 4]);
        let px = image(&mut c);
        assert_eq!(px(6, 10), GOLD);
        assert_ne!(px(14, 10), GOLD);
        assert_eq!(px(20, 10), GREEN);
        assert_eq!(px(20, 20), GREEN);
        assert_eq!(px(21, 21), GOLD);
        assert_eq!(px(43, 43), [84, 47, 90, 255]);
    }
    #[test]
    fn concave_and_line() {
        let mut c = scene();
        let mut p = c.layer(Default::default());
        assert!(
            p.polygon(
                at(4., 4.),
                &[
                    [0., 0.],
                    [0., 24.],
                    [8., 24.],
                    [8., 8.],
                    [24., 8.],
                    [24., 0.]
                ]
                .map(Vec2::from),
                [1.; 4]
            )
        );
        p.line(at(0., 40.), Vec2::ZERO, Vec2::X * 60., 4., [1.; 4]);
        let px = image(&mut c);
        assert_eq!(px(8, 24), [255; 4]);
        assert_ne!(px(20, 20), [255; 4]);
        assert_eq!(px(14, 41), [255; 4]);
        assert_ne!(px(14, 42), [255; 4])
    }
    #[test]
    fn camera_parallax_and_sort() {
        let mut c = scene();
        c.camera.zoom = Vec2::splat(2.);
        c.camera.limits = Some([Vec2::ZERO, Vec2::splat(64.)]);
        c.camera.follow(Vec2::splat(100.), 1., c.viewport);
        assert_eq!(c.camera.center, Vec2::splat(48.));
        let green = Sprite2D {
            region: [Vec2::ZERO, Vec2::ONE],
            ..dot()
        };
        let mut p = c.layer(CanvasLayer {
            scroll: Vec2::splat(0.5),
            y_sort: true,
            ..Default::default()
        });
        p.sprite(at(24., 25.), dot());
        p.sprite(at(24., 24.), green);
        p.z = 2;
        p.sprite(at(38., 24.), green);
        p.z = 0;
        p.sprite(at(38., 25.), dot());
        c.layer(CanvasLayer {
            order: -1,
            ..Default::default()
        })
        .sprite(at(48., 48.), green);
        let px = image(&mut c);
        assert_eq!(px(32, 32), GOLD);
        assert_eq!(px(60, 32), GREEN);
    }
    #[test]
    fn burst_and_smoothing() {
        let mut c = scene();
        c.camera.smoothing = 1.;
        for (age, x, y) in [(1., 24, 22), (1.5, 20, 17)] {
            c.clear();
            c.camera
                .follow(Vec2::new(48., 32.), std::f32::consts::LN_2, c.viewport);
            c.layer(Default::default()).burst(
                at(32., 32.),
                &Particles {
                    count: [1; 2],
                    speed: [10.; 2],
                    cone: 0.,
                    size: [4.; 2],
                    life: [2.; 2],
                    gravity: 0.,
                    drag: 0.,
                    ..Default::default()
                },
                0,
                age,
                dot(),
            );
            let px = image(&mut c);
            assert_eq!(px(x, y), GOLD);
            assert_ne!(px(32, 32), GOLD);
        }
    }
    #[test]
    fn normals_shadows_and_low_fallback() {
        let mut c = scene();
        c.ambient = [0.; 3];
        let mut p = c.layer(Default::default());
        p.light(Light2D {
            position: Vec2::splat(32.),
            height: 24.,
            radius: 64.,
            rgb: [1.; 3],
        });
        for x in [12., 52.] {
            p.sprite(
                at(x, 32.),
                Sprite2D {
                    normals: true,
                    ..dot()
                },
            )
        }
        p.sprite(at(32., 52.), dot());
        p.occluder(
            Affine2::IDENTITY,
            &[
                Vec2::new(22., 42.),
                Vec2::new(42., 42.),
                Vec2::new(32., 44.),
            ],
        );
        let px = image(&mut c);
        assert!(px(12, 32)[0] > 90);
        assert_eq!(px(52, 32)[0], 0);
        assert_eq!(px(32, 52)[0], 0);
        c.preset = Preset::Low;
        assert!(image(&mut c)(32, 52)[0] > 100)
    }
    #[test]
    fn scene_children_and_fixed_overlay() {
        let mut c = scene();
        c.camera.center = Vec2::splat(40.);
        let child = |y, sprite| Node2D {
            transform: Transform2D::from_position(Vec2::new(0., y)),
            sprite: Some(sprite),
            ..Default::default()
        };
        let green = Sprite2D {
            region: [Vec2::ZERO, Vec2::ONE],
            ..dot()
        };
        let scene = Scene2D {
            nodes: vec![Node2D {
                transform: Transform2D::from_position(Vec2::splat(20.)),
                y_sort: true,
                children: vec![child(2., dot()), child(0., green)],
                ..Default::default()
            }],
        };
        c.layer(CanvasLayer {
            order: 1,
            fixed: true,
            ..Default::default()
        })
        .sprite(at(16., 16.), green);
        c.layer(Default::default()).scene(&scene, 0.);
        let px = image(&mut c);
        assert_eq!(px(11, 11), GOLD);
        assert_eq!(px(13, 13), GREEN);
    }
    #[test]
    #[allow(
        clippy::disallowed_methods,
        reason = "benchmark measures elapsed host time"
    )]
    fn dense_overview() {
        let mut gpu = Capture::request(true);
        for (w, h) in [(2560, 1440), (3840, 2160)] {
            let mut c = Canvas::new(Vec2::new(w as f32, h as f32));
            c.camera.center = c.viewport * 0.5;
            c.camera.pixel_snap = true;
            let mut layer = c.layer(Default::default());
            let gold = Sprite2D::new(Vec2::ONE, Vec2::ONE);
            let green = Sprite2D::new(Vec2::X, Vec2::ONE);
            for y in 0..h {
                for x in 0..w {
                    layer.sprite(
                        at(x as f32 + 0.5, y as f32 + 0.5),
                        if (x + y) % 2 == 0 { gold } else { green },
                    );
                }
            }
            // wall-clock: include packing, upload, drawing and readback.
            let start = std::time::Instant::now();
            let bytes = gpu.render(&mut c);
            eprintln!("{w}x{h} dense frame with readback {:?}", start.elapsed());
            assert!(
                bytes
                    .as_chunks::<4>()
                    .0
                    .iter()
                    .enumerate()
                    .all(|(i, p)| *p == if (i + i / w) % 2 == 0 { GOLD } else { GREEN })
            );
        }
    }

    #[test]
    #[allow(
        clippy::disallowed_methods,
        reason = "benchmark measures elapsed host time"
    )]
    fn batch_50k() {
        let mut c = Canvas::new(Vec2::splat(256.));
        c.camera.center = Vec2::splat(128.);
        c.camera.pixel_snap = true;
        let mut gpu = Capture::new();
        let single = Sprite2D::new(Vec2::ONE, Vec2::ONE);
        let _ = gpu.render(&mut c);
        // wall-clock: measure real batch construction time.
        let start = std::time::Instant::now();
        let mut p = c.layer(Default::default());
        for i in 0..50000 {
            p.sprite(at((i % 250) as f32 + 0.5, (i / 250) as f32 + 0.5), single)
        }
        assert_eq!(c.prepare(), 4_000_000);
        let cpu = start.elapsed();
        let px = gpu.render(&mut c);
        assert_eq!(
            px.as_chunks::<4>().0.iter().filter(|p| **p == GOLD).count(),
            50000
        );
        eprintln!(
            "50k build and pack {cpu:?}, with draw and readback {:?}",
            start.elapsed()
        );
        assert!(cpu < Duration::from_millis(250));
        c.clear();
        let mut p = c.layer(Default::default());
        for i in 0..50000 {
            p.sprite(at((i % 250) as f32, (i / 250) as f32), dot())
        }
        measure(&mut gpu, &mut c);
    }
    #[test]
    fn snap_motion_and_parallax() {
        let mut gpu = Capture::new();
        for step in -2..4 {
            let mut c = scene();
            c.camera.center.x += step as f32 * 2.;
            c.layer(CanvasLayer {
                scroll: Vec2::new(0.5, 1.),
                ..Default::default()
            })
            .sprite(at(-16., 30.), Sprite2D::new(Vec2::ONE, Vec2::ONE));
            let pic = gpu.render(&mut c);
            let hits: Vec<_> = pic
                .as_chunks::<4>()
                .0
                .iter()
                .enumerate()
                .filter_map(|(i, p)| (*p == GOLD).then_some(i))
                .collect();
            let expected = if step > 0 {
                vec![]
            } else {
                vec![30 * 64 + (-step) as usize]
            };
            assert_eq!(hits, expected);
        }
    }

    #[test]
    fn local_sort_includes_parent() {
        let mut c = scene();
        let child = Node2D {
            transform: Transform2D::from_position(Vec2::new(0., -2.)),
            sprite: Some(Sprite2D {
                region: [Vec2::ZERO, Vec2::ONE],
                ..dot()
            }),
            ..Default::default()
        };
        let root = Node2D {
            transform: Transform2D::from_position(Vec2::splat(20.)),
            y_sort: true,
            sprite: Some(dot()),
            children: vec![child],
            ..Default::default()
        };
        c.layer(Default::default())
            .scene(&Scene2D { nodes: vec![root] }, 0.);
        let px = image(&mut c);
        assert_eq!(px(20, 20), GOLD);
        assert_eq!(px(20, 15), GREEN);
    }
    #[test]
    fn nested_sort_groups() {
        let mut c = scene();
        let green = Sprite2D {
            region: [Vec2::ZERO, Vec2::ONE],
            ..dot()
        };
        let node = |y, sprite| Node2D {
            transform: Transform2D::from_position(Vec2::new(0., y)),
            sprite: Some(sprite),
            ..Default::default()
        };
        let mut group = node(16., dot());
        group.children.push(node(-5., dot()));
        let mut branch = Node2D {
            y_sort: true,
            ..Default::default()
        };
        branch.children.push(node(13., green));
        let root = Node2D {
            transform: Transform2D::from_position(Vec2::new(20., 5.)),
            y_sort: true,
            children: vec![group, branch],
            ..Default::default()
        };
        let mut scene = Scene2D { nodes: vec![root] };
        let mut gpu = Capture::new();
        for (enabled, expected) in [(false, GOLD), (true, GREEN)] {
            c.clear();
            scene.nodes[0].children[0].y_sort = enabled;
            c.layer(CanvasLayer {
                y_sort: true,
                ..Default::default()
            })
            .scene(&scene, 0.);
            let pic = gpu.render(&mut c);
            assert_eq!(pic.as_chunks::<4>().0[15 * 64 + 20], expected);
        }
    }

    #[test]
    fn scaled_patch_is_contiguous() {
        let mut c = scene();
        let mut panel = Sprite2D::new(Vec2::ZERO, Vec2::splat(3.));
        panel.pivot = Vec2::ZERO;
        panel.size = Vec2::splat(12.);
        let t = at(4.4, 4.4) * Affine2::from_scale(Vec2::splat(1.25));
        c.layer(Default::default()).nine_patch(t, panel, [1.; 4]);
        let px = image(&mut c);
        for y in 4..19 {
            for x in 4..19 {
                assert_ne!(px(x, y), px(0, 0));
            }
        }
        assert_eq!(px(19, 10), px(0, 0));
    }
    #[test]
    fn light_budgets_cull_before_selecting_whole_polygons() {
        let mut gpu = Capture::new();
        for (preset, used) in [(Preset::Medium, 30), (Preset::High, 126)] {
            let mut c = scene();
            c.preset = preset;
            c.ambient = [0.; 3];
            let mut p = c.layer(Default::default());
            for _ in 0..20 {
                p.light(Light2D {
                    position: Vec2::splat(200.),
                    height: 24.,
                    radius: 32.,
                    rgb: [1.; 3],
                });
            }
            p.light(Light2D {
                position: Vec2::splat(32.),
                height: 24.,
                radius: 64.,
                rgb: [1.; 3],
            });
            p.sprite(at(32., 52.), dot());
            for _ in 0..used / 3 {
                p.occluder(at(140., 140.), &[Vec2::ZERO, Vec2::X, Vec2::Y]);
            }
            p.sprite(at(52., 32.), dot());
            p.occluder(
                at(20., 42.),
                &[Vec2::ZERO, Vec2::X * 24., Vec2::new(24., 2.), Vec2::Y * 2.],
            );
            let pic = gpu.render(&mut c);
            assert!(pic[(52 * 64 + 32) * 4] < 10);
            assert!(pic[(32 * 64 + 52) * 4] > 100);

            // Fill the budget with relevant triangles. The final wall
            // no longer fits and must not cast a partial shadow.
            let mut full = scene();
            full.preset = preset;
            full.ambient = [0.; 3];
            let mut layer = full.layer(Default::default());
            layer.light(Light2D {
                position: Vec2::splat(32.),
                height: 24.,
                radius: 64.,
                rgb: [1.; 3],
            });
            layer.sprite(at(32., 52.), dot());
            for _ in 0..used / 3 {
                layer.occluder(at(10., 10.), &[Vec2::ZERO, Vec2::X, Vec2::Y]);
            }
            layer.occluder(
                at(20., 42.),
                &[Vec2::ZERO, Vec2::X * 24., Vec2::new(24., 2.), Vec2::Y * 2.],
            );
            assert!(gpu.render(&mut full)[(52 * 64 + 32) * 4] > 100);
        }
    }

    #[allow(clippy::disallowed_methods, reason = "GPU timing benchmark")]
    fn measure(gpu: &mut Capture, c: &mut Canvas) {
        use wgpu::*;
        let output = gpu.d.create_texture(&TextureDescriptor {
            label: None,
            size: Extent3d {
                width: c.viewport.x as u32,
                height: c.viewport.y as u32,
                depth_or_array_layers: 1,
            },
            mip_level_count: 1,
            sample_count: 1,
            dimension: TextureDimension::D2,
            format: TextureFormat::Rgba8Unorm,
            usage: TextureUsages::RENDER_ATTACHMENT,
            view_formats: &[],
        });
        let target = output.create_view(&Default::default());
        let mut samples = Vec::new();
        for frame in 0..6 {
            // wall-clock: measure upload, draw and queue completion without readback.
            let start = std::time::Instant::now();
            let mut encoder = gpu.d.create_command_encoder(&Default::default());
            let stats = gpu.r.draw(
                &gpu.d,
                &gpu.q,
                &mut encoder,
                &target,
                LoadOp::Clear(wgpu::Color::BLACK),
                c,
            );
            assert_eq!(stats.draws, 1);
            assert_eq!(
                stats.uploaded_bytes,
                80 * u64::from(stats.instances) + 674 * 16
            );
            let id = gpu.q.submit([encoder.finish()]);
            gpu.d
                .poll(PollType::Wait {
                    submission_index: Some(id),
                    timeout: Some(Duration::from_secs(10)),
                })
                .unwrap();
            if frame > 0 {
                samples.push(start.elapsed())
            }
        }
        samples.sort();
        eprintln!("{:?} steady frame samples {samples:?}", c.preset);
        assert!(samples[2] < Duration::from_millis(250));
    }

    #[test]
    fn illuminated_frames() {
        let mut gpu = Capture::new();
        let mut c = landscape();
        let mut p = c.layer(CanvasLayer {
            fixed: true,
            ..Default::default()
        });
        for x in [104., 156.] {
            p.light(Light2D {
                position: Vec2::new(x, 80.),
                height: 80.,
                radius: 100.,
                rgb: [0.3; 3],
            });
        }
        for i in 0..32 {
            p.occluder(
                at(i as f32 * 12., 100.),
                &[Vec2::ZERO, Vec2::X * 4., Vec2::splat(4.), Vec2::Y * 4.],
            );
        }
        for preset in [Preset::Low, Preset::Medium, Preset::High] {
            c.preset = preset;
            measure(&mut gpu, &mut c)
        }
    }
}

#[cfg(target_arch = "wasm32")]
fn main() {
    wasm_bindgen_futures::spawn_local(async {
        use wasm_bindgen::JsCast;
        use wgpu::*;
        let doc = web_sys::window().unwrap().document().unwrap();
        let element = doc
            .get_element_by_id("canvas")
            .unwrap()
            .dyn_into::<web_sys::HtmlCanvasElement>()
            .unwrap();
        element.set_width(320);
        element.set_height(180);
        let mut desc = InstanceDescriptor::new_without_display_handle_from_env();
        desc.backends = if cfg!(feature = "webgl2") {
            Backends::GL
        } else {
            Backends::BROWSER_WEBGPU
        };
        let instance = Instance::new(desc);
        let surface = instance
            .create_surface(SurfaceTarget::Canvas(element))
            .unwrap();
        let adapter = instance
            .request_adapter(&RequestAdapterOptions {
                compatible_surface: Some(&surface),
                ..Default::default()
            })
            .await
            .unwrap();
        let (d, q) = adapter
            .request_device(&DeviceDescriptor {
                required_limits: Limits::downlevel_webgl2_defaults(),
                ..Default::default()
            })
            .await
            .unwrap();
        let mut config = surface.get_default_config(&adapter, 320, 180).unwrap();
        config.format = config.format.remove_srgb_suffix();
        surface.configure(&d, &config);
        let mut gpu = Capture::with_device(d, q, config.format);
        let frame = match surface.get_current_texture() {
            CurrentSurfaceTexture::Success(f) | CurrentSurfaceTexture::Suboptimal(f) => f,
            _ => panic!("canvas surface unavailable"),
        };
        let mut encoder = gpu.d.create_command_encoder(&Default::default());
        gpu.r.draw(
            &gpu.d,
            &gpu.q,
            &mut encoder,
            &frame.texture.create_view(&Default::default()),
            LoadOp::Clear(wgpu::Color {
                r: 0.035,
                g: 0.045,
                b: 0.15,
                a: 1.,
            }),
            &mut landscape(),
        );
        gpu.q.submit([encoder.finish()]);
        gpu.q.present(frame);
        // Keep the device and surface alive while the browser composites this frame.
        thread_local! {
            static DISPLAY: std::cell::RefCell<Option<(Capture, wgpu::Surface<'static>)>> = const { std::cell::RefCell::new(None) };
        }
        DISPLAY.with(|slot| slot.replace(Some((gpu, surface))));
        doc.set_title("rendered");
    });
}

#[cfg(all(test, not(target_arch = "wasm32")))]
#[test]
fn fractional_overview_readback() {
    use tilemap::{Layer, Tile, TileMap};
    let mut map = TileMap::default();
    map.set.size = [1; 2];
    let mut layer = Layer::default();
    for id in 0..2 {
        map.set.tiles.insert(
            id,
            Tile {
                region: [1, id, 1, 1],
                ..Default::default()
            },
        );
    }
    for y in -2..165 {
        for x in -2..165 {
            layer.set([x, y], Some((x + y).rem_euclid(2) as _));
        }
    }
    map.layers.push(layer);
    let mut gpu = Capture::new();
    for offset in [0.11, 0.34, -0.13] {
        let mut canvas = Canvas::new(Vec2::splat(64.));
        let mut out = vec![];
        map.render(
            Affine2::from_scale_angle_translation(Vec2::splat(0.4), 0., Vec2::splat(offset)),
            canvas.viewport,
            0,
            &mut out,
        );
        for quad in out {
            quad.submit(&mut canvas, Vec2::ZERO);
        }
        let bytes = gpu.render(&mut canvas);
        if let Ok(path) = std::env::var("AMPER_TILE_CAPTURE") {
            let mut png = png::Encoder::new(std::fs::File::create(path).unwrap(), 64, 64);
            png.set_color(png::ColorType::Rgba);
            png.write_header()
                .unwrap()
                .write_image_data(&bytes)
                .unwrap();
        }
        for (i, pixel) in bytes.as_chunks::<4>().0.iter().enumerate() {
            let nearest = |p: usize| ((p as f32 + 0.5 - offset) / 0.4).round_ties_even() as i32;
            let cell = nearest(i % 64) + nearest(i / 64);
            assert_eq!(
                *pixel,
                if cell % 2 == 0 {
                    [68, 232, 190, 255]
                } else {
                    [255, 175, 72, 255]
                },
                "pixel {i} offset {offset}"
            );
        }
    }
}
