//! Shape resources and editor geometry. Shape dimensions are metres.
use super::*;
use amper_2d::{Transform2D, Vec2};

/// Local collider geometry in metres shared by physics and editor handles.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub enum Shape2D {
    /// Disc centered on the local origin.
    Circle(
        /// Positive radius in metres.
        f32,
    ),
    /// Axis-aligned box centered on the local origin.
    Rectangle(
        /// Positive half-width and half-height in metres.
        Vec2,
    ),
    /// Vertical segment with rounded ends.
    Capsule {
        /// Positive radius in metres around the segment.
        radius: f32,
        /// Half the distance between cap centers in metres. Zero makes a circle.
        half_segment: f32,
    },
    /// Filled convex hull of the supplied points.
    ConvexPolygon(
        /// At least three local vertices, each on a distinct hull corner.
        Vec<Vec2>,
    ),
    /// A single straight edge.
    Segment(
        /// Two distinct local endpoints in metres.
        [Vec2; 2],
    ),
    /// Independent edges, including open chains and inner boundaries.
    ConcavePolygon(
        /// Nonempty list of finite, nonzero edge pairs in local metres.
        Vec<[Vec2; 2]>,
    ),
}

/// Canvas draw list. Draw fill first, then the outline, then the handles.
#[derive(Serialize)]
pub struct Gizmo {
    /// Canvas pixel vertices of the interior polygon, empty for edge shapes.
    pub fill: Vec<Vec2>,
    /// Interior color in red, green, blue and alpha bytes.
    pub fill_rgba: [u8; 4],
    /// Outline color in red, green, blue and alpha bytes.
    pub stroke_rgba: [u8; 4],
    /// Drag target color in red, green, blue and alpha bytes.
    pub handle_rgba: [u8; 4],
    /// Display radius of each drag target in canvas pixels.
    pub handle_radius: f32,
    /// Outline thickness in canvas pixels.
    pub stroke_width: f32,
    /// Endpoint pairs for drawing the outline in canvas pixels.
    pub lines: Vec<[Vec2; 2]>,
    /// Drag target centers in canvas pixels, indexed for [`Shape2D::drag`].
    pub handles: Vec<Vec2>,
}
impl Gizmo {
    /// Finds the nearest handle within the inclusive pixel radius, or `None` if none qualifies.
    pub fn pick(&self, cursor: Vec2, radius: f32) -> Option<usize> {
        self.handles
            .iter()
            .enumerate()
            .map(|(i, p)| (i, p.distance(cursor)))
            .filter(|(_, d)| *d <= radius)
            .min_by(|a, b| a.1.total_cmp(&b.1))
            .map(|(i, _)| i)
    }
}

fn point(p: Vec2) -> Point<Real> {
    Point::new(p.x, p.y)
}
fn edge([a, b]: &[Vec2; 2]) -> bool {
    a.is_finite() && b.is_finite() && a != b
}
fn positive(n: f32) -> bool {
    n.is_finite() && n > 0.
}

impl Shape2D {
    /// Validates the geometry and constructs a Rapier collider builder.
    ///
    /// # Errors
    /// Rejects invalid dimensions, nonfinite points, empty or degenerate edges and polygons without strictly convex vertices.
    pub fn builder(&self) -> Result<ColliderBuilder, &'static str> {
        use ColliderBuilder as C;
        Ok(match self {
            Self::Circle(r) if positive(*r) => C::ball(*r),
            Self::Rectangle(v) if positive(v.x) && positive(v.y) => C::cuboid(v.x, v.y),
            Self::Capsule {
                radius,
                half_segment,
            } if positive(*radius) && half_segment.is_finite() && *half_segment >= 0. => {
                if *half_segment == 0. {
                    C::ball(*radius)
                } else {
                    C::capsule_y(*half_segment, *radius)
                }
            }
            Self::Segment(s) if edge(s) => C::segment(point(s[0]), point(s[1])),
            Self::ConvexPolygon(v) if v.len() >= 3 && v.iter().all(|p| p.is_finite()) => {
                let points = v.iter().copied().map(point).collect::<Vec<_>>();
                let hull = C::convex_hull(&points).ok_or("invalid hull")?;
                if hull
                    .shape
                    .as_convex_polygon()
                    .is_none_or(|p| p.points().len() != v.len())
                {
                    return Err("expected strictly convex vertices");
                }
                hull
            }
            Self::ConcavePolygon(edges) if !edges.is_empty() && edges.iter().all(edge) => {
                let vertices = edges.iter().flatten().copied().map(point).collect();
                let indices = (0..edges.len() as u32)
                    .map(|i| [2 * i, 2 * i + 1])
                    .collect();
                C::polyline(vertices, Some(indices))
            }
            _ => return Err("invalid shape dimensions or vertices"),
        })
    }

    /// Projects the collider and its drag handles into canvas pixels.
    ///
    /// # Errors
    /// Rejects invalid geometry or a transform and pixel scale that fail [`rigid_pose`].
    pub fn gizmo(&self, t: Transform2D, ppm: f32) -> Result<Gizmo, &'static str> {
        let shape = self.builder()?;
        rigid_pose(t, ppm)?;
        let affine = t.affine();
        let map = |v: Vec2| affine.transform_point2(v * ppm);
        let mut lines = Vec::new();
        let mut outline = Vec::new();
        let handles = match self {
            Self::Circle(r) => {
                for i in 0..64 {
                    outline.push(Vec2::from_angle(i as f32 * std::f32::consts::TAU / 64.) * *r);
                }
                vec![Vec2::X * *r]
            }
            Self::Rectangle(v) => {
                outline = vec![-*v, Vec2::new(v.x, -v.y), *v, Vec2::new(-v.x, v.y)];
                let mut h = outline.clone();
                h.extend([Vec2::X * v.x, -Vec2::X * v.x, Vec2::Y * v.y, -Vec2::Y * v.y]);
                h
            }
            Self::Capsule {
                radius,
                half_segment,
            } => {
                for side in [1., -1.] {
                    for i in 0..=32 {
                        outline.push(
                            (Vec2::from_angle(i as f32 * std::f32::consts::PI / 32.) * *radius
                                + Vec2::Y * *half_segment)
                                * side,
                        );
                    }
                }
                vec![Vec2::X * *radius, -Vec2::Y * (radius + half_segment)]
            }
            Self::Segment(e) => {
                lines.push(e.map(map));
                e.to_vec()
            }
            Self::ConcavePolygon(e) => {
                lines.extend(e.iter().map(|s| s.map(map)));
                e.iter().flatten().copied().collect()
            }
            Self::ConvexPolygon(v) => {
                outline.extend(
                    shape
                        .shape
                        .as_convex_polygon()
                        .unwrap()
                        .points()
                        .iter()
                        .map(|p| Vec2::new(p.x, p.y)),
                );
                v.clone()
            }
        };
        lines.extend(
            outline
                .iter()
                .zip(outline.iter().cycle().skip(1))
                .map(|(&a, &b)| [map(a), map(b)]),
        );
        Ok(Gizmo {
            fill: outline.into_iter().map(map).collect(),
            fill_rgba: [38, 187, 228, 78],
            stroke_rgba: [109, 224, 250, 255],
            handle_rgba: [255, 152, 96, 255],
            handle_radius: 4.,
            stroke_width: 2.,
            lines,
            handles: handles.into_iter().map(map).collect(),
        })
    }

    /// Returns a validated replacement so the editor can undo a drag in one step.
    pub fn drag(&self, t: Transform2D, ppm: f32, index: usize, cursor: Vec2) -> Option<Self> {
        rigid_pose(t, ppm).ok()?;
        let p = t.affine().inverse().transform_point2(cursor) / ppm;
        let mut next = self.clone();
        match &mut next {
            Self::Circle(r) if index == 0 => *r = p.length(),
            Self::Rectangle(v) => match index {
                0..=3 => *v = p.abs(),
                4 | 5 => v.x = p.x.abs(),
                6 | 7 => v.y = p.y.abs(),
                _ => return None,
            },
            Self::Capsule {
                radius,
                half_segment,
            } => match index {
                0 => {
                    let total = *radius + *half_segment;
                    *radius = p.x.abs();
                    *half_segment = amper_core::det::max(0., total - *radius);
                }
                1 => *half_segment = amper_core::det::max(0., p.y.abs() - *radius),
                _ => return None,
            },
            Self::Segment(v) => *v.get_mut(index)? = p,
            Self::ConvexPolygon(v) => *v.get_mut(index)? = p,
            Self::ConcavePolygon(v) => {
                let old = v.get(index / 2)?[index % 2];
                for endpoint in v.iter_mut().flatten() {
                    if *endpoint == old {
                        *endpoint = p;
                    }
                }
            }
            _ => return None,
        }
        let _ = next.builder().ok()?;
        Some(next)
    }
}

/// Converts a canvas translation to metres and preserves the rotation in radians.
///
/// # Errors
/// Requires a finite pose, unit scale, zero skew and a finite positive number of pixels per metre.
pub fn rigid_pose(t: Transform2D, ppm: f32) -> Result<Isometry<Real>, &'static str> {
    if !positive(ppm)
        || t.scale != Vec2::ONE
        || t.skew != 0.
        || !t.position.is_finite()
        || !t.rotation.is_finite()
    {
        return Err("use a rigid transform and positive pixels per metre");
    }
    Ok(Isometry::new(
        vector![t.position.x, t.position.y] / ppm,
        t.rotation,
    ))
}
/// Projects a body pose into pixels at `ppm` pixels per metre, preserving rotation.
pub fn canvas_transform(body: &RigidBody, ppm: f32) -> Transform2D {
    let p = body.translation();
    Transform2D {
        position: Vec2::new(p.x, p.y) * ppm,
        rotation: body.rotation().angle(),
        ..Default::default()
    }
}

use crate::scene::PhysicsComponent;
use amper_edit::{History, SceneAdapter};

/// Serializable collision resource used by the inspector and canvas handles.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct CollisionShape2D {
    /// Local geometry to validate when spawning the collider.
    pub shape: Shape2D,
    /// Membership bits tested against other colliders’ masks.
    pub layer: u32,
    /// Accepted membership bits for other colliders.
    pub mask: u32,
    /// Enable landing on the local negative Y side of a platform.
    pub one_way: bool,
    /// Create the collider with collision detection disabled.
    #[serde(default)]
    pub disabled: bool,
}
impl PhysicsComponent for CollisionShape2D {
    const NAME: &'static str = "CollisionShape2D";
}
impl PhysicsComponent for Body2D {
    const NAME: &'static str = "Body2D";
}
impl CollisionShape2D {
    /// Enables the shape on membership bit zero with all mask bits set.
    pub fn new(shape: Shape2D) -> Self {
        Self {
            shape,
            layer: 1,
            mask: u32::MAX,
            one_way: false,
            disabled: false,
        }
    }
    /// Creates the body and configured collider from a canvas pose and pixels per metre.
    ///
    /// # Errors
    /// Rejects one-way areas, invalid shapes and invalid rigid pose conversions.
    pub fn spawn(
        &self,
        world: &mut World,
        kind: Body2D,
        t: Transform2D,
        ppm: f32,
    ) -> Result<(RigidBodyHandle, ColliderHandle), &'static str> {
        if self.one_way && matches!(kind, Body2D::Area2D) {
            return Err("areas detect overlaps on both sides");
        }
        let groups = InteractionGroups::new(
            Group::from_bits_retain(self.layer),
            Group::from_bits_retain(self.mask),
        );
        let result = world.spawn(
            kind,
            rigid_pose(t, ppm)?,
            self.shape
                .builder()?
                .collision_groups(groups)
                .enabled(!self.disabled),
        );
        if self.one_way {
            world.set_one_way(result.1, true);
        }
        Ok(result)
    }
}

/// A canvas selection in screen pixels. Reuse it throughout one handle drag.
pub struct ShapeSelection<'a> {
    /// Scene key of the object being edited.
    pub entity: &'a str,
    /// Component key holding the serialized collision shape.
    pub component: &'a str,
    /// Rigid placement of the selected shape in screen pixels.
    pub transform: Transform2D,
    /// Positive, finite conversion factor from physics lengths to screen pixels.
    pub pixels_per_metre: f32,
}
impl ShapeSelection<'_> {
    fn read(
        &self,
        scene: &dyn SceneAdapter,
    ) -> Result<(amper_edit::Entity, CollisionShape2D), String> {
        let e = scene.read(self.entity).ok_or("missing entity")?;
        let fields = e
            .components
            .get(self.component)
            .ok_or("missing collision shape")?;
        let shape = CollisionShape2D::read(fields)?;
        Ok((e, shape))
    }
    /// Reads the selected collider and builds its current screen geometry.
    ///
    /// # Errors
    /// Reports missing scene data, unreadable components, invalid shapes or invalid projection settings.
    pub fn gizmo(&self, scene: &dyn SceneAdapter) -> Result<Gizmo, String> {
        self.read(scene)?
            .1
            .shape
            .gizmo(self.transform, self.pixels_per_metre)
            .map_err(String::from)
    }
    /// Call History::end_drag on release to group pointer samples into one undo.
    pub fn drag(
        &self,
        scene: &mut dyn SceneAdapter,
        history: &mut History,
        index: usize,
        cursor: Vec2,
    ) -> Result<(), String> {
        let (mut e, mut collider) = self.read(scene)?;
        collider.shape = collider
            .shape
            .drag(self.transform, self.pixels_per_metre, index, cursor)
            .ok_or("invalid shape edit")?;
        e.components
            .insert(self.component.into(), collider.fields());
        history
            .drag(scene, self.entity, e)
            .map_err(|e| e.to_string())
    }
}
