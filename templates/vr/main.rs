#![allow(clippy::disallowed_methods)] // Display pacing is outside the deterministic simulation.
mod layout;
use amper_input::{ActionId, Input};
use amper_physics::{World, rapier::prelude::*};
use amper_xr::{Frame, Preset, multiview, native::*};
use glam::Vec3;
use std::time::{Duration, Instant};
use wgpu::*;

const GRAB: [ActionId; 2] = [ActionId(0), ActionId(1)];
struct Game {
    world: World,
    balls: [RigidBodyHandle; 3],
    active: usize,
    home: [Vec3; 3],
    released: [u16; 3],
    flash: u16,
    held: Option<usize>,
    offset: Vec3,
    input: Input,
}
impl Game {
    fn homes() -> Result<[Vec3; 3]> {
        Ok([
            layout::position("ball")?,
            layout::position("mint")?,
            layout::position("berry")?,
        ]
        .map(Vec3::from))
    }
    fn new(home: [Vec3; 3]) -> Self {
        let mut world = World::new();
        let floor = world.bodies.insert(RigidBodyBuilder::fixed());
        world.attach(
            floor,
            ColliderBuilder::cuboid(10., 0.05, 10.).translation(vector![0., -0.05, 0.]),
        );
        for (x, z) in [(2.55, 0.), (-2.55, 0.), (0., 2.55), (0., -2.55)] {
            let (w, d) = if x == 0. { (2.5, 0.05) } else { (0.05, 2.5) };
            world.attach(
                floor,
                ColliderBuilder::cuboid(w, 1.6, d).translation(vector![x, 1.6, z]),
            );
        }
        let balls = home.map(|origin| {
            let [x, y, z] = origin.to_array();
            let ball = world.bodies.insert(
                RigidBodyBuilder::dynamic()
                    .translation(vector![x, y, z])
                    .gravity_scale(0.),
            );
            world.attach(ball, ColliderBuilder::ball(0.105).restitution(0.55));
            ball
        });
        Self {
            world,
            balls,
            active: 0,
            home,
            released: [0; 3],
            flash: 0,
            held: None,
            offset: Vec3::ZERO,
            input: Input::with_capacity(2),
        }
    }
    fn position(&self) -> Vec3 {
        let p = self.world.bodies[self.balls[self.active]].translation();
        Vec3::new(p.x, p.y, p.z)
    }
    fn sample(&mut self, f: &Frame) {
        f.apply(&mut self.input, GRAB);
        if self.held.is_some_and(|n| !self.input.state().held(GRAB[n])) {
            self.held = None;
            self.released[self.active] = 1;
            let body = &mut self.world.bodies[self.balls[self.active]];
            body.set_body_type(RigidBodyType::Dynamic, true);
            body.set_gravity_scale(1., true);
        }
    }
    fn step(&mut self, f: &Frame) {
        self.sample(f);
        let controller = |n: usize| {
            f.controllers[n]
                .grip
                .map(|p| p.w_axis.truncate())
                .filter(|_| self.input.state().held(GRAB[n]))
        };
        if self.held.is_none() {
            for i in 0..3 {
                self.active = i;
                self.held = (0..2)
                    .find(|&n| controller(n).is_some_and(|h| h.distance(self.position()) < 0.18));
                if self.held.is_some() {
                    break;
                }
            }
        }
        let p = self.position();
        let body = &mut self.world.bodies[self.balls[self.active]];
        if let Some(h) = self.held.and_then(controller) {
            self.released[self.active] = 0;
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
        self.flash = self.flash.saturating_sub(1);
        for (i, &ball) in self.balls.iter().enumerate() {
            if self.released[i] == 0 {
                continue;
            }
            self.released[i] += 1;
            let body = &mut self.world.bodies[ball];
            let p = body.translation();
            if p.z < -2.34 && p.x.hypot(p.y - 1.48) < 0.59 {
                self.flash = 45;
            }
            if self.released[i] > 150 || p.norm() > 5. {
                let home = self.home[i];
                body.set_translation(vector![home.x, home.y, home.z], true);
                body.set_linvel(vector![0., 0., 0.], true);
                body.set_angvel(vector![0., 0., 0.], true);
                body.set_gravity_scale(0., true);
                self.released[i] = 0;
            }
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
    fn new(device: &Device, format: TextureFormat, home: [Vec3; 3]) -> Self {
        let mask = multiview(device);
        let source = concat!(
            include_str!("grab.wgsl"),
            "\n",
            include_str!("../assets/room.wgsl")
        )
        .replace(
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
            size: 224,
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
            game: Game::new(home),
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
        let mut data = [0f32; 56];
        for (n, m) in f.camera.clip_from_world.iter().enumerate() {
            data[n * 16..n * 16 + 16].copy_from_slice(&m.inverse().to_cols_array());
        }
        for (i, ball) in self.game.balls.iter().enumerate() {
            let p = self.game.world.bodies[*ball].translation();
            data[32 + i * 4..36 + i * 4].copy_from_slice(&[p.x, p.y, p.z, 0.105]);
        }
        for (n, h) in f.controllers.iter().enumerate() {
            if let Some(grip) = h.grip {
                data[44 + n * 4..48 + n * 4]
                    .copy_from_slice(&grip.w_axis.truncate().extend(0.035).to_array());
            }
        }
        data[52] = self.game.flash as f32 / 45.;
        q.write_buffer(&self.uniform, 0, bytemuck::cast_slice(&data));
    }
    fn draw(&self, pass: &mut RenderPass<'_>, eye: u32) {
        pass.set_pipeline(&self.pipeline);
        pass.set_bind_group(0, &self.group, &[]);
        pass.draw(0..3, eye..eye + 1);
    }
}
fn main() -> Result<()> {
    let home = Game::homes()?;
    if std::env::args().any(|s| s == "--headless") {
        return tests::mock_stereo(home);
    }
    let mut headset = Headset::open(Preset::Medium, false)?;
    if !headset.floor_relative() {
        headset.origin.0 = glam::Mat4::from_translation(Vec3::Y * 1.55);
    }
    let mut demo = Demo::new(headset.device(), headset.format(), home);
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

mod tests {
    use super::*;
    use amper_xr::StereoTarget;
    use glam::Mat4;
    #[test]
    fn mock_grab_move_and_tracking_loss() {
        let mut game = Game::new(Game::homes().unwrap());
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
        assert!(game.world.bodies[game.balls[game.active]].is_dynamic());
    }
    #[test]
    fn thrown_balls_score_and_return_independently() {
        let mut game = Game::new(Game::homes().unwrap());
        for n in 0..3 {
            let ball = game.balls[n];
            game.world.bodies[ball].set_translation(vector![0., 1.48, -2.38], true);
            game.released[n] = 1;
            game.step(&Frame::default());
            assert_eq!(game.flash, 45);
            game.released[n] = 150;
            game.step(&Frame::default());
            let p = game.world.bodies[ball].translation();
            assert!(Vec3::new(p.x, p.y, p.z).distance(game.home[n]) < 0.001);
            assert_eq!(game.released[n], 0);
        }
    }
    pub fn mock_stereo(home: [Vec3; 3]) -> Result<()> {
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
            let mut demo = Demo::new(&device, format, home);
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
            for (controller, x) in f.controllers.iter_mut().zip([-0.21, 0.21]) {
                controller.grip = Some(Mat4::from_translation(Vec3::new(x, 1.22, -0.43)));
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
                for (n, p) in eye.as_chunks::<4>().0.iter().enumerate() {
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
                    eye.as_chunks::<4>()
                        .0
                        .iter()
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
