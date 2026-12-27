//! Meshes built in code and two materials to draw them with, for a game that has no art yet.
//!
//! Every shape is a [`Model`] for [`RenderSetup::register_model`](crate::RenderSetup::register_model).
//! Solids stand on the ground plane (y = 0) around the Y axis; flat shapes lie on it facing up.
//! [`lit_material`] and [`unlit_material`] go to
//! [`RenderSetup::set_material_module`](crate::RenderSetup::set_material_module) and colour each
//! instance with [`Look::color`](crate::Look::color).

use crate::{MaterialModule, MaterialPass, MaterialPhase};
use amper_assets::{Bounds, Indices, Mesh, Model, Primitive, Vertex};
use amper_client_core::Rgb;
use glam::{Mat4, Vec2Swizzles, Vec3};
use std::f32::consts::{FRAC_PI_2, FRAC_PI_4, PI, SQRT_2, TAU};

const WGSL: &str = include_str!("../shaders/primitives.wgsl");

/// A vertex at `position` with `normal`, which the engine's vertex format stores
/// octahedron-encoded. A zero normal points up.
pub fn vertex(position: Vec3, normal: Vec3) -> Vertex {
    let normal = if normal == Vec3::ZERO {
        Vec3::Y
    } else {
        normal
    };
    let mut oct = normal.truncate() / normal.abs().element_sum();
    if normal.z < 0.0 {
        oct = (1.0 - oct.yx().abs()) * oct.signum();
    }
    Vertex {
        position: position.to_array(),
        normal: (oct * 32767.0).to_array().map(|v| v as i16),
        tangent: [32766, 0],
        uv: [0; 2],
        joints: [0; 4],
        weights: [0; 4],
    }
}

/// One unskinned mesh from a triangle list, with its bounds.
pub fn model(vertices: Vec<Vertex>, indices: Vec<u16>) -> Model {
    indexed(vertices, Indices::U16(indices))
}

/// As [`model`], with indices of 32 bits where the vertices need them. Index 65,535 needs them too:
/// WebGL 2 always takes it in 16 bits as the end of a strip.
fn wide_model(vertices: Vec<Vertex>, indices: Vec<u32>) -> Model {
    let indices = if vertices.len() < 1 << 16 {
        Indices::U16(indices.into_iter().map(|index| index as u16).collect())
    } else {
        Indices::U32(indices)
    };
    indexed(vertices, indices)
}

fn indexed(vertices: Vec<Vertex>, indices: Indices) -> Model {
    let mut bounds = Bounds {
        min: Vec3::splat(f32::INFINITY),
        max: Vec3::splat(f32::NEG_INFINITY),
    };
    if vertices.is_empty() {
        bounds = Bounds {
            min: Vec3::ZERO,
            max: Vec3::ZERO,
        };
    }
    for vertex in &vertices {
        let point = Vec3::from_array(vertex.position);
        bounds.min = bounds.min.min(point);
        bounds.max = bounds.max.max(point);
    }
    Model {
        meshes: vec![Mesh {
            name: String::new(),
            lod: 0,
            transform: Mat4::IDENTITY,
            skinned: false,
            primitives: vec![Primitive {
                material: None,
                bounds,
                vertices,
                indices,
                uv_scale: [1.0; 2],
                uv_offset: [0.0; 2],
                uv1: None,
                colors: Vec::new(),
            }],
        }],
        ..Model::default()
    }
}

/// A square on the ground, one unit across, centred on the origin.
pub fn plane() -> Model {
    let corners = [(-0.5, -0.5), (-0.5, 0.5), (0.5, -0.5), (0.5, 0.5)];
    let vertices = corners.map(|(x, z)| vertex(Vec3::new(x, 0.0, z), Vec3::Y));
    model(vertices.to_vec(), vec![0, 1, 2, 2, 1, 3])
}

/// A square standing in the XY plane, one unit across, centred on the origin and facing +Z:
/// the shape [`Scene::billboard`](crate::Scene::billboard) turns to the camera. Its texture
/// coordinates run from (0, 0) at the top left to (1, 1) at the bottom right.
pub fn quad() -> Model {
    let corners = [(-0.5, -0.5), (0.5, -0.5), (0.5, 0.5), (-0.5, 0.5)];
    let vertices = corners.map(|(x, y)| {
        let mut vertex = vertex(Vec3::new(x, y, 0.0), Vec3::Z);
        vertex.uv = [x + 0.5, 0.5 - y].map(|part: f32| (part * 65535.0) as u16);
        vertex
    });
    model(vertices.to_vec(), vec![0, 1, 2, 0, 2, 3])
}

/// A disc on the ground, one unit across, with `sides` edges. `inner` (a fraction of the
/// radius, below 1) cuts a hole to leave a ring; 0 leaves the disc whole.
pub fn disc(sides: u16, inner: f32) -> Model {
    let sides = sides.max(3);
    let mut vertices = Vec::new();
    let mut indices = Vec::new();
    for side in 0..=sides {
        let (sin, cos) = (f32::from(side) / f32::from(sides) * TAU).sin_cos();
        let rim = Vec3::new(cos * 0.5, 0.0, sin * 0.5);
        vertices.push(vertex(rim * inner.clamp(0.0, 1.0), Vec3::Y));
        vertices.push(vertex(rim, Vec3::Y));
        if side < sides {
            let a = u32::from(side) * 2;
            indices.extend([a, a + 1, a + 2, a + 2, a + 1, a + 3]);
        }
    }
    wide_model(vertices, indices)
}

/// A flat-shaded solid of revolution: `profile` is (height, radius) pairs from the base up,
/// spun in `sides` steps. Each face has its own normal, so edges stay crisp, and an end with
/// a radius is capped.
pub fn lathe(sides: u16, profile: &[(f32, f32)]) -> Model {
    faceted(sides.max(3), profile, 0.0, 1.0)
}

/// A box one unit wide, deep and tall.
pub fn cuboid() -> Model {
    // A four-sided prism, turned so its faces look along the axes and widened to span a unit.
    faceted(4, &[(0.0, 0.5), (1.0, 0.5)], FRAC_PI_4, SQRT_2)
}

/// A prism one unit tall and one across, with `sides` flat faces.
pub fn cylinder(sides: u16) -> Model {
    lathe(sides, &[(0.0, 0.5), (1.0, 0.5)])
}

/// A pyramid one unit tall and one across at its base, with `sides` flat faces.
pub fn cone(sides: u16) -> Model {
    lathe(sides, &[(0.0, 0.5), (1.0, 0.0)])
}

fn faceted(sides: u16, profile: &[(f32, f32)], turn: f32, stretch: f32) -> Model {
    let mut vertices = Vec::new();
    let mut indices = Vec::new();
    let corner = |side: u16, y: f32, radius: f32| {
        let (sin, cos) = (f32::from(side) / f32::from(sides) * TAU + turn).sin_cos();
        Vec3::new(cos * radius * stretch, y, sin * radius * stretch)
    };
    let mut face = |points: [Vec3; 4]| {
        let mut normal = (points[1] - points[0]).cross(points[3] - points[0]);
        if normal.length_squared() < 1e-10 {
            // A face that closes to a point at its first corner is a triangle: take the normal
            // from its other two edges.
            normal = (points[2] - points[1]).cross(points[0] - points[1]);
        }
        let normal = normal.normalize_or_zero();
        let base = vertices.len() as u32;
        vertices.extend(points.map(|point| vertex(point, normal)));
        indices.extend([0, 1, 2, 0, 2, 3].map(|i| base + i));
    };
    let (Some(&first), Some(&last)) = (profile.first(), profile.last()) else {
        return wide_model(vertices, indices);
    };
    for side in 0..sides {
        for pair in profile.windows(2) {
            let ((y0, r0), (y1, r1)) = (pair[0], pair[1]);
            face([
                corner(side, y0, r0),
                corner(side, y1, r1),
                corner(side + 1, y1, r1),
                corner(side + 1, y0, r0),
            ]);
        }
        for (top, (y, radius)) in [(false, first), (true, last)] {
            if radius > 0.0 {
                let centre = Vec3::Y * y;
                let (a, b) = (corner(side, y, radius), corner(side + 1, y, radius));
                // Wound so the cap's normal points away from the solid.
                face(if top {
                    [centre, b, a, centre]
                } else {
                    [centre, a, b, centre]
                });
            }
        }
    }
    wide_model(vertices, indices)
}

/// A smooth sphere one unit across, resting on the ground, with `sides` segments around and
/// `rings` from pole to pole.
pub fn sphere(sides: u16, rings: u16) -> Model {
    sphere_radius(0.5, sides, rings)
}

/// A smooth sphere of `radius` (twice as wide across), resting on the ground with its centre
/// `radius` above it, with `sides` segments around and `rings` from pole to pole.
pub fn sphere_radius(radius: f32, sides: u16, rings: u16) -> Model {
    let (sides, rings) = (sides.max(3), rings.max(2));
    let mut vertices = Vec::new();
    let mut indices = Vec::new();
    for ring in 0..=rings {
        let (y, radial) = ((f32::from(ring) / f32::from(rings) - 0.5) * PI).sin_cos();
        for side in 0..=sides {
            let (sin, cos) = (f32::from(side) / f32::from(sides) * TAU).sin_cos();
            let normal = Vec3::new(cos * radial, y, sin * radial);
            vertices.push(vertex(normal * radius + Vec3::Y * radius, normal));
            if ring < rings && side < sides {
                let row = u32::from(sides) + 1;
                let a = u32::from(ring) * row + u32::from(side);
                let b = a + row;
                indices.extend([a, b, a + 1, a + 1, b, b + 1]);
            }
        }
    }
    wide_model(vertices, indices)
}

/// A smooth capsule standing on the ground: a cylinder of `radius` and twice `half_height`
/// between two hemispheres, with `sides` segments around and `rings` in each hemisphere.
pub fn capsule(radius: f32, half_height: f32, sides: u16, rings: u16) -> Model {
    let (sides, rings) = (sides.max(3), rings.max(1));
    let mut vertices = Vec::new();
    let mut indices = Vec::new();
    let (sides, rings) = (u32::from(sides), u32::from(rings));
    for ring in 0..=2 * rings + 1 {
        let top = ring > rings;
        let latitude = if top {
            (ring - rings - 1) as f32 / rings as f32 * FRAC_PI_2
        } else {
            (ring as f32 / rings as f32 - 1.0) * FRAC_PI_2
        };
        let (y, radial) = latitude.sin_cos();
        let center = if top {
            radius + 2.0 * half_height
        } else {
            radius
        };
        for side in 0..sides {
            let (sin, cos) = (side as f32 / sides as f32 * TAU).sin_cos();
            let normal = Vec3::new(cos * radial, y, sin * radial);
            vertices.push(vertex(normal * radius + Vec3::Y * center, normal));
            if ring > 0 {
                let a = (ring - 1) * sides + side;
                let b = (ring - 1) * sides + (side + 1) % sides;
                indices.extend_from_slice(&[a, a + sides, b, b, a + sides, b + sides]);
            }
        }
    }
    wide_model(vertices, indices)
}

/// The colours [`lit_material_with`] and [`unlit_material_with`] bake into a material. An
/// instance's [`Look`](crate::Look) says how much of each shows; the colours themselves are
/// the material's, because an instance carries amounts only.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Accents {
    /// What [`Look::flash`](crate::Look::flash) mixes the surface towards.
    pub flash: Rgb,
    /// The light [`Look::rim`](crate::Look::rim) puts on edges that turn away from the eye.
    pub rim: Rgb,
    /// The glow along the edge [`Look::dissolve`](crate::Look::dissolve) is eating.
    pub dissolve_edge: Rgb,
}

impl Default for Accents {
    fn default() -> Self {
        Self {
            flash: [1.0; 3],
            rim: [1.0; 3],
            dissolve_edge: [1.0; 3],
        }
    }
}

/// The default lit material: a matte surface in the instance's [`Look::color`](crate::Look::color)
/// colour under the frame's lighting ([`RenderSetup::set_lighting`](crate::RenderSetup::set_lighting)
/// or a frame's [`LightingFrame`](crate::LightingFrame): ambient, sun, extra directional lights and
/// point lights). It draws both faces and casts no shadow. The rest of the instance's
/// [`Look`](crate::Look) works on it:
///
/// - `flash` mixes towards `flash` after lighting, so it reads on a shaded side too.
/// - `rim` lights the edges that turn away from the eye, in [`Accents::rim`] (white here).
/// - `dissolve` eats the surface away from 0 (whole) to 1 (gone) in a noise anchored to the
///   world, glowing along the eaten edge in [`Accents::dissolve_edge`] (white here). The
///   depth passes leave the same holes.
/// - `pulse` adds the surface's own colour as light, breathing once a second.
///
/// `opacity` and `silhouette` do nothing: the material is opaque. `Look::flash_color`,
/// `rim_color` and `dissolve_edge` are not read either, because an instance carries the four
/// amounts and no colours: set them here, per material.
///
/// Use [`lit_material_shadowed`] to cast shadows. A custom module can add a depth-only
/// pass with `MaterialPass::new(MaterialPhase::Shadow, "shadow_vertex", None)`. A large slab
/// that samples the shadow map can darken along its own lip. Omit its shadow pass if it
/// only needs to receive shadows.
pub fn lit_material(flash: Rgb) -> MaterialModule {
    lit_material_with(Accents {
        flash,
        ..Accents::default()
    })
}

/// [`lit_material`] with its rim and dissolve colours chosen.
pub fn lit_material_with(accents: Accents) -> MaterialModule {
    material("primitive lit", "primitive_lit", accents)
}

/// [`lit_material`] with a two-sided, depth-only shadow pass.
///
/// The shadow covers the full mesh, including any areas hidden by dissolve. To receive
/// shadows, a surface needs a material that calls the shared WGSL `shadow_visibility` helper.
pub fn lit_material_shadowed(flash: Rgb) -> MaterialModule {
    let mut module = lit_material(flash);
    let mut shadow = MaterialPass::new(MaterialPhase::Shadow, "shadow_vertex", None);
    shadow.cull = None;
    module.passes.push(shadow);
    module
}

/// The default unlit material: the instance's [`Look::color`](crate::Look::color) as it
/// is, for marks on the ground. `flash`, `dissolve` and `pulse` work as on [`lit_material`];
/// `rim` does nothing, a flat mark having no edge to light.
pub fn unlit_material(flash: Rgb) -> MaterialModule {
    unlit_material_with(Accents {
        flash,
        ..Accents::default()
    })
}

/// [`unlit_material`] with its dissolve colour chosen.
pub fn unlit_material_with(accents: Accents) -> MaterialModule {
    material("primitive unlit", "primitive_unlit", accents)
}

fn material(label: &str, fragment: &'static str, accents: Accents) -> MaterialModule {
    // The shapes are closed or flat, and a game may mirror them: draw both faces.
    let two_sided = |phase, fragment| {
        let mut pass = MaterialPass::new(phase, "mesh_vertex", Some(fragment));
        pass.cull = None;
        pass
    };
    // The depth passes the engine would derive, with the dissolve's holes in them.
    let mut depth_normals = two_sided(MaterialPhase::DepthNormals, "primitive_depth_normals");
    depth_normals.depth_write = true;
    let mut source = WGSL.to_owned();
    for (name, color) in [
        ("FLASH", accents.flash),
        ("RIM", accents.rim),
        ("EDGE", accents.dissolve_edge),
    ] {
        for (channel, value) in ["R", "G", "B"].into_iter().zip(color) {
            source = source.replace(&format!("{name}_{channel}"), &format!("{value:?}"));
        }
    }
    MaterialModule {
        label: label.into(),
        source: source.into(),
        passes: vec![
            two_sided(MaterialPhase::Opaque, fragment),
            two_sided(MaterialPhase::SceneDepth, "primitive_depth_color"),
            depth_normals,
        ],
        textures: Vec::new(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The normal a vertex decodes to in the shader (`oct_decode`).
    fn normal(vertex: &Vertex) -> Vec3 {
        let [x, y] = vertex.normal.map(|v| f32::from(v) / 32767.0);
        let z = 1.0 - x.abs() - y.abs();
        if z < 0.0 {
            Vec3::new(
                (1.0 - y.abs()) * x.signum(),
                (1.0 - x.abs()) * y.signum(),
                z,
            )
        } else {
            Vec3::new(x, y, z)
        }
        .normalize()
    }

    fn primitive(model: &Model) -> &Primitive {
        &model.meshes[0].primitives[0]
    }

    fn triangles(model: &Model) -> Vec<[usize; 3]> {
        let Indices::U16(indices) = &primitive(model).indices else {
            panic!("primitives index with u16");
        };
        assert_eq!(indices.len() % 3, 0);
        let count = primitive(model).vertices.len();
        indices
            .chunks(3)
            .map(|triangle| {
                let triangle = [triangle[0], triangle[1], triangle[2]].map(usize::from);
                assert!(triangle.iter().all(|&index| index < count));
                triangle
            })
            .collect()
    }

    #[test]
    fn a_vertex_normal_survives_the_octahedral_encoding() {
        for wanted in [
            Vec3::Y,
            Vec3::NEG_Y,
            Vec3::X,
            Vec3::NEG_Z,
            Vec3::new(0.3, -0.5, 0.8).normalize(),
            Vec3::new(-0.6, 0.2, -0.7).normalize(),
        ] {
            let decoded = normal(&vertex(Vec3::ZERO, wanted));
            assert!(
                decoded.distance(wanted) < 1e-3,
                "{wanted} decoded to {decoded}"
            );
        }
        assert_eq!(normal(&vertex(Vec3::ZERO, Vec3::ZERO)), Vec3::Y);
    }

    #[test]
    fn solids_stand_on_the_ground_one_unit_across() {
        let unit = (Vec3::new(-0.5, 0.0, -0.5), Vec3::new(0.5, 1.0, 0.5));
        for (name, model) in [
            ("cuboid", cuboid()),
            ("cylinder", cylinder(16)),
            ("cone", cone(4)),
            ("sphere", sphere(16, 8)),
        ] {
            let bounds = primitive(&model).bounds;
            assert!(
                bounds.min.distance(unit.0) < 1e-5 && bounds.max.distance(unit.1) < 1e-5,
                "{name}: {bounds:?}"
            );
            assert!(!triangles(&model).is_empty());
        }
        let capsule = capsule(0.34, 0.28, 24, 6);
        let bounds = primitive(&capsule).bounds;
        assert!(bounds.min.distance(Vec3::new(-0.34, 0.0, -0.34)) < 1e-5);
        assert!(bounds.max.distance(Vec3::new(0.34, 1.24, 0.34)) < 1e-5);
        triangles(&capsule);
        for flat in [plane(), disc(32, 0.0), disc(32, 0.86)] {
            let bounds = primitive(&flat).bounds;
            assert!(bounds.min.distance(Vec3::new(-0.5, 0.0, -0.5)) < 1e-5);
            assert!(bounds.max.distance(Vec3::new(0.5, 0.0, 0.5)) < 1e-5);
            triangles(&flat);
        }
    }

    #[test]
    fn sphere_radius_scales_the_unit_sphere() {
        let radius = 0.16;
        let bounds = primitive(&sphere_radius(radius, 16, 8)).bounds;
        assert!(bounds.min.distance(Vec3::new(-radius, 0.0, -radius)) < 1e-5);
        assert!(bounds.max.distance(Vec3::new(radius, 2.0 * radius, radius)) < 1e-5);
        // `sphere` is the same mesh at radius 0.5.
        assert_eq!(
            primitive(&sphere_radius(0.5, 16, 8)),
            primitive(&sphere(16, 8))
        );
    }

    #[test]
    fn meshes_with_more_vertices_than_16_bits_count_keep_their_triangles() {
        // 16 bits hold every index up to 65,534; WebGL 2 keeps 65,535 for itself.
        for (model, last) in [
            (sphere(254, 255), 65_279),
            (sphere(255, 255), 65_535),
            (sphere(256, 256), 66_048),
            (capsule(0.5, 0.5, 256, 128), 66_047),
            (disc(40_000, 0.5), 80_001),
            (lathe(16_384, &[(0.0, 0.5), (1.0, 0.0)]), 131_071),
        ] {
            let part = primitive(&model);
            assert_eq!(part.vertices.len(), last as usize + 1);
            assert_eq!(part.indices.iter().max(), Some(last));
            let short = matches!(part.indices, Indices::U16(_));
            assert_eq!(short, last < 65_535, "{last}");
        }
    }

    #[test]
    fn the_quad_stands_facing_z_with_its_texture_the_right_way_up() {
        let quad = quad();
        let vertices = &primitive(&quad).vertices;
        let bounds = primitive(&quad).bounds;
        assert_eq!(bounds.min, Vec3::new(-0.5, -0.5, 0.0));
        assert_eq!(bounds.max, Vec3::new(0.5, 0.5, 0.0));
        for triangle in triangles(&quad) {
            let [a, b, c] = triangle.map(|index| Vec3::from_array(vertices[index].position));
            assert!((b - a).cross(c - a).z > 0.0, "wound to face +Z");
        }
        for vertex in vertices {
            assert!(normal(vertex).distance(Vec3::Z) < 1e-3);
            let [x, y, _] = vertex.position;
            assert_eq!(vertex.uv[0] == 65535, x > 0.0);
            assert_eq!(vertex.uv[1] == 65535, y < 0.0);
        }
    }

    #[test]
    fn faceted_normals_point_away_from_the_solid() {
        for model in [
            cuboid(),
            cylinder(6),
            cone(6),
            lathe(4, &[(0.0, 0.0), (0.38, 0.5), (1.0, 0.0)]),
        ] {
            let vertices = &primitive(&model).vertices;
            let middle = Vec3::Y * 0.5;
            for triangle in triangles(&model) {
                let [a, b, c] = triangle.map(|index| Vec3::from_array(vertices[index].position));
                if (b - a).cross(c - a).length_squared() < 1e-10 {
                    // The closing half of a face that ends in a point.
                    continue;
                }
                let centre = (a + b + c) / 3.0;
                let stored = normal(&vertices[triangle[0]]);
                assert!(stored.dot(centre - middle) > 0.0, "{stored} at {centre}");
            }
        }
        // The six faces of the box look along the axes.
        for vertex in &primitive(&cuboid()).vertices {
            assert!((normal(vertex).abs().max_element() - 1.0).abs() < 1e-3);
        }
    }

    #[test]
    fn the_materials_carry_their_flash_colour_and_draw_both_faces() {
        let lit = lit_material([1.0, 0.93, 0.65]);
        assert!(lit.source.contains("vec3<f32>(1.0, 0.93, 0.65)"));
        assert!(!lit.source.contains("FLASH_"));
        assert_eq!(lit.passes[0].fragment, Some("primitive_lit"));
        assert!(lit.passes.iter().all(|pass| pass.cull.is_none()));
        let tinted = lit_material_with(Accents {
            rim: [0.55, 0.72, 1.0],
            dissolve_edge: [1.0, 0.5, 0.25],
            ..Accents::default()
        });
        assert!(
            tinted
                .source
                .contains("const RIM = vec3<f32>(0.55, 0.72, 1.0);")
        );
        assert!(
            tinted
                .source
                .contains("const DISSOLVE_EDGE = vec3<f32>(1.0, 0.5, 0.25);")
        );
        assert_eq!(
            unlit_material([1.0; 3]).passes[0].fragment,
            Some("primitive_unlit")
        );
    }
}
