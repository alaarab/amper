//! Run with AMPER_RETARGET_SHEET set to an SVG path to keep the headless render.
#![allow(clippy::disallowed_methods)]

use std::fmt::Write;

use amper_anim::{Anim, RigConfig};
use amper_assets::{
    ModelId, RetargetSet,
    retarget::profile::{auto_map, profile_json},
};
use amper_client_core::{FrameTime, PaletteArena, Timelines};
use glam::Vec3;

include!("../../../tests/retarget/proof.rs");
#[test]
fn shared_humanoid_playback() {
    let (source, targets) = fixtures::models();
    let mut shared = RetargetSet::new(&source, Some(profile(&source).as_bytes())).unwrap();
    let mut sheet = String::from(
        r##"<svg xmlns="http://www.w3.org/2000/svg" width="1560" height="740" viewBox="0 0 1560 740">
    <rect width="1560" height="740" fill="#101924"/>
    <g font-family="DejaVu Sans" fill="#edf4fa">
    <text x="32" y="47" font-size="27" font-weight="bold">Shared humanoid motion</text>
    <text x="1528" y="46" text-anchor="end" font-size="16">ONE SOURCE   /   TWO TARGETS</text>"##,
    );
    for (column, name) in ["walk", "reach"].into_iter().enumerate() {
        let mut anim = Anim::with_capacity(2);
        let graph = anim.single_clip_graph(name);
        let rigs = std::array::from_fn::<_, 2, _>(|i| {
            let id = ModelId(i as u32);
            let target = &targets[i].0;
            anim.register_model(id, target).unwrap();
            assert!(anim.validate_graph(id, graph).is_err());
            let mapped = shared
                .bind(target, Some(profile(target).as_bytes()))
                .unwrap();
            anim.register_model(id, mapped).unwrap();
            anim.validate_graph(id, graph).unwrap();
            anim.add_rig(id, graph, &RigConfig::default())
        });
        let mut clocks = Timelines::new(2);
        let mut palettes = PaletteArena::new(2, 64);
        let mut first = [Vec3::ZERO; 2];
        for frame in 0..=9 {
            let time = FrameTime {
                index: frame,
                now: frame as f64 / 30.,
                dt: if frame == 0 { 0. } else { 1. / 30. },
                real_dt: 1. / 30.,
                fixed: true,
            };
            clocks.begin(time);
            anim.update(time, &clocks, &mut palettes);
            clocks.end_frame();
            let draw = if name == "walk" { [0, 2, 7] } else { [0, 5, 9] }.contains(&frame);
            let x = 150 + column * 756 + (frame as usize).div_ceil(5) * 246;
            if draw {
                writeln!(sheet,r#"<text x="{x}" y="88" text-anchor="middle" font-size="17">{name}  ·  {frame:02} / 10</text>"#).unwrap();
            }
            let mut directions = [Vec3::ZERO; 2];
            for (i, &rig) in rigs.iter().enumerate() {
                let (target, names, size) = &targets[i];
                let skin = target.skin.as_ref().unwrap();
                let (_, palette, _) = palettes.published_joints(rig).unwrap();
                assert_eq!(palette.len(), skin.joints.len());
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
                let posed = |role: &str| palette[index(role)].transform_point3(rest(role));
                for foot in ["foot_l", "foot_r"] {
                    let planted = name == "reach" || (foot == "foot_l") == (frame <= 4);
                    if planted {
                        // A stationary ankle alone can hide rotation about the contact.
                        let joint = palette[index(foot)];
                        for offset in [Vec3::ZERO, Vec3::NEG_Z * 0.18, Vec3::X * 0.05] {
                            let point = rest(foot) + offset;
                            let slip = joint.transform_point3(point).distance(point);
                            assert!(slip < 1e-4, "{name} rig {i} frame {frame} {foot}: {slip} m");
                        }
                    }
                }
                let hand = posed("hand_l");
                if frame == 0 {
                    first[i] = hand;
                }
                if frame == 9 {
                    assert!(hand.distance(first[i]) > 0.1);
                }
                directions[i] = (hand - posed("lower_arm_l")).normalize();
                if !draw {
                    continue;
                }
                let y = 385 + i * 318;
                render(&mut sheet, x, y, *size, i, rest, |role, v| {
                    palette[index(role)].transform_point3(v)
                });
                assert!(target.clips.is_empty());
            }
            assert!(directions[0].dot(directions[1]) > 0.9999);
        }
    }
    sheet.push_str(
        r##"<text x="32" y="125" fill="#57ded2" font-size="15">A   /   30 Hz   ·   full rig</text>
    <text x="32" y="443" fill="#ffb56b" font-size="15">B   /   60 Hz   ·   compact rig</text></g></svg>"##,
    );
    if let Some(path) = std::env::var_os("AMPER_RETARGET_SHEET") {
        std::fs::write(path, sheet).unwrap();
    }
}

// Build rings in bind space, skin their vertices with the published joint palette,
// then depth-sort the shaded quads for an orthographic software render.
fn render(
    sheet: &mut String,
    x: usize,
    y: usize,
    size: f32,
    row: usize,
    rest: impl Fn(&str) -> Vec3,
    skin: impl Fn(&str, Vec3) -> Vec3,
) {
    let light = Vec3::new(-0.4, 0.8, -0.6).normalize();
    let view = glam::Quat::from_rotation_x(0.11) * glam::Quat::from_rotation_y(-0.43);
    let mut faces = Vec::new();
    let mut part = |joint: &str, tip: &str, start: Vec3, end: Vec3, radius: f32, color: Vec3| {
        let axis = (end - start).normalize();
        let u = axis.any_orthonormal_vector();
        let v = axis.cross(u);
        let vertex = |i: usize, j: usize| {
            let theta = i as f32 * std::f32::consts::TAU / 12.;
            let phi = j as f32 * std::f32::consts::PI / 8.;
            let t = (1. - phi.cos()) * 0.5;
            let offset = u * theta.cos() + v * theta.sin();
            let bind = start.lerp(end, t) + size * radius * phi.sin() * offset;
            let p = skin(joint, bind).lerp(skin(tip, bind), t);
            view * p
        };
        for i in 0..12 {
            for j in 0..8 {
                let quad = [
                    vertex(i, j),
                    vertex(i + 1, j),
                    vertex(i + 1, j + 1),
                    vertex(i, j + 1),
                ];
                let [a, b, c, d] = quad;
                let normal = (c - a).cross(d - b).normalize_or_zero();
                if normal.z >= 0. {
                    continue;
                }
                let rgb = (color * (0.48 + 0.52 * normal.dot(light).max(0.))).as_uvec3();
                faces.push(((a + b + c + d).z, quad, rgb));
            }
        }
    };
    parts(size, row, rest, &mut part);
    faces.sort_by(|a, b| b.0.total_cmp(&a.0));
    assert!(faces.len() > 500);
    writeln!(
        sheet,
        r##"<g transform="translate({x} {y})"><ellipse rx="65" ry="7" fill="#080f18"/>"##
    )
    .unwrap();
    for (_, vertices, rgb) in faces {
        let color = format!("#{:02x}{:02x}{:02x}", rgb.x, rgb.y, rgb.z);
        write!(
            sheet,
            r#"<polygon fill="{color}" stroke="{color}" stroke-width=".6" points=""#
        )
        .unwrap();
        for p in vertices {
            assert!(p.is_finite());
            write!(sheet, "{:.1},{:.1} ", p.x * 135., -p.y * 135.).unwrap();
        }
        sheet.push_str("\"/>\n");
    }
    sheet.push_str("</g>");
}

#[test]
fn existing_target_clip_keeps_its_palette() {
    let (source, [(mut target, _, _), _]) = fixtures::models();
    target.clips.push(amper_assets::Clip {
        name: "local".into(),
        fps: 30,
        sample_count: 2,
        duration: 1. / 30.,
        tracks: vec![amper_assets::BoneTrack {
            bone: 1,
            rotation: None,
            translation: Some(amper_assets::Track::Samples(vec![Vec3::Y, Vec3::Y * 1.25])),
        }],
    });
    let mut set = RetargetSet::new(&source, None).unwrap();
    let mut anim = Anim::with_capacity(2);
    let graph = anim.single_clip_graph("local");
    let [before, after] = [&target, set.bind(&target, None).unwrap()].map(|model| {
        let id = ModelId(model.clips.len() as u32);
        anim.register_model(id, model).unwrap();
        anim.add_rig(id, graph, &RigConfig::default())
    });
    let mut clocks = Timelines::new(2);
    let mut palettes = PaletteArena::new(2, 64);
    for frame in 0..4 {
        let time = FrameTime {
            index: frame,
            now: frame as f64 / 60.,
            dt: 1. / 60.,
            real_dt: 1. / 60.,
            fixed: true,
        };
        clocks.begin(time);
        anim.update(time, &clocks, &mut palettes);
        clocks.end_frame();
        assert_eq!(
            palettes.published_joints(before).unwrap().1,
            palettes.published_joints(after).unwrap().1
        );
    }
}

#[test]
fn shared_clip_memory() {
    let (source, targets) = fixtures::models();
    let mut set = RetargetSet::new(&source, None).unwrap();
    for (target, _, _) in targets {
        let mapped = set.bind(&target, None).unwrap();
        let measure = |n| {
            let mut anim = Anim::with_capacity(n);
            let graph = anim.single_clip_graph("walk");
            anim.register_model(ModelId(1), mapped).unwrap();
            for _ in 0..n {
                anim.add_rig(ModelId(1), graph, &RigConfig::default());
            }
            anim.presentation_copy_bytes()
        };
        let [one, many, more] = [1, 32, 63].map(measure);
        eprintln!(
            "presentation bytes N=1,32,63 {one} {many} {more}, marginal {}",
            (many - one) / 31
        );
        assert_eq!(many - one, more - many);
    }
}

#[test]
fn invalid_profiles_identify_the_source_or_target() {
    let (source, [(target, _, _), _]) = fixtures::models();
    let mut set = RetargetSet::new(&source, None).unwrap();
    let source_error = RetargetSet::new(&source, Some(b"{")).err().unwrap();
    assert!(source_error.to_string().contains("source"));
    let target_error = set.bind(&target, Some(b"{")).err().unwrap();
    assert!(target_error.to_string().contains("target"));
    assert!(set.bind(&target, None).is_ok());
}

#[test]
fn a_clip_collision_does_not_prevent_a_corrected_bind() {
    let (source, [(mut target, _, _), _]) = fixtures::models();
    let mut set = RetargetSet::new(&source, None).unwrap();
    target.clips.push(source.clips[1].clone());
    let error = set.bind(&target, None).err().unwrap().to_string();
    assert!(error.contains(&source.clips[1].name), "{error}");
    target.clips.pop();
    let mapped = set.bind(&target, None).unwrap();
    for clip in &source.clips {
        assert!(mapped.clip(&clip.name).is_some());
    }
}

#[test]
fn retarget_requires_source_animation() {
    let (mut source, _) = fixtures::models();
    source.clips.clear();
    let error = RetargetSet::new(&source, None).err().unwrap().to_string();
    assert!(error.contains("no clips"), "{error}");
}
