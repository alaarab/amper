//! Lantern Run. Arrow keys to move, Space to jump, Down to drop and R to reset.
use amper_2d::{Affine2, Canvas, CanvasLayer, Sprite2D, Vec2};
use amper_physics::dim2::{
    Body2D::*, CharacterBody2D as Rider, World, canvas_transform, rapier::prelude::*,
};
#[cfg(not(target_arch = "wasm32"))]
mod desktop;

#[cfg(not(target_arch = "wasm32"))]
fn main() {
    desktop::run()
}
#[cfg(target_arch = "wasm32")]
fn main() {}

const SCALE: f32 = 40.;
const ICE: [f32; 4] = [0.18, 0.88, 0.76, 1.];
const GOLD: [f32; 4] = [1., 0.67, 0.17, 1.];
const PINK: [f32; 4] = [1., 0.34, 0.49, 1.];

#[derive(Default)]
struct Keys {
    left: bool,
    right: bool,
    jump: bool,
    down: bool,
}
struct Level {
    world: World,
    rider: Rider,
    player: RigidBodyHandle,
    ferry: RigidBodyHandle,
    gem: ColliderHandle,
    collected: bool,
    sprites: Vec<(RigidBodyHandle, Sprite2D)>,
}
impl Level {
    fn new() -> Self {
        let mut world = World::new();
        world.gravity.y = 18.;
        let mut sprites = vec![];
        let mut block = |kind, x, y, w: f32, h: f32, angle, one, tint| {
            let (body, shape) = world.spawn(
                kind,
                Isometry::new(vector![x, y], angle),
                ColliderBuilder::cuboid(w / 2., h / 2.),
            );
            if one {
                world.set_one_way(shape, true);
            }
            let mut sprite = Sprite2D::new(Vec2::ZERO, Vec2::splat(8.));
            sprite.size = Vec2::new(w, h) * SCALE;
            sprite.tint = tint;
            sprites.push((body, sprite));
            body
        };
        block(StaticBody2D, 2., 8., 4., 0.6, 0., false, ICE);
        block(StaticBody2D, 5.45, 7.51, 3.25, 0.6, -0.32, false, ICE);
        block(StaticBody2D, 7.45, 7.04, 1., 0.6, 0., false, ICE);
        block(StaticBody2D, 7.6, 5.35, 2.4, 0.16, 0., true, GOLD);
        let ferry = block(CharacterBody2D, 10.7, 4.25, 2.1, 0.25, 0., false, PINK);
        block(StaticBody2D, 14.45, 3.3, 3.1, 0.6, 0., false, ICE);
        let (_, gem) = world.spawn(
            Area2D,
            Isometry::translation(14.7, 2.5),
            ColliderBuilder::ball(0.35),
        );
        let (player, c) = world.spawn(
            CharacterBody2D,
            Isometry::translation(1., 7.),
            ColliderBuilder::capsule_y(0.14, 0.23),
        );
        world.sync_queries();
        Self {
            world,
            rider: Rider::new(c),
            player,
            ferry,
            gem,
            collected: false,
            sprites,
        }
    }
    fn tick(&mut self, keys: &mut Keys) {
        let phase = amper_core::det::sin(self.world.tick() as f32 / 45.);
        self.world.bodies[self.ferry].set_next_kinematic_position(Isometry::new(
            vector![10.7 + phase * 1.1, 4.25],
            phase * 0.1,
        ));
        let c = &mut self.rider;
        c.velocity.x = 5.5 * ((keys.right as i32 - keys.left as i32) as f32);
        c.velocity.y += self.world.gravity.y / 60.;
        if std::mem::take(&mut keys.jump) && c.floor_normal.is_some() {
            c.velocity.y = -8.7;
        }
        c.drop_through = keys.down;
        c.move_and_slide(&mut self.world, |_| {}).unwrap();
        let mut events = Vec::new();
        self.world.step(&mut events);
        self.collected |= events.iter().any(|e| {
            e.started()
                && e.sensor()
                && [e.collider1(), e.collider2()].contains(&self.gem)
                && [e.collider1(), e.collider2()].contains(&c.collider)
        });
        let p = self.world.bodies[self.player].translation();
        if p.y > 10. || p.x < -0.5 || p.x > 16.5 {
            *self = Self::new();
        }
    }
    fn draw(&self) -> Canvas {
        let mut canvas = Canvas::new(Vec2::new(640., 360.));
        canvas.camera.pixel_snap = true;
        let mut p = canvas.layer(CanvasLayer {
            fixed: true,
            ..Default::default()
        });
        let at = |x, y| Affine2::from_translation(Vec2::new(x, y));
        for i in 0..56 {
            let pt = Vec2::new(((i * 139) % 640) as f32, ((i * i * 47) % 215) as f32);
            p.line(
                Affine2::IDENTITY,
                pt,
                pt + Vec2::X,
                2.,
                [0.54, 0.7, 0.92, 1.],
            );
        }
        for y in -13i32..=13 {
            let half = (13 * 13 - y * y).isqrt() as f32 * 2.;
            p.line(
                at(98., 78. + y as f32 * 2.),
                -Vec2::X * half,
                Vec2::X * (half + 1.),
                2.,
                [0.98, 0.78, 0.49, 1.],
            );
        }
        for i in 0..10 {
            p.polygon(
                at(i as f32 * 85. - 110., 360.),
                &[
                    Vec2::ZERO,
                    Vec2::new(100., -140. - (i % 3) as f32 * 32.),
                    Vec2::X * 200.,
                ],
                [0.065, 0.11, 0.23, 1.],
            );
        }
        for i in 0..14 {
            let height = 80. + (i * 47 % 45) as f32;
            p.polygon(
                at(i as f32 * 56. - 82., 360.),
                &[Vec2::ZERO, Vec2::new(72., -height), Vec2::X * 144.],
                [0.026, 0.053, 0.125, 1.],
            );
        }
        let pose = |b| canvas_transform(&self.world.bodies[b], SCALE).affine();
        for &(b, s) in &self.sprites {
            p.sprite(pose(b), s);
        }
        let mut runner = Sprite2D::new(Vec2::new(8., 0.), Vec2::splat(8.));
        runner.size = Vec2::new(26., 32.);
        p.sprite(
            pose(self.player),
            runner.flipped(self.rider.velocity.x < 0., false),
        );
        let mut gem = Sprite2D::new(Vec2::new(16., 0.), Vec2::splat(8.));
        gem.size = Vec2::splat(28.);
        if self.collected {
            for i in 0..7 {
                p.sprite(at(230. + i as f32 * 30., 50.), gem);
            }
        } else {
            p.sprite(at(588., 100.), gem);
        }
        canvas
    }
}

#[test]
fn route_to_lantern() {
    let mut l = Level::new();
    let mut keys = Keys::default();
    for _ in 0..20 {
        l.tick(&mut keys);
    }
    keys.right = true;
    for _ in 0..73 {
        l.tick(&mut keys);
    }
    keys.right = false;
    keys.jump = true;
    for _ in 0..60 {
        l.tick(&mut keys);
    }
    let pos = |l: &Level| *l.world.bodies[l.player].translation();
    assert!((pos(&l).y - 4.9).abs() < 0.04, "{:?}", pos(&l));
    keys.right = true;
    keys.jump = true;
    for _ in 0..30 {
        l.tick(&mut keys);
    }
    keys.right = false;
    for _ in 0..150 {
        l.tick(&mut keys);
        if l.rider.floor_normal.is_some() && pos(&l).x > 11. {
            break;
        }
    }
    assert_eq!(
        l.rider.platform,
        Some(l.world.bodies[l.ferry].colliders()[0])
    );
    assert!(pos(&l).x > 11., "{:?}", pos(&l));
    keys.right = true;
    keys.jump = true;
    for _ in 0..50 {
        l.tick(&mut keys);
    }
    assert!(l.collected, "{:?}", pos(&l));
    assert!(l.draw().prepare() > 0);
}
