use super::*;
use amper_assets::{Material, Model, Texture, Vertex, material_file};
use glam::{Vec2, Vec4};

// The .mesh files are Blender loop vertices with tangent sign, followed by u16 indices.
pub fn mesh(bytes: &[u8]) -> Model {
    let count = u32::from_le_bytes(bytes[..4].try_into().unwrap()) as usize;
    let (data, faces) = bytes[4..].split_at(count * 48);
    let vertices = data
        .as_chunks::<48>()
        .0
        .iter()
        .map(|chunk| {
            let f: [f32; 12] = std::array::from_fn(|i| {
                f32::from_le_bytes(chunk[i * 4..i * 4 + 4].try_into().unwrap())
            });
            Vertex::with_tangent(
                Vec3::from_slice(&f),
                Vec3::from_slice(&f[3..]),
                Vec4::from_slice(&f[6..]),
                Vec2::from_slice(&f[10..]),
                [0; 4],
                [0; 4],
            )
        })
        .collect();
    primitives::model(
        vertices,
        faces
            .as_chunks::<2>()
            .0
            .iter()
            .map(|p| u16::from_le_bytes([p[0], p[1]]))
            .collect(),
    )
}

macro_rules! asset {
    ($file:expr) => {
        include_bytes!(concat!("../../../../examples/editor/finishes/", $file))
    };
}
macro_rules! library {
    ($($name:literal),*) => { &[$(($name,asset!(concat!($name,".material.json")) as &[u8])),*] };
}
pub const FINISHES: &[(&str, &[u8])] = library!(
    "enamel", "brushed", "chrome", "gold", "lacquer", "oak", "walnut", "stone", "concrete",
    "brick", "linen", "leather", "skin", "wax", "plastic", "glass", "water", "rubber", "ground",
    "grass"
);

pub fn finish(mut model: Model, name: &str) -> Result<Model, Error> {
    let doc = FINISHES
        .iter()
        .find(|pair| pair.0 == name)
        .ok_or("unknown finish")?
        .1;
    material_file::apply(&mut model, 0, 0, doc, |path, usage| {
        macro_rules! maps {
            ($($n:literal),*)=>{match path.to_str(){
                $(Some(concat!("finishes/",$n,".png"))=>asset!(concat!($n,".png")).as_slice(),
                Some(concat!("finishes/",$n,"-n.png"))=>asset!(concat!($n,"-n.png")).as_slice(),)*
                _=>return Err("missing finish map".into())
            }}
        }
        let bytes = maps!(
            "brushed", "oak", "walnut", "stone", "concrete", "brick", "linen", "leather", "skin",
            "water", "ground", "grass"
        );
        Texture::from_bytes(path.display().to_string(), usage, bytes)
    })?;
    Ok(model)
}

pub fn paint(mut model: Model, color: [f32; 3], roughness: f32, emission: f32) -> Model {
    model.materials.push(Material {
        shading: amper_assets::Shading::Pbr,
        base_color: [color[0], color[1], color[2], 1.],
        roughness,
        metallic: 0.,
        emissive: color,
        emissive_strength: emission,
        ..Default::default()
    });
    model.meshes[0].primitives[0].material = Some(0);
    model
}

pub fn put(scene: &mut Scene, id: u32, p: [f32; 3], size: [f32; 3]) {
    scene.mesh(
        ModelId(id),
        Affine3A::from_scale_rotation_translation(size.into(), Quat::IDENTITY, p.into()),
        &Look::default(),
    );
}

#[test]
fn load_library() -> Result<(), Error> {
    assert_eq!(FINISHES.len(), 20);
    for &(name, _) in FINISHES {
        let m = finish(mesh(include_bytes!("orb.mesh")), name)?;
        assert_eq!(m.materials[0].shading, amper_assets::Shading::Pbr);
        assert!(m.textures.iter().all(|t| !t.mips.is_empty()));
    }
    Ok(())
}

#[test]
fn sphere_seam_has_matching_normals_and_tangents() {
    let orb = mesh(include_bytes!("orb.mesh"));
    let vertices = &orb.meshes[0].primitives[0].vertices;
    for left in vertices.iter().filter(|v| v.uv[0] == 0) {
        let right = vertices
            .iter()
            .find(|v| v.uv == [u16::MAX, left.uv[1]])
            .unwrap();
        assert!(Vec3::from(left.position).distance(Vec3::from(right.position)) < 1e-5);
        assert_eq!(left.normal, right.normal);
        assert_eq!(left.tangent, right.tangent);
    }
}
