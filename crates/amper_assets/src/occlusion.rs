//! World-space occluders. Only bake geometry guaranteed to remain opaque and present.
use crate::{AlphaMode, Model};
use amper_client_core::glam::{Mat4, Vec3};
use std::sync::Arc;

#[derive(Clone, Debug, Default)]
/// World-space faces baked from static opaque geometry for visibility tests.
pub struct Occluders {
    faces: Arc<Vec<Face>>,
}

#[derive(Clone, Debug, serde::Serialize, serde::Deserialize)]
/// A triangle or quad that can hide geometry behind it.
pub struct Face {
    points: [Vec3; 4],
    count: usize,
    /// Whether the face also blocks visibility from its back side.
    pub double_sided: bool,
}

impl Face {
    /// World-space corners in winding order, excluding unused storage.
    ///
    /// # Panics
    /// Panics if direct deserialization supplied a count greater than four.
    /// [`Occluders::from_bake`] checks the count before accepting a face.
    pub fn vertices(&self) -> &[Vec3] {
        &self.points[..self.count]
    }
}

impl Occluders {
    /// Decodes an editor bake and its source revision so the caller can check freshness.
    ///
    /// # Errors
    /// Rejects malformed JSON, nonfinite points and faces with counts other than three or four.
    pub fn from_bake(bytes: &[u8]) -> serde_json::Result<(String, Self)> {
        let (revision, faces): (String, Vec<Face>) = serde_json::from_slice(bytes)?;
        if faces
            .iter()
            .any(|f| !matches!(f.count, 3 | 4) || !f.points.iter().all(|p| p.is_finite()))
        {
            return Err(serde::de::Error::custom("invalid occlusion face"));
        }
        Ok((
            revision,
            Self {
                faces: Arc::new(faces),
            },
        ))
    }

    /// Encodes the supplied revision and occluder faces together as JSON.
    ///
    /// # Errors
    /// Returns an error if the revision or faces cannot be serialized.
    pub fn encode_bake(&self, revision: &str) -> serde_json::Result<Vec<u8>> {
        serde_json::to_vec(&(revision, self.faces()))
    }

    /// All triangles and quads in bake order.
    pub fn faces(&self) -> &[Face] {
        &self.faces
    }
    /// Removes all faces, retaining the allocation when uniquely owned.
    pub fn clear(&mut self) {
        if let Some(faces) = Arc::get_mut(&mut self.faces) {
            faces.clear()
        } else {
            static EMPTY: std::sync::LazyLock<Arc<Vec<Face>>> =
                std::sync::LazyLock::new(Arc::default);
            self.faces = EMPTY.clone()
        }
    }
    /// Adds all faces from `other` in order, sharing its storage if this collection is empty.
    pub fn append(&mut self, other: &Self) {
        if self.faces.is_empty() {
            self.faces = other.faces.clone()
        } else if !other.faces.is_empty() {
            Arc::make_mut(&mut self.faces).extend_from_slice(&other.faces)
        }
    }

    /// Unit square in local XY. A single convex face avoids cracks along the diagonal.
    pub fn quad(&mut self, transform: Mat4) {
        self.rectangle(transform, Vec3::ZERO, Vec3::X, Vec3::Y)
    }

    fn rectangle(&mut self, t: Mat4, c: Vec3, x: Vec3, y: Vec3) {
        let (x, y) = (x * 0.5, y * 0.5);
        Arc::make_mut(&mut self.faces).push(Face {
            points: [c - x - y, c + x - y, c + x + y, c - x + y].map(|p| t.transform_point3(p)),
            count: 4,
            double_sided: true,
        });
    }

    /// Unit cube centred on the local origin.
    pub fn cuboid(&mut self, t: Mat4) {
        for (x, y, z) in [
            (Vec3::X, Vec3::Y, Vec3::Z),
            (Vec3::Y, Vec3::Z, Vec3::X),
            (Vec3::Z, Vec3::X, Vec3::Y),
        ] {
            for sign in [-0.5, 0.5] {
                self.rectangle(t, z * sign, x, y)
            }
        }
    }

    /// Bake a complete static model with standard materials. Skip changing silhouettes.
    pub fn bake(&mut self, model: &Model, placement: Mat4) {
        self.bake_while(model, placement, || true);
    }

    /// Stop between blocks of triangles. Discard the partial bake after cancellation.
    pub fn bake_while(&mut self, model: &Model, placement: Mat4, mut active: impl FnMut() -> bool) {
        if model.skin.is_some() || model.meshes.iter().any(|m| m.lod != 0 || m.skinned) {
            return;
        }
        for mesh in &model.meshes {
            let t = placement * mesh.transform;
            let flipped = mirrored(&t);
            for primitive in &mesh.primitives {
                let double_sided = match primitive.material {
                    None => false,
                    Some(i) => match model.materials.get(i as usize) {
                        Some(m) if m.alpha == AlphaMode::Opaque => m.double_sided,
                        _ => continue,
                    },
                };
                let mut indices = primitive.indices.iter();
                for triangle in 0..primitive.indices.len() / 3 {
                    if triangle % 1024 == 0 && !active() {
                        return;
                    }
                    let mut points = [Vec3::ZERO; 4];
                    for p in &mut points[..3] {
                        let Some(v) = indices
                            .next()
                            .and_then(|i| primitive.vertices.get(i as usize))
                        else {
                            return;
                        };
                        *p = t.transform_point3(v.position.into());
                    }
                    if flipped {
                        // A mirror turns the winding around, and the renderer draws the same side.
                        points.swap(1, 2);
                    }
                    Arc::make_mut(&mut self.faces).push(Face {
                        points,
                        count: 3,
                        double_sided,
                    });
                }
            }
        }
    }
}

/// Whether the linear part reverses winding. A thin shear can still preserve a whole face.
#[doc(hidden)]
pub fn mirrored(transform: &Mat4) -> bool {
    let [x, y, z] =
        [transform.x_axis, transform.y_axis, transform.z_axis].map(|v| v.truncate().as_dvec3());
    // A projection onto a plane can round to either sign in the input columns.
    // Scale the tolerance with each axis so thin, independent axes still count.
    let scale = (x.length_squared() * y.length_squared() * z.length_squared()).sqrt();
    x.cross(y).dot(z) < -2. * f64::from(f32::EPSILON) * scale
}

#[test]
fn a_flat_projection_keeps_its_winding_as_the_direction_changes() {
    for z in [1., 1.0001] {
        let offset = Vec3::new(1., 1., z) / (2. + z);
        let mut projection = Mat4::IDENTITY;
        projection.x_axis -= offset.extend(0.);
        projection.y_axis -= offset.extend(0.);
        projection.z_axis -= offset.extend(0.);
        assert!(!mirrored(&projection));
        projection.x_axis *= 1e-8;
        assert!(!mirrored(&projection));
    }
    assert!(mirrored(&Mat4::from_scale(Vec3::new(-1e-8, 1., 1.))));
}

#[test]
fn a_thin_shear_still_mirrors_the_xy_face() {
    let mut transform = Mat4::from_scale(Vec3::new(-1., 1., 1.));
    transform.z_axis.x = 1.;
    transform.z_axis.z = 1e-6;
    assert!(mirrored(&transform));
    transform.z_axis.z = 0.;
    assert!(!mirrored(&transform));
    transform.z_axis.z = -1e-6;
    assert!(!mirrored(&transform));
}

impl Occluders {
    /// Load proxies from an editor scene document. Filter by the same node IDs
    /// the game actually draws. Hidden branches never contribute.
    pub fn from_scene_json(
        bytes: &[u8],
        mut drawn: impl FnMut(&str) -> bool,
    ) -> serde_json::Result<Self> {
        use serde::Deserialize;
        use serde_json::Value;
        use std::collections::BTreeMap;
        #[derive(Deserialize)]
        struct Node {
            #[serde(default)]
            hidden: bool,
            transform: Option<amper_edit::Transform>,
            #[serde(default)]
            local: bool,
            #[serde(default)]
            components: BTreeMap<String, Value>,
        }
        let nodes: BTreeMap<String, Node> = serde_json::from_slice(bytes)?;
        let mut result = Self::default();
        for (id, node) in &nodes {
            if node.hidden
                || id
                    .match_indices('/')
                    .any(|(i, _)| nodes.get(&id[..i]).is_some_and(|n| n.hidden))
                || !drawn(id)
            {
                continue;
            }
            let Some(transform) = node.transform else {
                continue;
            };
            let row = amper_edit::Entity {
                transform,
                local: node.local,
                ..Default::default()
            };
            let placement = Mat4::from(
                amper_edit::tree::world(id, &row, |p| {
                    let parent = nodes.get(p)?;
                    Some((parent.local, parent.transform?))
                })
                .affine(),
            );
            for name in ["OccluderBox", "OccluderQuad"] {
                let Some(fields) = node.components.get(name) else {
                    continue;
                };
                if fields["enabled"]["value"]["Bool"] != true {
                    continue;
                }
                let vector = |key: &str| {
                    serde_json::from_value::<Vec3>(fields[key]["value"]["Vec3"].clone())
                };
                let size = vector("size")?;
                let offset = if fields.get("offset").is_some() {
                    vector("offset")?
                } else {
                    Vec3::Y * 0.5
                };
                result.authored(placement, offset, size, name == "OccluderBox");
            }
        }
        Ok(result)
    }

    /// Add a local shape using the same pivot convention as the editor.
    pub fn authored(&mut self, placement: Mat4, offset: Vec3, size: Vec3, is_box: bool) {
        if !offset.is_finite()
            || !size.is_finite()
            || size.x <= 0.
            || size.y <= 0.
            || (is_box && size.z <= 0.)
        {
            return;
        }
        let transform = placement * Mat4::from_translation(offset) * Mat4::from_scale(size);
        if is_box {
            self.cuboid(transform)
        } else {
            self.quad(transform)
        }
    }
}

/// Bind the proxy and instance policies to the exact saved document and imported geometry.
#[derive(Default, serde::Serialize, serde::Deserialize)]
pub struct BakeSources {
    scene: [u8; 32],
    models: std::collections::BTreeMap<String, [u8; 32]>,
    /// Scene node IDs exempt from occlusion culling.
    pub ignore: std::collections::BTreeSet<String>,
    /// Scene node IDs used as occluders without drawing their visible meshes.
    pub only: std::collections::BTreeSet<String>,
}

impl BakeSources {
    /// Hashes the exact saved scene bytes and starts with empty model and policy sets.
    pub fn new(bytes: &[u8]) -> Self {
        use sha2::Digest;
        Self {
            scene: sha2::Sha256::digest(bytes).into(),
            ..Default::default()
        }
    }

    /// Records the model's occlusion geometry digest, replacing any previous digest for this node
    /// ID.
    pub fn record(&mut self, id: String, model: &Model) {
        self.models.insert(id, geometry_digest(model));
    }

    /// Encodes the walls with this source record as the bake revision.
    ///
    /// # Errors
    /// Returns an error if the source record or occluder faces cannot be serialized as JSON.
    pub fn encode(&self, walls: &Occluders) -> serde_json::Result<Vec<u8>> {
        walls.encode_bake(&serde_json::to_string(self)?)
    }

    /// Resolve immutable models by scene node ID. Reject the entire cache on mismatch.
    pub fn load<'a>(
        scene: &[u8],
        bytes: &[u8],
        mut model: impl FnMut(&str) -> Option<&'a Model>,
    ) -> serde_json::Result<(Self, Occluders)> {
        let (header, walls) = Occluders::from_bake(bytes)?;
        let sources: Self = serde_json::from_str(&header)?;
        if sources.scene != Self::new(scene).scene
            || sources
                .models
                .iter()
                .any(|(id, hash)| model(id).is_none_or(|m| geometry_digest(m) != *hash))
        {
            return Err(serde::de::Error::custom("stale occlusion bake"));
        }
        Ok((sources, walls))
    }
}

fn geometry_digest(model: &Model) -> [u8; 32] {
    use sha2::{Digest, Sha256};
    let mut hash = Sha256::new();
    // Old bakes stored reflected one-sided faces in the opposite winding.
    hash.update(b"occlusion geometry v2");
    hash.update([model.skin.is_some() as u8]);
    for mesh in &model.meshes {
        hash.update([mesh.lod, mesh.skinned as u8]);
        hash.update(bytemuck::bytes_of(&mesh.transform.to_cols_array()));
        hash.update((mesh.primitives.len() as u64).to_le_bytes());
        for p in &mesh.primitives {
            let flags = match p.material {
                None => [1, 0],
                Some(i) => model.materials.get(i as usize).map_or([0, 0], |m| {
                    [(m.alpha == AlphaMode::Opaque) as u8, m.double_sided as u8]
                }),
            };
            hash.update(flags);
            hash.update((p.vertices.len() as u64).to_le_bytes());
            hash.update(bytemuck::cast_slice(&p.vertices));
            hash.update((p.indices.len() as u64).to_le_bytes());
            match &p.indices {
                crate::Indices::U16(v) => {
                    hash.update([2]);
                    hash.update(bytemuck::cast_slice(v))
                }
                crate::Indices::U32(v) => {
                    hash.update([4]);
                    hash.update(bytemuck::cast_slice(v))
                }
            }
        }
    }
    hash.finalize().into()
}

#[test]
fn round6_proxy_inherits_from_undrawn_parent() {
    let bytes=br#"{"a":{"transform":{"translation":[10,0,0],"rotation":[0,0,0,1],"scale":[1,1,1]}},"a/b":{"local":true,"transform":{"translation":[2,0,0],"rotation":[0,0,0,1],"scale":[1,1,1]},"components":{"OccluderBox":{"enabled":{"value":{"Bool":true}},"size":{"value":{"Vec3":[1,1,1]}}}}}}"#;
    let mesh = Occluders::from_scene_json(bytes, |id| id == "a/b").unwrap();
    assert_eq!(mesh.faces().len(), 6);
    assert!(
        mesh.faces()
            .iter()
            .flat_map(Face::vertices)
            .all(|v| (v.x - 12.).abs() <= 1.)
    );
}

#[test]
fn geometry_bakes_require_the_current_winding_revision() {
    use sha2::{Digest, Sha256};
    let model = Model::default();
    let scene = b"{}";
    let walls = Occluders::default();
    let mut sources = BakeSources::new(scene);
    let load = |sources: &BakeSources| {
        BakeSources::load(scene, &sources.encode(&walls).unwrap(), |_| Some(&model))
    };
    // A proxy-only bake needs no geometry revision.
    assert!(load(&sources).is_ok());
    // The old digest of an empty model contained only its skin flag.
    sources
        .models
        .insert("wall".into(), Sha256::digest([0]).into());
    assert!(load(&sources).is_err());
    sources.record("wall".into(), &model);
    assert!(load(&sources).is_ok());
}
