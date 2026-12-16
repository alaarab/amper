//! Version 1 components for amper_edit documents. Dimensions are in metres.
use super::World;
use amper_edit::{Component, Document, Field, Value};
use rapier3d::{
    na::{DMatrix, Quaternion, UnitQuaternion},
    parry::shape::HeightFieldCellStatus,
    prelude::*,
};
use serde::{Deserialize, Serialize, de::DeserializeOwned};
use std::collections::BTreeMap;
type V = [f32; 3];

#[derive(Clone, Copy, Serialize, Deserialize)]
pub enum RigidBody {
    Static,
    Kinematic,
    Dynamic,
}
impl RigidBody {
    pub fn builder(self) -> RigidBodyBuilder {
        match self {
            Self::Static => RigidBodyBuilder::fixed(),
            Self::Kinematic => RigidBodyBuilder::kinematic_position_based(),
            Self::Dynamic => RigidBodyBuilder::dynamic(),
        }
    }
}

#[derive(Serialize, Deserialize)]
pub enum Shape {
    Sphere(f32),
    Box(V),
    Capsule {
        half_height: f32,
        radius: f32,
    },
    Cylinder {
        half_height: f32,
        radius: f32,
    },
    ConvexHull(Vec<V>),
    Trimesh {
        vertices: Vec<V>,
        indices: Vec<[u32; 3]>,
    },
    Heightfield {
        rows: Vec<Vec<f32>>,
        spacing: f32,
        removed_cells: Vec<[usize; 2]>,
    },
}
impl Shape {
    pub fn terrain(t: &amper_assets::terrain::Terrain) -> Self {
        let [w, d] = t.dimensions();
        let rows = (0..d)
            .map(|z| (0..w).map(|x| t.sample(x, z)).collect())
            .collect();
        let removed_cells = (0..d - 1)
            .flat_map(|z| (0..w - 1).filter_map(move |x| t.hole(x, z).then_some([x, z])))
            .collect();
        Self::Heightfield {
            rows,
            spacing: t.spacing(),
            removed_cells,
        }
    }
    pub fn builder(&self) -> Result<ColliderBuilder, String> {
        use ColliderBuilder as C;
        let positive = |x: f32| x.is_finite() && x > 0.;
        let points = |v: &[V]| v.iter().copied().map(Point::from).collect::<Vec<_>>();
        Ok(match self {
            Self::Sphere(r) if positive(*r) => C::ball(*r),
            Self::Box([x, y, z]) if [*x, *y, *z].into_iter().all(positive) => C::cuboid(*x, *y, *z),
            Self::Capsule {
                half_height: h,
                radius: r,
            } if positive(*h) && positive(*r) => C::capsule_y(*h, *r),
            Self::Cylinder {
                half_height: h,
                radius: r,
            } if positive(*h) && positive(*r) => C::cylinder(*h, *r),
            Self::ConvexHull(v) if v.len() >= 4 && v.iter().flatten().all(|x| x.is_finite()) => {
                C::convex_hull(&points(v)).ok_or("invalid hull")?
            }
            Self::Trimesh { vertices, indices }
                if !indices.is_empty()
                    && vertices.iter().flatten().all(|x| x.is_finite())
                    && indices
                        .iter()
                        .flatten()
                        .all(|&i| (i as usize) < vertices.len()) =>
            {
                let points = points(vertices);
                for &[a, b, c] in indices {
                    let origin = points[a as usize];
                    let area = (points[b as usize] - origin)
                        .cross(&(points[c as usize] - origin))
                        .norm_squared();
                    if !positive(area) {
                        return Err("degenerate triangle".into());
                    }
                }
                C::trimesh(points, indices.clone())
            }
            Self::Heightfield {
                rows,
                spacing,
                removed_cells,
            } if rows.len() >= 2 && rows[0].len() >= 2 && positive(*spacing) => {
                let (w, d) = (rows[0].len(), rows.len());
                if rows.iter().any(|r| r.len() != w) {
                    return Err("ragged heightfield".into());
                }
                let x = (w - 1) as f32 * spacing;
                let z = (d - 1) as f32 * spacing;
                if !positive(x) || !positive(z) || rows.iter().flatten().any(|v| !v.is_finite()) {
                    return Err("invalid heightfield samples or extent".into());
                }
                let mut field =
                    HeightField::new(DMatrix::from_fn(d, w, |i, j| rows[i][j]), vector![x, 1., z]);
                for &[i, j] in removed_cells {
                    if i >= w - 1 || j >= d - 1 {
                        return Err("removed cell outside heightfield".into());
                    }
                    field.set_cell_status(j, i, HeightFieldCellStatus::CELL_REMOVED);
                }
                C::new(SharedShape::new(field)).translation(vector![x * 0.5, 0., z * 0.5])
            }
            _ => return Err("invalid collider dimensions or indices".into()),
        })
    }
}
#[derive(Serialize, Deserialize)]
pub struct Collider {
    pub shape: Shape,
    pub layer: u32,
    pub mask: u32,
    pub trigger: bool,
    pub offset: V,
    pub rotation: V,
    pub density: f32,
    pub friction: f32,
    pub restitution: f32,
}
impl Collider {
    pub fn new(shape: Shape) -> Self {
        Self {
            shape,
            layer: 1,
            mask: u32::MAX,
            trigger: false,
            offset: [0.; 3],
            rotation: [0.; 3],
            density: 1.,
            friction: 0.5,
            restitution: 0.,
        }
    }
    pub fn builder(&self) -> Result<ColliderBuilder, String> {
        if !self
            .offset
            .iter()
            .chain(&self.rotation)
            .all(|n| n.is_finite())
            || ![self.density, self.friction, self.restitution]
                .into_iter()
                .all(|x| x.is_finite() && x >= 0.)
        {
            return Err("invalid collider pose or material".into());
        }
        let builder = self.shape.builder()?;
        let pose = Isometry::new(self.offset.into(), self.rotation.into()) * builder.position;
        Ok(builder
            .position(pose)
            .density(self.density)
            .friction(self.friction)
            .restitution(self.restitution)
            .sensor(self.trigger)
            .collision_groups(InteractionGroups::new(
                Group::from_bits_retain(self.layer),
                Group::from_bits_retain(self.mask),
            )))
    }
}

#[derive(Serialize, Deserialize)]
pub enum Constraint {
    Fixed,
    Hinge(V),
    Slider(V),
    Ball,
    Spring {
        length: f32,
        stiffness: f32,
        damping: f32,
    },
}
#[derive(Serialize, Deserialize)]
pub struct Joint {
    pub target: String,
    pub local: V,
    pub remote: V,
    pub constraint: Constraint,
}
impl Joint {
    pub fn build(&self) -> Result<GenericJoint, String> {
        if !self.local.iter().chain(&self.remote).all(|x| x.is_finite()) {
            return Err("invalid joint anchor".into());
        }
        let axis = |v: V| {
            UnitVector::try_new(v.into(), 1e-6)
                .filter(|a| a.norm_squared().is_finite() && a.norm_squared() > 0.99)
                .ok_or("invalid axis")
        };
        let mut j: GenericJoint = match self.constraint {
            Constraint::Fixed => FixedJointBuilder::new().into(),
            Constraint::Hinge(v) => RevoluteJointBuilder::new(axis(v)?).into(),
            Constraint::Slider(v) => PrismaticJointBuilder::new(axis(v)?).into(),
            Constraint::Ball => SphericalJointBuilder::new().into(),
            Constraint::Spring {
                length,
                stiffness,
                damping,
            } if [length, stiffness, damping].into_iter().all(f32::is_finite)
                && length >= 0.
                && stiffness > 0.
                && damping >= 0. =>
            {
                SpringJointBuilder::new(length, stiffness, damping).into()
            }
            _ => return Err("invalid spring".into()),
        };
        j.set_local_anchor1(self.local.into())
            .set_local_anchor2(self.remote.into())
            .set_contacts_enabled(false);
        Ok(j)
    }
}

/// Expose scalars and vectors directly. Complex geometry stays editable JSON.
pub trait PhysicsComponent: Serialize + DeserializeOwned {
    const NAME: &'static str;
    fn fields(&self) -> Component {
        let mut fields = Component::new();
        let mut put = |key: &str, kind: &str, value| {
            fields.insert(
                key.into(),
                Field {
                    kind: kind.into(),
                    range: None,
                    doc: None,
                    value,
                },
            );
        };
        put("version", "u32", Value::Number(1.));
        // Serialize f32 values at their original precision before extracting JSON fields.
        let data: serde_json::Value =
            serde_json::from_slice(&serde_json::to_vec(self).unwrap()).unwrap();
        if let Some(obj) = data.as_object() {
            for (k, v) in obj {
                match k.as_str() {
                    "trigger" => put(k, "bool", Value::Bool(v.as_bool().unwrap())),
                    "offset" | "rotation" | "local" | "remote" => put(
                        k,
                        "Vec3",
                        Value::Vec3(serde_json::from_value(v.clone()).unwrap()),
                    ),
                    "target" => put(
                        k,
                        "NodeRef:RigidBody",
                        Value::Text(v.as_str().unwrap().into()),
                    ),
                    "density" | "friction" | "restitution" => {
                        put(k, "f32", Value::Number(v.as_f64().unwrap()))
                    }
                    "layer" | "mask" => put(k, "u32", Value::Number(v.as_f64().unwrap())),
                    _ => put(k, "String", Value::Text(v.to_string())),
                }
            }
        } else {
            put(
                "body",
                "String",
                Value::Choice {
                    selected: data.as_str().unwrap().into(),
                    variants: ["Static", "Kinematic", "Dynamic"]
                        .map(String::from)
                        .to_vec(),
                },
            );
        }
        fields
    }
    fn read(fields: &Component) -> Result<Self, String> {
        if !matches!(
            fields.get("version").map(|f| &f.value),
            Some(Value::Number(1.))
        ) {
            return Err(format!("unsupported {} version", Self::NAME));
        }
        let mut obj = serde_json::Map::new();
        for (k, f) in fields {
            let v = match &f.value {
                Value::Choice { selected: s, .. } | Value::Text(s) if k == "body" => {
                    return serde_json::from_value(s.clone().into()).map_err(|e| e.to_string());
                }
                Value::Choice { selected, .. } => selected_variant(fields, k, selected)?,
                Value::Text(s) if k == "target" => s.clone().into(),
                Value::Text(s) => serde_json::from_str(s).map_err(|e| format!("{k}: {e}"))?,
                Value::Number(n)
                    if matches!(k.as_str(), "density" | "friction" | "restitution") =>
                {
                    (*n).into()
                }
                Value::Number(n) if *n >= 0. && *n <= u32::MAX as f64 && n.fract() == 0. => {
                    (*n as u32).into()
                }
                Value::Bool(b) => (*b).into(),
                Value::Vec3(v) => serde_json::json!(v),
                _ => return Err(format!("invalid {k}")),
            };
            obj.insert(k.clone(), v);
        }
        serde_json::from_value(obj.into()).map_err(|e| e.to_string())
    }
}
impl PhysicsComponent for RigidBody {
    const NAME: &'static str = "RigidBody";
}
impl PhysicsComponent for Collider {
    const NAME: &'static str = "Collider";
}
impl PhysicsComponent for Joint {
    const NAME: &'static str = "Joint";
}

fn choice(selected: &str, variants: &[&str]) -> Field {
    Field {
        kind: "String".into(),
        range: None,
        doc: None,
        value: Value::Choice {
            selected: selected.into(),
            variants: variants.iter().map(|s| s.to_string()).collect(),
        },
    }
}
fn vector_field(v: V, doc: &str) -> Field {
    Field {
        kind: "Vec3".into(),
        range: None,
        doc: Some(doc.into()),
        value: Value::Vec3(v),
    }
}
impl Collider {
    pub fn validate_body(&self, body: RigidBody) -> Result<(), String> {
        if matches!(
            self.shape,
            Shape::Trimesh { .. } | Shape::Heightfield { .. }
        ) && !matches!(body, RigidBody::Static)
        {
            return Err("Triangle meshes and terrain need a Static body".into());
        }
        Ok(())
    }
    /// Editable primitives share dimensions when switching shapes in the inspector.
    pub fn inspector(&self) -> Component {
        let mut fields = self.fields();
        let (name, dims) = match self.shape {
            Shape::Box(v) => ("Box", v),
            Shape::Sphere(r) => ("Sphere", [r; 3]),
            Shape::Capsule {
                radius,
                half_height,
            } => ("Capsule", [radius, half_height, radius]),
            Shape::Cylinder {
                radius,
                half_height,
            } => ("Cylinder", [radius, half_height, radius]),
            _ => return fields,
        };
        fields.insert(
            "shape".into(),
            choice(name, &["Box", "Sphere", "Capsule", "Cylinder"]),
        );
        fields.insert(
            "dimensions".into(),
            vector_field(
                dims,
                "Box half extents. X is radius and Y is half height for round shapes.",
            ),
        );
        fields
    }
}
impl Joint {
    pub fn inspector(&self) -> Component {
        let mut fields = self.fields();
        let mut axis = [0., 1., 0.];
        let mut spring = [1., 20., 2.];
        let name = match self.constraint {
            Constraint::Hinge(v) => {
                axis = v;
                "Hinge"
            }
            Constraint::Slider(v) => {
                axis = v;
                "Slider"
            }
            Constraint::Spring {
                length,
                stiffness,
                damping,
            } => {
                spring = [length, stiffness, damping];
                "Spring"
            }
            Constraint::Ball => "Ball",
            Constraint::Fixed => "Fixed",
        };
        fields.insert(
            "constraint".into(),
            choice(name, &["Hinge", "Slider", "Ball", "Fixed", "Spring"]),
        );
        fields.insert(
            "axis".into(),
            vector_field(axis, "Local hinge or slider axis."),
        );
        fields.insert(
            "spring".into(),
            vector_field(spring, "Rest length, stiffness and damping."),
        );
        fields
    }
}
fn selected_variant(
    fields: &Component,
    key: &str,
    name: &str,
) -> Result<serde_json::Value, String> {
    let vector = |k: &str| match fields.get(k).map(|f| &f.value) {
        Some(Value::Vec3(v)) => Ok(*v),
        _ => Err(format!("missing {k}")),
    };
    match key {
        "shape" => {
            let [radius, half_height, z] = vector("dimensions")?;
            let shape = match name {
                "Box" => Shape::Box([radius, half_height, z]),
                "Sphere" => Shape::Sphere(radius),
                "Cylinder" => Shape::Cylinder {
                    radius,
                    half_height,
                },
                "Capsule" => Shape::Capsule {
                    radius,
                    half_height,
                },
                _ => return Err("unknown shape".into()),
            };
            Ok(serde_json::json!(shape))
        }
        "constraint" => {
            let constraint = match name {
                "Fixed" => Constraint::Fixed,
                "Ball" => Constraint::Ball,
                "Hinge" => Constraint::Hinge(vector("axis")?),
                "Slider" => Constraint::Slider(vector("axis")?),
                "Spring" => {
                    let [length, stiffness, damping] = vector("spring")?;
                    Constraint::Spring {
                        length,
                        stiffness,
                        damping,
                    }
                }
                _ => return Err("unknown constraint".into()),
            };
            Ok(serde_json::json!(constraint))
        }
        _ => Err(format!("invalid choice for {key}")),
    }
}

pub type BodyMap = BTreeMap<String, RigidBodyHandle>;
/// Load in path order, resolving forward joint references in a second pass.
pub fn load(doc: &Document) -> Result<(World, BodyMap), String> {
    let mut world = World::new();
    let mut ids = BodyMap::new();
    for (path, e) in doc {
        let c = &e.components;
        let mut shapes = c
            .iter()
            .filter(|(name, _)| name.as_str() == Collider::NAME || name.starts_with("Collider:"));
        let Some(body) = c.get(RigidBody::NAME) else {
            if shapes.next().is_some() || c.contains_key(Joint::NAME) {
                return Err(format!("{path} needs RigidBody"));
            }
            continue;
        };
        let t = amper_edit::tree::world(path, e, |p| {
            doc.get(p).map(|row| (row.local, row.transform))
        });
        // Collider dimensions and anchors are metres. Mesh scale is visual only.
        if !t.scale.is_finite()
            || t.scale.min_element() <= 0.
            || !t.rotation.is_normalized()
            || !t.translation.is_finite()
        {
            return Err(format!("{path} needs a rigid transform"));
        }
        let [x, y, z, w] = t.rotation.to_array();
        let pose = Isometry::from_parts(
            t.translation.to_array().into(),
            UnitQuaternion::new_normalize(Quaternion::new(w, x, y, z)),
        );
        let body = RigidBody::read(body).map_err(|e| format!("{path} RigidBody: {e}"))?;
        let id = world.bodies.insert(body.builder().position(pose));
        ids.insert(path.clone(), id);
        for (key, f) in shapes {
            let label = |e: String| format!("{path} {key}: {e}");
            let c = Collider::read(f).map_err(label)?;
            c.validate_body(body).map_err(label)?;
            world.attach(id, c.builder().map_err(label)?);
        }
    }
    for (path, &id) in &ids {
        if let Some(f) = doc[path].components.get(Joint::NAME) {
            let label = |e: String| format!("{path} Joint: {e}");
            let j = Joint::read(f).map_err(label)?;
            let other = *ids
                .get(&j.target)
                .ok_or_else(|| format!("{path} Joint: missing body {}", j.target))?;
            if id == other {
                return Err(label("self joint".into()));
            }
            world
                .joints
                .insert(id, other, j.build().map_err(label)?, true);
        }
    }
    world.sync_queries();
    Ok((world, ids))
}

#[test]
fn round6_import_resolves_non_body_ancestors() {
    let mut doc = Document::new();
    doc.entry("a".into()).or_default().transform.translation.x = 10.;
    let e = doc.entry("a/folder/body".into()).or_default();
    e.local = true;
    e.transform.translation.x = 2.;
    e.components
        .insert("RigidBody".into(), RigidBody::Static.fields());
    let (world, ids) = load(&doc).unwrap();
    assert_eq!(world.bodies[ids["a/folder/body"]].translation().x, 12.);
}
