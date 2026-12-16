use super::*;
use crate::bsp::{Face, combine};
use crate::surface::Source;
use glam::Affine3A;
use glam::Vec2;
use std::f32::consts::{PI, TAU};

#[derive(Clone, Copy, PartialEq, Serialize, Deserialize)]
pub enum Operation {
    Union,
    Subtract,
    Intersect,
}
#[derive(Clone, Serialize, Deserialize)]
pub enum Shape {
    Box(Vec3),
    Sphere(f32),
    Cylinder {
        radius: f32,
        height: f32,
    },
    Torus {
        major: f32,
        minor: f32,
    },
    Polygon {
        profile: Vec<Vec2>,
        depth: f32,
    },
    Mesh(Mesh),
    Sweep {
        profile: Vec<Vec2>,
        path: Path3D,
        steps: u16,
    },
}
#[derive(Clone, Serialize, Deserialize)]
pub struct Solid {
    pub shape: Shape,
    pub position: Vec3,
    pub rotation: Quat,
    pub material: u32,
    pub children: Vec<(Operation, Solid)>,
}
impl Solid {
    pub fn new(shape: Shape) -> Self {
        Self {
            shape,
            position: Vec3::ZERO,
            rotation: Quat::IDENTITY,
            material: 0,
            children: vec![],
        }
    }
    fn faces(
        &self,
        parent: Affine3A,
        sources: &mut Vec<Source>,
        resources: &mut BTreeMap<u32, MaterialRef>,
    ) -> Vec<Face> {
        let xf = parent * Affine3A::from_rotation_translation(self.rotation, self.position);
        let mut faces = self.shape.faces(self.material);
        let imported = if let Shape::Mesh(m) = &self.shape {
            let mut remap = BTreeMap::new();
            for (&key, source) in &m.resources {
                let mut value = source.clone();
                let multiplier = [
                    [1., 1., 1.],
                    [0.45, 0.7, 1.],
                    [1., 0.6, 0.3],
                    [0.35, 1., 0.75],
                ][self.material as usize % 4];
                for (c, t) in value.color.iter_mut().zip(multiplier) {
                    *c *= t;
                }
                let mut id = key.max(4);
                if resources.get(&id).is_some_and(|used| *used != value) {
                    id = (4..=u32::MAX)
                        .find(|k| resources.get(k).is_none_or(|used| *used == value))
                        .expect("material slots exhausted");
                }
                resources.insert(id, value);
                remap.insert(key, id);
            }
            for Face(_, id) in &mut faces {
                if let Some(&mapped) = remap.get(id) {
                    *id = mapped
                } else if self.material != 0 {
                    *id = self.material;
                }
            }
            Some(m)
        } else {
            None
        };
        for (i, Face(poly, id)) in faces.iter_mut().enumerate() {
            let source = Source::new(
                [poly[0], poly[1], poly[2]],
                *id,
                imported.and_then(|m| m.corners.get(i).copied()),
                xf,
            );
            *id = sources.len() as u32;
            sources.push(source);
        }
        for (op, child) in &self.children {
            faces = combine(faces, child.faces(xf, sources, resources), *op)
        }
        for f in &mut faces {
            for p in &mut f.0 {
                *p = self.rotation * *p + self.position
            }
        }
        faces
    }
    pub fn bake(&self) -> Mesh {
        let mut mesh = Mesh::default();
        let mut indices = BTreeMap::new();
        let mut sources = vec![];
        for Face(poly, mat) in self.faces(Affine3A::IDENTITY, &mut sources, &mut mesh.resources) {
            for edge in poly[1..].windows(2) {
                if (edge[0] - poly[0])
                    .cross(edge[1] - poly[0])
                    .length_squared()
                    < 1e-16
                {
                    continue;
                }
                let tri = [poly[0], edge[0], edge[1]].map(|p| {
                    *indices
                        .entry(p.to_array().map(|x| amper_core::det::round(x * 1e6) as i64))
                        .or_insert_with(|| {
                            mesh.vertices.push(p);
                            mesh.vertices.len() as u32 - 1
                        })
                });
                if tri[0] != tri[1] && tri[1] != tri[2] && tri[0] != tri[2] {
                    mesh.triangles.push(tri);
                    mesh.materials.push(mat)
                }
            }
        }
        if !self.children.is_empty() {
            mesh.stitch();
        }
        for (tri, mat) in mesh.triangles.iter().zip(&mut mesh.materials) {
            let source = &sources[*mat as usize];
            *mat = source.material;
            mesh.corners
                .push(source.sample(tri.map(|i| mesh.vertices[i as usize])));
        }
        mesh
    }
}
impl Mesh {
    /// A plane can split only one of two adjacent faces. Share the new boundary
    /// vertices before collision cooking so the other face has no T-junction.
    fn stitch(&mut self) {
        let count = self.vertices.len();
        let mut order: Vec<_> = (0..count).collect();
        order.sort_by(|&a, &b| self.vertices[a].x.total_cmp(&self.vertices[b].x));
        let triangles = std::mem::take(&mut self.triangles);
        let materials = std::mem::take(&mut self.materials);
        for (tri, mat) in triangles.into_iter().zip(materials) {
            let mut ring = Vec::new();
            for i in 0..3 {
                let a = self.vertices[tri[i] as usize];
                let b = self.vertices[tri[(i + 1) % 3] as usize];
                let edge = b - a;
                let start = order.partition_point(|&k| {
                    self.vertices[k].x < amper_core::det::min(a.x, b.x) - 1e-6
                });
                let end = order.partition_point(|&k| {
                    self.vertices[k].x <= amper_core::det::max(a.x, b.x) + 1e-6
                });
                let mut cuts = vec![];
                for &k in &order[start..end] {
                    let p = self.vertices[k];
                    let t = (p - a).dot(edge) / edge.length_squared();
                    if t > 1e-6 && t < 1. - 1e-6 && (a + edge * t).distance_squared(p) < 1e-12 {
                        cuts.push((t, k as u32))
                    }
                }
                cuts.sort_by(|a, b| a.0.total_cmp(&b.0));
                ring.push(tri[i]);
                ring.extend(cuts.into_iter().map(|(_, k)| k));
            }
            if ring.len() == 3 {
                self.triangles.push(tri);
                self.materials.push(mat);
                continue;
            }
            let center = self.vertices.len() as u32;
            self.vertices.push(
                tri.map(|i| self.vertices[i as usize])
                    .into_iter()
                    .sum::<Vec3>()
                    / 3.,
            );
            for i in 0..ring.len() {
                self.triangles
                    .push([center, ring[i], ring[(i + 1) % ring.len()]]);
                self.materials.push(mat)
            }
        }
    }
}
/// Caps use ear clipping so concave road and wall sections stay open in the recesses.
fn extrusion(mut profile: Vec<Vec2>, frames: &[(Vec3, Quat)], mat: u32) -> Vec<Face> {
    if profile.len() < 3 || frames.len() < 2 {
        return vec![];
    }
    if profile
        .iter()
        .zip(profile.iter().cycle().skip(1))
        .map(|(a, b)| a.perp_dot(*b))
        .sum::<f32>()
        < 0.
    {
        profile.reverse()
    }
    let at = |i: usize, j: usize| frames[j].0 + frames[j].1 * profile[i].extend(0.);
    let mut out = vec![];
    for i in 0..profile.len() {
        let k = (i + 1) % profile.len();
        for j in 1..frames.len() {
            let [a, b, c, d] = [at(i, j - 1), at(k, j - 1), at(k, j), at(i, j)];
            out.push(Face(vec![a, b, c], mat));
            out.push(Face(vec![a, c, d], mat))
        }
    }
    if frames.first() == frames.last() {
        return out;
    }
    let mut ids: Vec<_> = (0..profile.len()).collect();
    for _ in 2..profile.len() {
        let n = ids.len();
        let Some(i) = (0..n).find(|&i| {
            let [a, b, c] = [i, i + 1, i + 2].map(|j| profile[ids[j % n]]);
            (b - a).perp_dot(c - a) > 0.
                && !(3..n).any(|j| {
                    let p = profile[ids[(i + j) % n]];
                    [(a, b), (b, c), (c, a)]
                        .iter()
                        .all(|&(u, v)| (v - u).perp_dot(p - u) >= 0.)
                })
        }) else {
            return vec![];
        };
        let tri = [i, i + 1, i + 2].map(|j| ids[j % n]);
        out.push(Face(tri.iter().rev().map(|&k| at(k, 0)).collect(), mat));
        out.push(Face(tri.map(|k| at(k, frames.len() - 1)).to_vec(), mat));
        ids.remove((i + 1) % n);
    }
    out
}
impl Shape {
    fn faces(&self, mat: u32) -> Vec<Face> {
        let straight = |p, d: f32| {
            extrusion(
                p,
                &[-d / 2., d / 2.].map(|z| (Vec3::Z * z, Quat::IDENTITY)),
                mat,
            )
        };
        let angle = |i: usize| TAU * (i % 24) as f32 / 24.;
        match self {
            Self::Box(size) => straight(
                [[-1., -1.], [1., -1.], [1., 1.], [-1., 1.]]
                    .map(|v| Vec2::from_array(v) * size.truncate() * 0.5)
                    .to_vec(),
                size.z,
            ),
            Self::Polygon { profile, depth } => straight(profile.clone(), *depth),
            Self::Cylinder { radius, height } => extrusion(
                (0..24)
                    .map(|i| Vec2::from_angle(angle(i)) * *radius)
                    .collect(),
                &[-height / 2., height / 2.]
                    .map(|y| (Vec3::Y * y, Quat::from_rotation_x(-PI / 2.))),
                mat,
            ),
            Self::Mesh(m) => m
                .triangles
                .iter()
                .enumerate()
                .filter_map(|(i, t)| {
                    let [a, b, c] = t.map(|i| m.vertices.get(i as usize).copied());
                    Some(Face(
                        vec![a?, b?, c?],
                        m.materials.get(i).copied().unwrap_or(mat),
                    ))
                })
                .collect(),
            Self::Sweep {
                profile,
                path,
                steps,
            } => {
                let baked = path.bake(*steps);
                extrusion(profile.clone(), &baked.frames, mat)
            }
            Self::Sphere(_) | Self::Torus { .. } => {
                let point = |i: usize, j: usize| {
                    let (r, y) = match self {
                        Self::Sphere(radius) => {
                            let (s, c) = sin_cos(PI * (j as f32 / 12. - 0.5));
                            (if j == 0 || j == 12 { 0. } else { radius * c }, radius * s)
                        }
                        Self::Torus { major, minor } => {
                            let (s, c) = sin_cos(angle(j * 2));
                            (major + minor * c, minor * s)
                        }
                        _ => unreachable!(),
                    };
                    let (s, c) = sin_cos(angle(i));
                    Vec3::new(r * c, y, r * s)
                };
                let mut out = vec![];
                for i in 0..24 {
                    for j in 0..12 {
                        let mut v = vec![
                            point(i, j),
                            point(i, j + 1),
                            point(i + 1, j + 1),
                            point(i + 1, j),
                        ];
                        v.dedup();
                        if v.first() == v.last() {
                            v.pop();
                        }
                        out.push(Face(v, mat))
                    }
                }
                out
            }
        }
    }
}
fn sin_cos(x: f32) -> (f32, f32) {
    (amper_core::det::sin(x), amper_core::det::cos(x))
}
impl Shape {
    /// Local bounds of the editable operand before any child cuts.
    pub fn bounds(&self) -> Option<(Vec3, Vec3)> {
        let size = match self {
            Self::Box(d) => *d * 0.5,
            Self::Sphere(r) => Vec3::splat(*r),
            Self::Cylinder { radius, height } => Vec3::new(*radius, *height * 0.5, *radius),
            Self::Torus { minor, major } => Vec3::new(minor + major, *minor, minor + major),
            Self::Mesh(m) => return bounds(m.vertices.iter().copied()),
            _ => return bounds(self.faces(0).into_iter().flat_map(|f| f.0)),
        };
        Some((-size, size))
    }
}
fn bounds(mut points: impl Iterator<Item = Vec3>) -> Option<(Vec3, Vec3)> {
    let p = points.next()?;
    Some(points.fold((p, p), |(a, b), v| (a.min(v), b.max(v))))
}
