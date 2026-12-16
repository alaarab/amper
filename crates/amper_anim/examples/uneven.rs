//! Headless biped. Print pelvis height as the walker crosses steps and falls.
#![allow(
    clippy::disallowed_methods,
    reason = "visual gait sampling outside game rules"
)]
use amper_anim::{
    Pose, RootMotion, Skeleton,
    modifiers::{FootProbe, Modifiers, Solver},
    ragdoll::Ragdoll,
};
use amper_assets::{Bone, Skin, Trs};
use amper_physics::{World, rapier::prelude::*};
use glam::{Affine3A, Mat4, Quat, Vec3};

fn walker() -> Skeleton {
    let mut bones = Vec::new();
    let mut add = |name: &str, parent, translation| {
        bones.push(Bone {
            name: name.into(),
            parent,
            rest: Trs {
                translation,
                rotation: Quat::IDENTITY,
                scale: Vec3::ONE,
            },
        })
    };
    add("pelvis", None, Vec3::ZERO);
    for (name, i, x) in [("left", 1, -0.16), ("right", 4, 0.16)] {
        add(name, Some(0), Vec3::X * x);
        add(&format!("{name}_knee"), Some(i), -Vec3::Y * 0.55);
        add(&format!("{name}_foot"), Some(i + 1), -Vec3::Y * 0.55);
    }
    add("chest", Some(0), Vec3::Y * 0.48);
    add("head", Some(7), Vec3::Y * 0.35);
    Skeleton::from_skin(&Skin {
        bones,
        joints: vec![],
        sockets: vec![],
    })
    .unwrap()
}

fn main() {
    let skeleton = walker();
    let mut world = World::new();
    for i in -1i32..12 {
        let height = [0., 0.07, 0.03, 0.10][(i + 1) as usize % 4];
        world.colliders.insert(
            ColliderBuilder::cuboid(2., 0.2, 0.5).translation([0., height - 0.2, i as f32].into()),
        );
    }
    world.sync_queries();
    let mut work = Modifiers::default();
    let mut root = Affine3A::from_translation(Vec3::Y * 1.02);
    let mut pose = Pose::rest(&skeleton);
    for tick in 0..240 {
        pose = walk(tick, &mut root, &mut work, &skeleton, &world);
        if tick % 60 == 0 {
            println!(
                "walk {tick}   z {:.2}   left knee {:.2} rad",
                root.translation.z,
                pose.rotations[2].to_scaled_axis().length()
            )
        }
    }
    let doll = Ragdoll::spawn(&mut world, &skeleton, &pose, Mat4::from(root), 0.07).unwrap();
    for &body in doll.bodies() {
        world.bodies[body].set_linvel([0., 0., 1.].into(), true)
    }
    let mut events = vec![];
    for tick in 1..=180 {
        world.step(&mut events);
        let mut displayed = pose.clone();
        assert!(doll.blend(&world, &mut displayed, root.into(), tick as f32 / 12.));
        if tick % 30 == 0 {
            println!(
                "fall {tick}   pelvis {:.2} m",
                root.transform_point3(displayed.translations[0]).y
            )
        }
    }
    // Stand up at the landing point. Sample a crouch-to-standing pose
    // while fading out physics, then resume locomotion.
    let landing = *world.bodies[doll.bodies()[0]].translation();
    let ray = Ray::new([landing.x, 2., landing.z].into(), [0., -1., 0.].into());
    let Some((_, ground)) = world.raycast(&ray, 4., QueryFilter::exclude_dynamic()) else {
        println!("No landing surface. Skip recovery.");
        doll.remove(&mut world);
        return;
    };
    let floor = 2. - ground.time_of_impact;
    for tick in 0..=60 {
        world.step(&mut events);
        let t = tick as f32 / 60.;
        let eased = t * t * (3. - 2. * t);
        root = Affine3A::from_translation(Vec3::new(
            landing.x,
            floor + 0.65 + 0.37 * eased,
            landing.z,
        ));
        let mut recovery = Pose::rest(&skeleton);
        let mut pass = work.begin(&skeleton, &mut recovery, root.into());
        for (leg, x) in [([1, 2, 3], -0.16), ([4, 5, 6], 0.16)] {
            pass.solve(
                &leg,
                Vec3::new(landing.x + x, floor + 0.065, landing.z),
                Solver::TwoBone(Vec3::Z),
                1,
                1.,
            )
            .unwrap();
        }
        assert!(doll.blend(&world, &mut recovery, root.into(), 1. - eased));
        if tick % 30 == 0 {
            println!(
                "recover {tick}   pelvis {:.2} m",
                root.transform_point3(recovery.translations[0]).y
            )
        }
        if tick == 60 {
            assert_eq!(recovery.translations[0], Vec3::ZERO)
        }
    }
    doll.remove(&mut world);
    world.sync_queries();
    for tick in 0..30 {
        pose = walk(tick, &mut root, &mut work, &skeleton, &world);
    }
    println!(
        "resume   z {:.2}   knee {:.2} rad",
        root.translation.z,
        pose.rotations[2].to_scaled_axis().length()
    );
}

fn walk(
    tick: i32,
    root: &mut Affine3A,
    work: &mut Modifiers,
    skeleton: &Skeleton,
    world: &World,
) -> Pose {
    RootMotion {
        translation: Vec3::Z / 60.,
        yaw: 0.,
    }
    .apply(root);
    let mut pose = Pose::rest(skeleton);
    let mut pass = work.begin(skeleton, &mut pose, (*root).into());
    for (leg, x, phase) in [([1, 2, 3], -0.16, 0), ([4, 5, 6], 0.16, 24)] {
        let t = ((tick + phase) % 48) as f32 / 24.;
        let lift = (t * std::f32::consts::PI).sin().max(0.);
        let goal = Vec3::from(root.translation)
            + Vec3::new(x, -0.93 + 0.18 * lift, 0.2 - 0.4 * (1. - t).abs());
        pass.solve(&leg, goal, Solver::TwoBone(Vec3::Z), 1, 1.)
            .unwrap();
        let _ = pass.plant(
            world,
            QueryFilter::default(),
            leg,
            FootProbe {
                range: 0.4,
                sole: 0.065,
                pole: Vec3::Z,
                weight: 1. - lift,
            },
        );
    }
    pose
}
