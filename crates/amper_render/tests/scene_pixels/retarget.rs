#![allow(clippy::disallowed_methods)]
use super::*;
use amper_anim::{Anim, RigConfig};
use amper_assets::{
    RetargetSet,
    retarget::profile::{auto_map, profile_json},
};
use amper_client_core::Timelines;
include!("../../../../tests/retarget/proof.rs");

#[test]
fn retarget_pixels() -> Result<(), Error> {
    let (device, queue) = device()?;
    let gpu = GpuCx::new(&device, &queue);
    let (source, targets) = fixtures::models();
    let mut set = RetargetSet::new(&source, Some(profile(&source).as_bytes()))?;
    for (row, (target, names, size)) in targets.iter().enumerate() {
        let skin = target.skin.as_ref().unwrap();
        let index = |role: &str| {
            skin.bones
                .iter()
                .position(|b| b.name == names(role).unwrap())
                .unwrap()
        };
        let rest = |role: &str| {
            skin.joints[index(role)]
                .inverse_bind
                .inverse()
                .transform_point3(Vec3::ZERO)
        };
        let mut vertices = Vec::new();
        let mut indices = Vec::new();
        parts(*size, row, rest, |joint, tip, start, end, radius, _| {
            let axis = (end - start).normalize();
            let u = axis.any_orthonormal_vector();
            let v = axis.cross(u);
            let base = vertices.len() as u16;
            for i in 0..12u16 {
                let theta = f32::from(i) * std::f32::consts::TAU / 12.;
                for j in 0..=8u16 {
                    let phi = f32::from(j) * std::f32::consts::PI / 8.;
                    let t = (1. - phi.cos()) * 0.5;
                    let p = start.lerp(end, t)
                        + size * radius * phi.sin() * (u * theta.cos() + v * theta.sin());
                    let mut vertex = primitives::vertex(p, Vec3::Y);
                    vertex.joints = [index(joint) as u8, index(tip) as u8, 0, 0];
                    let w = (255. * t).round() as u8;
                    vertex.weights = [255 - w, w, 0, 0];
                    vertices.push(vertex);
                    if j < 8 {
                        let a = base + i * 9 + j;
                        let b = base + (i + 1) % 12 * 9 + j;
                        indices.extend([a, b, b + 1, a, b + 1, a + 1]);
                    }
                }
            }
        });
        let mut model = primitives::model(vertices, indices);
        model.meshes[0].skinned = true;
        let mapped = set.bind(target, Some(profile(target).as_bytes()))?;
        for clip in ["walk", "reach"] {
            let mut anim = Anim::with_capacity(1);
            let graph = anim.single_clip_graph(clip);
            anim.register_model(UNIT, mapped)?;
            let rig = anim.add_rig(
                UNIT,
                graph,
                &RigConfig {
                    model_space: true,
                    ..Default::default()
                },
            );
            let mut clocks = Timelines::new(1);
            let mut palettes = PaletteArena::new(1, 64);
            let root = Affine3A::from_rotation_translation(
                Quat::from_rotation_x(-std::f32::consts::FRAC_PI_2 + 0.11)
                    * Quat::from_rotation_y(-0.43),
                Vec3::Z * 0.95,
            );
            let look = Look {
                color: RED,
                ..Default::default()
            };
            let mut previous = None;
            for index in 0..=9 {
                let time = FrameTime {
                    index,
                    now: index as f64 / 30.,
                    dt: if index == 0 { 0. } else { 1. / 30. },
                    real_dt: 1. / 30.,
                    fixed: true,
                };
                clocks.begin(time);
                anim.update(time, &clocks, &mut palettes);
                clocks.end_frame();
                if ![0, 5, 9].contains(&index) {
                    continue;
                }
                let palette = palettes.published_joints(rig).unwrap().1;
                let mut cpu = model.clone();
                cpu.meshes[0].skinned = false;
                for vertex in &mut cpu.meshes[0].primitives[0].vertices {
                    let joint = |i: usize| {
                        palette[vertex.joints[i] as usize]
                            .transform_point3(Vec3::from_array(vertex.position))
                    };
                    vertex.position = joint(0)
                        .lerp(joint(1), f32::from(vertex.weights[1]) / 255.)
                        .to_array();
                }
                let draw = |mesh, skinned| -> Result<_, Error> {
                    let mut setup = setup();
                    setup.register_model(UNIT, mesh);
                    let mut renderer = Renderer::new(&gpu, FORMAT, Preset::Medium, &setup)?;
                    let mut scene = Scene::default();
                    if skinned {
                        scene.skinned_at(UNIT, Lod::Lod0, rig, root, &look, look.payload());
                    } else {
                        scene.mesh(UNIT, root, &look);
                    }
                    frame_with(&gpu, &mut renderer, &scene, 0., &palettes)
                };
                let reference = draw(cpu, false)?;
                let actual = draw(model.clone(), true)?;
                assert!(actual.iter().filter(|p| p[0] > 100).count() > 100);
                let errors = actual
                    .iter()
                    .zip(reference)
                    .filter(|(a, b)| a.iter().zip(b).any(|(x, y)| x.abs_diff(*y) > 2))
                    .count();
                assert!(errors <= 2, "{row} {clip} {index}: {errors} pixels");
                assert_ne!(previous.as_ref(), Some(&actual));
                previous = Some(actual);
            }
        }
    }
    Ok(())
}
