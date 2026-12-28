//! A drawn bust from simple shapes, to judge the stylised shading.

use amper_assets::{
    AlphaMode, Material, Mip, Model, Shading, Texture, TextureFormat, TextureRef, TextureUsage,
    Vertex, Wrap,
};
use amper_client::{
    app::InitCx,
    glam::{Affine3A, Quat, Vec2, Vec3},
    render::{FaceShadow, Look, ModelId, Scene, Stylised, primitives},
};
use std::f32::consts::{PI, TAU};

const FACE: ModelId = ModelId(0x40);
const HAIR: ModelId = ModelId(0x41);
const LOCK: ModelId = ModelId(0x42);
const EYE: ModelId = ModelId(0x43);
const COAT: ModelId = ModelId(0x44);
const SIDE: u32 = 256;

/// A closed grid: `u` runs to the right as seen from outside and `w` runs down.
fn grid(across: u16, down: u16, at: impl Fn(f32, f32) -> Vec3, uv: impl Fn(Vec3) -> Vec2) -> Model {
    let mut vertices = Vec::new();
    let mut indices = Vec::new();
    for j in 0..=down {
        for i in 0..=across {
            let u = f32::from(i) / f32::from(across);
            let w = 0.004 + 0.992 * f32::from(j) / f32::from(down);
            let e = 0.002;
            let right = at(u + e, w) - at(u - e, w);
            let along = at(u, w + e) - at(u, w - e);
            let p = at(u, w);
            vertices.push(Vertex::with_tangent(
                p,
                along.cross(right).normalize(),
                along.normalize().extend(1.),
                uv(p),
                [0; 4],
                [0; 4],
            ));
            if i < across && j < down {
                let a = j * (across + 1) + i;
                let b = a + across + 1;
                indices.extend([a, b, b + 1, a, b + 1, a + 1]);
            }
        }
    }
    primitives::model(vertices, indices)
}

/// A head that looks along +Z: round above, narrow at the chin, with a small nose.
fn head(u: f32, w: f32) -> Vec3 {
    let (sin, cos) = ((u - 0.5) * TAU).sin_cos();
    let (ring, y) = (w * PI).sin_cos();
    let chin = (-y).max(0.);
    let narrow = 1. - 0.42 * chin * chin;
    let mut p = Vec3::new(
        sin * ring * 0.78 * narrow,
        y,
        cos * ring * 0.86 * (1. - 0.2 * chin),
    );
    let nose = (-(p.x / 0.07).powi(2) - ((y + 0.22) / 0.13).powi(2)).exp();
    if cos > 0. {
        p.z += 0.11 * nose;
    }
    p
}

/// How far round the head the sun can go before each texel is in shadow, painted for a sun on
/// the side of +X. The nose shades the other cheek early.
fn face_map() -> Texture {
    let mut bytes = Vec::new();
    for j in 0..SIDE {
        for i in 0..SIDE {
            let x = i as f32 / SIDE as f32 * 2. - 1.;
            let y = 1. - j as f32 / SIDE as f32 * 2.;
            let mut far = 0.52 + 0.46 * x;
            let spot = |cx: f32, cy: f32, w: f32, h: f32| {
                (-((x - cx) / w).powi(2) - ((y - cy) / h).powi(2)).exp()
            };
            far -= 0.34 * spot(-0.1, -0.27, 0.07, 0.12);
            far -= 0.2 * spot(0., -0.95, 0.5, 0.2);
            bytes.push((255. * far) as u8);
            bytes.extend([0, 0, 255]);
        }
    }
    let mut map = Texture {
        name: "face shadow".into(),
        usage: TextureUsage::Data,
        format: TextureFormat::Rgba8,
        mips: vec![Mip {
            width: SIDE,
            height: SIDE,
            bytes,
        }],
    };
    map.generate_mips();
    map
}

fn finish(mut model: Model, name: &str, [r, g, b]: [f32; 3]) -> Model {
    let map = (name == "face").then(|| {
        model.textures.push(face_map());
        TextureRef {
            texture: 0,
            uv_set: 0,
            wrap: [Wrap::Clamp; 2],
            min_filter: None,
            mag_filter: None,
        }
    });
    model.materials.push(Material {
        name: name.into(),
        shading: Shading::Pbr,
        base_color: [r, g, b, 1.],
        alpha: AlphaMode::Opaque,
        metallic: 0.,
        roughness: 0.7,
        occlusion_texture: map,
        ..Default::default()
    });
    model.meshes[0].primitives[0].material = Some(0);
    model
}

pub fn register(cx: &mut InitCx<'_>, on: bool, ink: bool) {
    let ink = if ink { 1.5 } else { 0. };
    let flat = |_: Vec3| Vec2::ZERO;
    let front = |p: Vec3| Vec2::new(0.5 + 0.5 * p.x / 0.8, 0.5 - 0.5 * p.y);
    let cap = |u: f32, w: f32| {
        // The hair ends at the brow in front and in the neck behind.
        let ahead = ((u - 0.5) * TAU).cos();
        let p = head(u, w * (0.55 - 0.2 * ahead));
        p * 1.09 + Vec3::new(0., 0.02, -0.03)
    };
    let lock = |u: f32, w: f32| {
        let (sin, cos) = ((u - 0.5) * TAU).sin_cos();
        let thick = (1. - w).powf(0.7) * (w * 6.).min(1.);
        Vec3::new(
            0.15 * sin * thick,
            -w,
            0.06 * cos * thick + 0.16 * (w * PI).sin(),
        )
    };
    let coat = |u: f32, w: f32| {
        let (sin, cos) = ((u - 0.5) * TAU).sin_cos();
        let r = 0.3 + 0.95 * (w * 1.5).min(1.).powf(0.7);
        Vec3::new(sin * r, -1.6 * w, cos * r * 0.6)
    };
    let skin = [0.8, 0.46, 0.31];
    for (id, model, name, color) in [
        (FACE, grid(64, 48, head, front), "face", skin),
        (HAIR, grid(64, 32, cap, flat), "hair", [0.09, 0.05, 0.045]),
        (
            LOCK,
            grid(16, 20, lock, flat),
            "strands",
            [0.09, 0.05, 0.045],
        ),
        (EYE, primitives::sphere(24, 16), "eyes", [0.05, 0.03, 0.03]),
        (COAT, grid(64, 24, coat, flat), "coat", [0.12, 0.25, 0.33]),
    ] {
        cx.render.register_model(id, finish(model, name, color));
        if !on {
            continue;
        }
        cx.render.set_stylised(
            id,
            Stylised {
                rim_pixels: 1.5,
                ink_pixels: ink,
                ..Default::default()
            },
        );
        let face = Stylised {
            shadow: [0.74, 0.5, 0.47],
            face: Some(FaceShadow {
                right: Vec3::X,
                ..Default::default()
            }),
            ignore_casters: 1.5,
            ink_pixels: ink,
            ..Default::default()
        };
        let hair = Stylised {
            shadow: [0.5, 0.34, 0.4],
            ink_pixels: ink,
            rim_pixels: 1.5,
            band: [0.2, 0.11, 0.08],
            band_width: 0.07,
            band_shift: -0.3,
            ..Default::default()
        };
        let eyes = Stylised {
            unlit: true,
            ..Default::default()
        };
        cx.render.set_stylised_material(id, "face", face);
        // A line of light on a strand a few pixels wide only breaks into dots.
        let strands = Stylised {
            rim_pixels: 0.,
            ..hair
        };
        cx.render.set_stylised_material(id, "hair", hair);
        cx.render.set_stylised_material(id, "strands", strands);
        cx.render.set_stylised_material(id, "eyes", eyes);
    }
}

pub fn bust(s: &mut Scene, at: Vec3, yaw: f32) {
    let root = Affine3A::from_scale_rotation_translation(
        Vec3::splat(0.34),
        Quat::from_rotation_y(yaw),
        at,
    );
    let look = Look::default();
    s.mesh(FACE, root, &look);
    s.mesh(HAIR, root, &look);
    s.mesh(
        COAT,
        root * Affine3A::from_translation(Vec3::new(0., -0.8, -0.1)),
        &look,
    );
    for x in [-0.3, 0.3] {
        let eye = Vec3::new(x, -0.1, 0.79);
        s.mesh(
            EYE,
            root * Affine3A::from_scale_rotation_translation(
                Vec3::new(0.17, 0.26, 0.06),
                Quat::from_rotation_y(x),
                eye,
            ),
            &look,
        );
        let brow = Vec3::new(x * 1.05, 0.17, 0.79);
        s.mesh(
            EYE,
            root * Affine3A::from_scale_rotation_translation(
                Vec3::new(0.26, 0.05, 0.05),
                Quat::from_rotation_y(x) * Quat::from_rotation_z(-x * 0.4),
                brow,
            ),
            &look,
        );
    }
    for i in 0..15 {
        let a = i as f32 / 14. * 2. - 1.;
        let turn = a * 2.7;
        let long = if turn.abs() > 0.8 {
            1.6
        } else {
            0.66 + 0.1 * (i % 3) as f32
        };
        let from = Vec3::new(turn.sin() * 0.6, 0.66, turn.cos() * 0.66 - 0.02);
        s.mesh(
            LOCK,
            root * Affine3A::from_scale_rotation_translation(
                Vec3::new(1.5, long, 1.),
                Quat::from_rotation_y(turn) * Quat::from_rotation_z(0.12 * (i as f32 * 2.4).sin()),
                from,
            ),
            &look,
        );
    }
}
