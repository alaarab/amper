#![allow(clippy::disallowed_methods)] // Display pacing is outside the deterministic simulation.
use amper_input::{ActionId, Input};
use amper_physics::{World, rapier::prelude::*};
use amper_xr::{Frame, Preset, multiview, native::*};
use glam::Vec3;
use std::time::{Duration, Instant};
use wgpu::*;

const GRAB: [ActionId; 2] = [ActionId(0), ActionId(1)];
struct Game {
    world: World,
    ball: RigidBodyHandle,
    held: Option<usize>,
    offset: Vec3,
    input: Input,
}
impl Game {
    fn new() -> Self {
        let mut world = World::new();
        let floor = world.bodies.insert(RigidBodyBuilder::fixed());
        world.attach(
            floor,
            ColliderBuilder::cuboid(10., 0.05, 10.).translation(vector![0., -0.05, 0.]),
        );
        let ball = world.bodies.insert(
            RigidBodyBuilder::dynamic()
                .translation(vector![0., 1.25, -0.6])
                .gravity_scale(0.),
        );
        world.attach(ball, ColliderBuilder::ball(0.105).restitution(0.55));
        Self {
            world,
            ball,
            held: None,
            offset: Vec3::ZERO,
            input: Input::with_capacity(2),
        }
    }
    fn position(&self) -> Vec3 {
        let p = self.world.bodies[self.ball].translation();
        Vec3::new(p.x, p.y, p.z)
    }
    fn sample(&mut self, f: &Frame) {
        f.apply(&mut self.input, GRAB);
        if self.held.is_some_and(|n| !self.input.state().held(GRAB[n])) {
            self.held = None;
            let body = &mut self.world.bodies[self.ball];
            body.set_body_type(RigidBodyType::Dynamic, true);
            body.set_gravity_scale(1., true);
        }
    }
    fn step(&mut self, f: &Frame) {
        self.sample(f);
        let hand = |n: usize| {
            f.controllers[n]
                .grip
                .map(|p| p.w_axis.truncate())
                .filter(|_| self.input.state().held(GRAB[n]))
        };
        let p = self.position();
        if self.held.is_none() {
            self.held = (0..2).find(|&n| hand(n).is_some_and(|h| h.distance(p) < 0.18));
        }
        let body = &mut self.world.bodies[self.ball];
        if let Some(h) = self.held.and_then(hand) {
            if body.is_dynamic() {
                self.offset = p - h;
            }
            let mut h = h + self.offset;
            if h.y < 0.105 {
                h.y = 0.105;
            }
            body.set_body_type(RigidBodyType::KinematicPositionBased, true);
            body.set_next_kinematic_translation(vector![h.x, h.y, h.z]);
        }
        self.world.step(&mut Vec::new());
        if self.held.is_none() && self.position().length() > 5. {
            *self = Self::new();
        }
    }
}
struct Demo {
    game: Game,
    pipeline: RenderPipeline,
    group: BindGroup,
    uniform: Buffer,
    last: Instant,
}
impl Demo {
    fn new(device: &Device, format: TextureFormat) -> Self {
        let mask = multiview(device);
        let source = include_str!("grab.wgsl").replace(
            "instance_index",
            if mask.is_some() {
                "view_index"
            } else {
                "instance_index"
            },
        );
        let module = device.create_shader_module(ShaderModuleDescriptor {
            label: None,
            source: ShaderSource::Wgsl(source.into()),
        });
        let pipeline = device.create_render_pipeline(&RenderPipelineDescriptor {
            label: None,
            layout: None,
            vertex: VertexState {
                module: &module,
                entry_point: Some("vertex"),
                compilation_options: Default::default(),
                buffers: &[],
            },
            primitive: Default::default(),
            depth_stencil: None,
            multisample: Default::default(),
            fragment: Some(FragmentState {
                module: &module,
                entry_point: Some("fragment"),
                compilation_options: Default::default(),
                targets: &[Some(format.into())],
            }),
            multiview_mask: mask,
            cache: None,
        });
        let uniform = device.create_buffer(&BufferDescriptor {
            label: None,
            size: 176,
            usage: BufferUsages::UNIFORM | BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        let group = device.create_bind_group(&BindGroupDescriptor {
            label: None,
            layout: &pipeline.get_bind_group_layout(0),
            entries: &[BindGroupEntry {
                binding: 0,
                resource: uniform.as_entire_binding(),
            }],
        });
        Self {
            game: Game::new(),
            pipeline,
            group,
            uniform,
            last: Instant::now(),
        }
    }
}
impl Scene for Demo {
    fn update(&mut self, f: &Frame, q: &Queue) {
        self.game.sample(f);
        let tick = Duration::from_secs_f64(1. / 60.);
        let now = Instant::now();
        self.last = self.last.max(now - tick * 4);
        for _ in 0..4 {
            if now - self.last < tick {
                break;
            }
            self.game.step(f);
            self.last += tick;
        }
        if !f.renderable {
            return;
        }
        let mut data = [0f32; 44];
        for (n, m) in f.camera.clip_from_world.iter().enumerate() {
            data[n * 16..n * 16 + 16].copy_from_slice(&m.inverse().to_cols_array());
        }
        data[32..36].copy_from_slice(&self.game.position().extend(0.105).to_array());
        for (n, h) in f.controllers.iter().enumerate() {
            if let Some(grip) = h.grip {
                data[36 + n * 4..40 + n * 4]
                    .copy_from_slice(&grip.w_axis.truncate().extend(0.035).to_array());
            }
        }
        q.write_buffer(&self.uniform, 0, bytemuck::cast_slice(&data));
    }
    fn draw(&self, pass: &mut RenderPass<'_>, eye: u32) {
        pass.set_pipeline(&self.pipeline);
        pass.set_bind_group(0, &self.group, &[]);
        pass.draw(0..3, eye..eye + 1);
    }
}
pub fn main() -> Result<()> {
    let mut headset = Headset::open(Preset::Medium, false)?;
    if !headset.floor_relative() {
        headset.origin.0 = glam::Mat4::from_translation(Vec3::Y * 1.55);
    }
    let mut demo = Demo::new(headset.device(), headset.format());
    let start = Instant::now();
    let mut exiting = false;
    while start.elapsed() < Duration::from_secs(605) {
        match headset.tick(&mut demo)? {
            Status::Exit => return Ok(()),
            Status::Idle => std::thread::sleep(Duration::from_millis(10)),
            Status::Running if !exiting && start.elapsed() > Duration::from_secs(600) => {
                headset.request_exit()?;
                exiting = true;
            }
            _ => {}
        }
    }
    Err("session timed out".into())
}

#[cfg(test)]
mod tests {
    use super::*;
    use amper_xr::StereoTarget;
    use glam::Mat4;
    #[test]
    fn mock_grab_move_and_tracking_loss() {
        let mut game = Game::new();
        let mut f = Frame::default();
        f.controllers[1].grab = true;
        f.controllers[1].grip = Some(Mat4::from_translation(game.position()));
        game.step(&f);
        assert_eq!(game.held, Some(1));
        let target = Vec3::new(0.1, 1.35, -0.6);
        f.controllers[1].grip = Some(Mat4::from_translation(target));
        game.step(&f);
        assert!(game.position().distance(target) < 0.001);
        f.controllers[1].grab = false;
        game.sample(&f);
        assert_eq!(game.held, None);
        f.controllers[1].grab = true;
        game.step(&f);
        assert_eq!(game.held, Some(1));
        f.controllers[1].grip = None;
        game.step(&f);
        assert_eq!(game.held, None);
        assert!(game.world.bodies[game.ball].is_dynamic());
    }
    #[test]
    fn mock_stereo() -> Result<()> {
        let mut desc = InstanceDescriptor::new_without_display_handle_from_env();
        desc.backends = Backends::VULKAN;
        let instance = Instance::new(desc);
        let adapter = pollster::block_on(instance.request_adapter(&Default::default()))?;
        for multi in [false, true] {
            let mut desc = DeviceDescriptor::default();
            if multi {
                if !adapter.features().contains(Features::MULTIVIEW)
                    || adapter.limits().max_multiview_view_count < 2
                {
                    eprintln!("GPU does not advertise two-view multiview");
                    continue;
                }
                desc.required_features = Features::MULTIVIEW;
                desc.required_limits.max_multiview_view_count = 2;
            }
            let (device, q) = pollster::block_on(adapter.request_device(&desc))?;
            let size = Extent3d {
                width: 384,
                height: 384,
                depth_or_array_layers: 2,
            };
            let format = TextureFormat::Rgba8UnormSrgb;
            let target = device.create_texture(&TextureDescriptor {
                label: None,
                size,
                mip_level_count: 1,
                sample_count: 1,
                dimension: TextureDimension::D2,
                format,
                usage: TextureUsages::RENDER_ATTACHMENT | TextureUsages::COPY_SRC,
                view_formats: &[],
            });
            let bytes = u64::from(size.width * size.height * 8);
            assert!(bytes < 2 * 1024 * 1024);
            let mut demo = Demo::new(&device, format);
            let mut f = Frame {
                renderable: true,
                ..Default::default()
            };
            f.camera.clip_from_world = [-0.032, 0.032].map(|x| {
                projection(openxr::Fovf {
                    angle_left: -0.75,
                    angle_right: 0.75,
                    angle_down: -0.75,
                    angle_up: 0.75,
                }) * (Mat4::from_translation(Vec3::new(x, 1.55, 0.)) * Mat4::from_rotation_x(-0.42))
                    .inverse()
            });
            for (hand, x) in f.controllers.iter_mut().zip([-0.21, 0.21]) {
                hand.grip = Some(Mat4::from_translation(Vec3::new(x, 1.22, -0.43)));
            }
            demo.update(&f, &q);
            let mut passes = 0;
            // wall-clock: real time for reporting frame encoding cost only.
            let start = Instant::now();
            q.submit([StereoTarget::new(&device, &target).encode(
                &device,
                Color::BLACK,
                None,
                |p, n| {
                    passes += 1;
                    demo.draw(p, n)
                },
            )]);
            eprintln!(
                "multiview {multi}, {bytes} color bytes, encode and submit {:?}",
                start.elapsed()
            );
            assert_eq!(passes, if multi { 1 } else { 2 });
            let buffer = device.create_buffer(&BufferDescriptor {
                label: None,
                size: bytes,
                usage: BufferUsages::COPY_DST | BufferUsages::MAP_READ,
                mapped_at_creation: false,
            });
            let mut encoder = device.create_command_encoder(&Default::default());
            encoder.copy_texture_to_buffer(
                target.as_image_copy(),
                TexelCopyBufferInfo {
                    buffer: &buffer,
                    layout: TexelCopyBufferLayout {
                        offset: 0,
                        bytes_per_row: Some(size.width * 4),
                        rows_per_image: Some(size.height),
                    },
                },
                size,
            );
            let id = q.submit([encoder.finish()]);
            let (tx, rx) = std::sync::mpsc::sync_channel(1);
            buffer
                .slice(..)
                .map_async(MapMode::Read, move |r| tx.send(r).unwrap());
            let timeout = Duration::from_secs(15);
            device.poll(PollType::Wait {
                submission_index: Some(id),
                timeout: Some(timeout),
            })?;
            rx.recv_timeout(timeout)??;
            let pixels = buffer.slice(..).get_mapped_range()?;
            let (l, r) = pixels.split_at(bytes as usize / 2);
            assert_ne!(l, r);
            let center = |eye: &[u8]| {
                let mut sum = 0;
                let mut count = 0;
                for (n, p) in eye.chunks_exact(4).enumerate() {
                    if p[0] > 200 && p[2] < 120 {
                        sum += n % 384;
                        count += 1;
                    }
                }
                assert!(count > 100);
                sum / count
            };
            assert!(center(l) > center(r), "crossed stereo views");
            for eye in [l, r] {
                assert!(
                    eye.chunks_exact(4)
                        .filter(|p| p[0] > 200 && p[2] < 120)
                        .count()
                        > 100
                );
            }
            if let Ok(dir) = std::env::var("XR_CAPTURE") {
                std::fs::write(format!("{dir}/eyes-{multi}.rgba"), &*pixels)?;
            }
        }
        Ok(())
    }
}
