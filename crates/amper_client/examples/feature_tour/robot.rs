//! Rigid parts on a small skeleton. All three clips share a one-second cycle.
use amper_client::{
    assets::{AlphaMode, Bone, BoneTrack, Clip, Material, Mesh, Model, Skin, Track, Trs},
    glam::{Mat4, Quat, Vec3},
    render::primitives,
};
use std::f32::consts::TAU;

fn paint(base_color: [f32; 4]) -> Material {
    Material {
        shading: Default::default(),
        name: String::new(),
        base_color,
        metallic: 0.,
        roughness: 1.,
        emissive: [0.; 3],
        emissive_strength: 0.,
        alpha: AlphaMode::Opaque,
        double_sided: false,
        base_color_texture: None,
        metallic_roughness_texture: None,
        normal_texture: None,
        lobes: Default::default(),
        normal_scale: 1.,
        occlusion_texture: None,
        occlusion_strength: 1.,
        emissive_texture: None,
    }
}

pub fn model() -> Model {
    let mut bones = Vec::new();
    let mut parts = Vec::new();
    let mut origins = Vec::<Vec3>::new();
    // Supply bind positions in model space, then store local offsets on bones.
    let mut bone = |name: &str, parent: Option<u32>, at: Vec3| {
        let translation = at - parent.map_or(Vec3::ZERO, |p| origins[p as usize]);
        origins.push(at);
        bones.push(Bone {
            name: name.into(),
            parent,
            rest: Trs {
                translation,
                rotation: Quat::IDENTITY,
                scale: Vec3::ONE,
            },
        });
        (bones.len() - 1) as u32
    };
    let mut part = |joint: u32, material, at: Vec3, radius, half| {
        let mut shape = primitives::capsule(radius, half, 24, 6);
        let mut p = shape.meshes[0].primitives.remove(0);
        let offset = at - Vec3::Y * (radius + half);
        for v in &mut p.vertices {
            v.position = (Vec3::from_array(v.position) + offset).to_array();
            v.joints = [joint as u8, 0, 0, 0];
            v.weights = [255, 0, 0, 0];
        }
        p.bounds.min += offset;
        p.bounds.max += offset;
        p.material = Some(material);
        parts.push(p);
    };
    let root = bone("root", None, Vec3::ZERO);
    let hips = bone("pelvis", Some(root), Vec3::Y * 0.84);
    let spine = bone("spine_01", Some(hips), Vec3::Y * 1.05);
    let head = bone("head", Some(spine), Vec3::Y * 1.58);
    part(hips, 1, Vec3::Y * 0.88, 0.24, 0.);
    part(spine, 0, Vec3::Y * 1.14, 0.29, 0.04);
    part(head, 0, Vec3::Y * 1.68, 0.36, 0.);
    part(head, 1, Vec3::new(0., 1.67, 0.15), 0.28, 0.);
    let mut thighs = Vec::new();
    for (side, x) in [("l", -0.17), ("r", 0.17)] {
        let at = |y, z| Vec3::new(x, y, z);
        let thigh = bone(&format!("thigh_{side}"), Some(hips), at(0.84, 0.));
        let knee = bone(&format!("calf_{side}"), Some(thigh), at(0.49, 0.08));
        let foot = bone(&format!("foot_{side}"), Some(knee), at(0.14, 0.));
        bone(&format!("ball_{side}"), Some(foot), at(0.04, 0.13));
        thighs.push(thigh);
        part(thigh, 1, at(0.67, 0.04), 0.093, 0.14);
        part(knee, 0, at(0.33, 0.04), 0.11, 0.1);
        part(foot, 1, at(0.14, 0.06), 0.14, 0.);
        part(spine, 1, Vec3::new(x * 2.2, 1.08, 0.), 0.095, 0.14);
        part(spine, 0, Vec3::new(x * 2.2, 0.89, 0.), 0.12, 0.);
        part(head, 2, Vec3::new(x * 0.61, 1.7, 0.40), 0.045, 0.035);
    }
    let joints = Skin::inverse_binds_from_bones(&bones);
    Model {
        meshes: vec![Mesh {
            name: "robot".into(),
            lod: 0,
            transform: Mat4::IDENTITY,
            skinned: true,
            primitives: parts,
        }],
        materials: vec![
            paint([0.12, 0.62, 0.83, 1.]),
            paint([0.035, 0.08, 0.17, 1.]),
            paint([1., 0.83, 0.28, 1.]),
        ],
        skin: Some(Skin {
            bones,
            joints,
            sockets: vec![],
        }),
        clips: [("rest", 0.), ("left_step", -1.), ("right_step", 1.)]
            .map(|(name, dir)| cycle(name, dir, &thighs))
            .into(),
        ..Default::default()
    }
}

fn cycle(name: &str, dir: f32, thighs: &[u32]) -> Clip {
    let times = (0..=30).map(|i| i as f32 / 30.);
    let mut tracks = vec![BoneTrack {
        bone: 0,
        rotation: None,
        translation: Some(Track::Samples(
            times.clone().map(|t| Vec3::X * dir * t).collect(),
        )),
    }];
    for (&bone, sign) in thighs.iter().zip([-1., 1.]) {
        let swing = times
            .clone()
            .map(|t| Quat::from_rotation_z(sign * dir * 0.16 * (TAU * t).sin()));
        tracks.push(BoneTrack {
            bone,
            translation: None,
            rotation: Some(Track::Samples(swing.collect())),
        });
    }
    Clip {
        name: name.into(),
        fps: 30,
        duration: 1.,
        sample_count: 31,
        tracks,
    }
}
