use super::*;
use amper_assets::{Model, Vertex};
use amper_vfx::{Anchor, SpawnParams};
use glam::{Mat4, Vec2};

const DEPTH: f32 = 32.;
const PAGES: usize = 10;
struct Page {
    id: ModelId,
    key: Option<(i32, u16)>,
    scatter: Vec<(Vec3, f32, bool)>,
}
pub struct Valley {
    pages: Vec<Page>,
    grass: Model,
}

fn course(z: f32) -> f32 {
    13. * (0.051 * z).sin() + 5. * (0.117 * z).cos()
}
fn elevation(x: f32, z: f32) -> f32 {
    let d = (x - course(z)).abs();
    let bank = (d - 6.).max(0.);
    let ridge = 1.
        + 0.22 * (z * 0.091 + x * 0.037).sin()
        + 0.14 * (z * 0.17 - x * 0.09).cos()
        + 0.07 * (0.5 * x + 0.41 * z).sin();
    -0.95 + bank.min(5.) * 0.38 + bank.powf(1.34) * 0.068 * ridge
}

// Each strip has the same edge samples. LOD only changes the number of rows.
fn terrain(key: i32, rows: u16, grass: &Model) -> Model {
    const WIDTH: u16 = 144;
    let mut vertices = Vec::new();
    let mut indices = Vec::new();
    for j in 0..=rows {
        for i in 0..=WIDTH {
            let uv = Vec2::new(i as f32 / WIDTH as f32, j as f32 / rows as f32);
            let x = 216. * (uv.x - 0.5);
            let z = DEPTH * (key as f32 + uv.y);
            let dx = elevation(x + 0.5, z) - elevation(x - 0.5, z);
            let dz = elevation(x, z + 0.5) - elevation(x, z - 0.5);
            vertices.push(Vertex::with_tangent(
                Vec3::new(x, elevation(x, z), z),
                Vec3::new(-dx, 1., -dz).normalize(),
                Vec3::new(1., dx, 0.).normalize().extend(-1.),
                uv,
                [0; 4],
                [0; 4],
            ));
            if j < rows && i < WIDTH {
                let a = j * (WIDTH + 1) + i;
                let b = a + WIDTH + 1;
                indices.extend([a, b, a + 1, a + 1, b, b + 1]);
            }
        }
    }
    let mut model = primitives::model(vertices, indices);
    model.textures.clone_from(&grass.textures);
    model.materials.clone_from(&grass.materials);
    let p = &mut model.meshes[0].primitives[0];
    p.material = Some(0);
    p.uv_scale = [27., 4.];
    model
}

fn scatter(key: i32) -> Vec<(Vec3, f32, bool)> {
    let mut seed = (key as u32).wrapping_mul(937);
    let mut unit = || {
        seed = seed.wrapping_mul(1664525).wrapping_add(1013904223);
        (seed >> 8) as f32 / 16777216.
    };
    (0..285)
        .map(|i| {
            let z = DEPTH * (key as f32 + unit());
            let side = if unit() < 0.5 { -1. } else { 1. };
            if i >= 245 {
                let x = course(z) + side * (7.8 + unit() * 0.74);
                return (
                    Vec3::new(x, elevation(x, z) - 0.06, z),
                    0.23 + unit() * 0.62,
                    true,
                );
            }
            let rock = unit() < 0.33;
            let x = course(z) + side * (if rock { 7. } else { 10. } + unit().powi(2) * 66.);
            let scale = 0.44 + unit() * if rock { 2.1 } else { 1.75 };
            (Vec3::new(x, elevation(x, z) - 0.14, z), scale, rock)
        })
        .filter(|(p, scale, _)| ((p.x - course(p.z)).abs() - 9.6).abs() > scale + 0.32)
        .collect()
}

impl Valley {
    pub fn new(cx: &mut InitCx<'_>) -> Result<Self, Error> {
        let r = &mut *cx.render;
        r.draw_distance = Some(240.);
        r.fog = Some(amper_render::FogSettings {
            density: 0.006,
            height_falloff: 0.042,
            distance: 200.,
            ambient: Vec3::new(0.08, 0.09, 0.16),
            ..Default::default()
        });
        r.post.bloom = Some(Default::default());
        let needles = [0.044, 0.164, 0.118];
        r.register_model(
            ModelId(300),
            paint(mesh(include_bytes!("fir.mesh")), needles, 0.87, 0.),
        );
        r.register_model(
            ModelId(301),
            paint(mesh(include_bytes!("distant.mesh")), needles, 0.9, 0.),
        );
        r.register_model(
            ModelId(302),
            finish(mesh(include_bytes!("basalt.mesh")), "stone")?,
        );
        let mut water = finish(primitives::quad(), "water")?;
        water.meshes[0].primitives[0].uv_scale = [6., 52.];
        r.register_model(ModelId(303), water);
        r.register_model(
            ModelId(304),
            paint(primitives::cylinder(10), [1., 0.4, 0.06], 0.41, 14.),
        );
        r.set_emissive_material(ModelId(304));
        r.register_model(
            ModelId(305),
            paint(primitives::cylinder(7), [0.084, 0.041, 0.016], 0.89, 0.),
        );
        cx.vfx.load_recipes(&DataPath::from_bytes(
            "embers.json",
            &include_bytes!("embers.json")[..],
            0,
        ))?;
        let mut pages = Vec::new();
        for _ in 0..PAGES {
            pages.push(Page {
                id: cx.assets.reserve_terrain()?,
                key: None,
                scatter: Vec::new(),
            });
        }
        Ok(Self {
            pages,
            grass: finish(primitives::plane(), "grass")?,
        })
    }

    pub fn draw(&mut self, cx: &mut PresentCx<'_>, t: f32) -> (Vec3, Vec3, f32) {
        let z = 184. - (t * 12.) % 384.;
        let eye = Vec3::new(course(z), 8.5 + 2. * (0.48 * t).sin(), z);
        let s = &mut *cx.scene;
        let last = (z / DEPTH).floor() as i32 + 1;
        for key in last - PAGES as i32 + 1..=last {
            let page = &mut self.pages[key.rem_euclid(PAGES as i32) as usize];
            let rows = match last - key {
                0..=2 => 32,
                3..=4 => 16,
                _ => 8,
            };
            if page.key != Some((key, rows)) {
                cx.assets
                    .publish_terrain(page.id, terrain(key, rows, &self.grass));
                if page.key.map(|k| k.0) != Some(key) {
                    page.scatter = scatter(key);
                }
                page.key = Some((key, rows));
            }
            s.mesh(page.id, Affine3A::IDENTITY, &Look::default());
            for &(p, a, rock) in &page.scatter {
                let distance = 88. + 8. * (p.z + p.x).sin();
                let far = eye.distance_squared(p) > distance * distance;
                let (id, scale) = if rock {
                    (302, [a; 3])
                } else if far {
                    (301, [a; 3])
                } else {
                    (300, [a; 3])
                };
                let rotation = Quat::from_rotation_y(p.x * 2.17 + p.z * 3.09);
                s.mesh(
                    ModelId(id),
                    Affine3A::from_scale_rotation_translation(scale.into(), rotation, p),
                    &Look::default(),
                );
                if rock && !far {
                    s.occluders.cuboid(Mat4::from_scale_rotation_translation(
                        Vec3::splat(0.48 * a),
                        rotation,
                        p,
                    ));
                } else if !rock && !far {
                    put(s, 305, p.into(), [0.16 * a, 0.96 * a, 0.16 * a]);
                }
            }
        }
        s.mesh(
            ModelId(303),
            Affine3A::from_scale_rotation_translation(
                Vec3::new(60., 640., 1.),
                Quat::from_rotation_x(-std::f32::consts::FRAC_PI_2),
                Vec3::new(0., 0., -100. + 0.38 * t.rem_euclid(32.)),
            ),
            &Look::default(),
        );
        let first = (z / 4.).floor() as i32;
        for i in first - 49..=first {
            for side in [-1., 1.] {
                let depth = 4. * i as f32 + side;
                let x = course(depth) + side * 9.6;
                let y = elevation(x, depth);
                put(s, 305, [x, y - 0.25, depth], [0.13, 1.45, 0.13]);
                put(s, 304, [x, y + 1.2, depth], [0.36, 0.49, 0.36]);
                for cap in [1.14, 1.69] {
                    put(s, 305, [x, y + cap, depth], [0.47, 0.065, 0.47]);
                }
                let flicker = (t * 3. + depth).sin();
                s.light(light(
                    [x, y + 1.42, depth],
                    [1., 0.32, 0.055],
                    (18.5 + 2. * flicker) / (1. + 0.026 * (z - depth).abs()),
                    6.,
                ));
            }
        }
        if cx.time.index.is_multiple_of(18) {
            for (offset, side) in [(3, -1.), (4, 1.), (6, -1.), (8, 1.)] {
                let bank = 4. * (first - offset) as f32 + side;
                let x = course(bank) + side * 9.6;
                let recipe = cx.vfx.recipe("embers").unwrap();
                cx.vfx.spawn(
                    recipe,
                    Anchor::Point(Vec3::new(x, elevation(x, bank) + 1.85, bank)),
                    &SpawnParams {
                        seed: cx.time.index as u32 ^ bank.to_bits().rotate_left(13),
                        ..Default::default()
                    },
                );
            }
        }
        (eye, Vec3::new(course(z - 25.), 5.2, z - 25.), 1.03)
    }
}

#[test]
fn strip_edges_match() -> Result<(), Error> {
    let m = finish(primitives::plane(), "grass")?;
    let a = terrain(-1, 32, &m);
    let b = terrain(0, 8, &m);
    let a = &a.meshes[0].primitives[0].vertices;
    let b = &b.meshes[0].primitives[0].vertices;
    for (u, v) in a[a.len() - 145..].iter().zip(b) {
        assert_eq!(u.position, v.position);
    }
    Ok(())
}
