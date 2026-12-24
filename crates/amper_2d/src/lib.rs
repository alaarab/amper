//! Canvas coordinates are pixels, right and down. Positive radians turn clockwise.
pub mod tilemap;
pub use glam::{Affine2, Vec2};
use serde::{Deserialize, Serialize};

/// Places local points in parent space, with independent scale and skew.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Transform2D {
    /// Location of the local origin in parent pixels.
    pub position: Vec2,
    /// Clockwise angle of the local X axis in radians before scaling.
    pub rotation: f32,
    /// Multipliers along the local axes. Negative values mirror the corresponding axis.
    pub scale: Vec2,
    /// Extra clockwise rotation of the Y axis in radians.
    pub skew: f32,
}
impl Default for Transform2D {
    fn default() -> Self {
        Self::IDENTITY
    }
}
impl Transform2D {
    /// Leaves every local point in place.
    pub const IDENTITY: Self = Self {
        position: Vec2::ZERO,
        rotation: 0.,
        scale: Vec2::ONE,
        skew: 0.,
    };
    /// Translates by the given pixel offset with unit scale and no rotation or skew.
    pub fn from_position(position: Vec2) -> Self {
        Self {
            position,
            ..Self::IDENTITY
        }
    }
    /// Builds the local-to-parent matrix for composition with an ancestor transform.
    pub fn affine(self) -> Affine2 {
        Affine2::from_cols(
            Vec2::from_angle(self.rotation) * self.scale.x,
            Vec2::from_angle(self.rotation + self.skew).perp() * self.scale.y,
            self.position,
        )
    }
    /// Maps a local pixel position into parent coordinates, including translation.
    pub fn transform_point(self, p: Vec2) -> Vec2 {
        self.affine().transform_point2(p)
    }
}
/// A scene tree entry with a local transform and optional sprite artwork.
#[derive(Default, Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Node2D {
    /// Scene label for identifying this node.
    pub name: String,
    /// Placement relative to the parent or scene origin.
    pub transform: Transform2D,
    /// Depth added to the parent’s depth in a scene, with higher values drawn later.
    pub z_index: i32,
    /// Sort by projected Y at equal depth. Descendants can interleave with other subtrees on a
    /// Y-sorted layer unless this node inherits a sorting origin.
    pub y_sort: bool,
    /// Static artwork drawn when the node has no animation.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub sprite: Option<Sprite2D>,
    /// Sprite sheet to sample with [`AnimatedSprite2D::at`].
    #[serde(skip_serializing_if = "Option::is_none")]
    pub animation: Option<AnimatedSprite2D>,
    /// Frames with their own durations and events. It is drawn instead of `animation` and `sprite`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub clip: Option<SpriteClip2D>,
    /// Descendants one level down, in traversal order.
    pub children: Vec<Node2D>,
}
/// A serializable forest of [`Node2D`] trees.
#[derive(Default, Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Scene2D {
    /// Top-level nodes whose transforms are relative to the scene.
    pub nodes: Vec<Node2D>,
}
impl Node2D {
    /// The sprite this node draws at elapsed seconds, without its children.
    pub fn artwork(&self, seconds: f32) -> Option<Sprite2D> {
        self.clip
            .as_ref()
            .map(|clip| clip.at(seconds))
            .or(self.animation.map(|a| a.at(seconds)))
            .or(self.sprite)
    }
    /// Visits this node before its children, passing each accumulated transform starting from `parent`.
    pub fn visit(&self, parent: Affine2, visit: &mut impl FnMut(&Self, Affine2)) {
        let global = parent * self.transform.affine();
        visit(self, global);
        for child in &self.children {
            child.visit(global, visit)
        }
    }
}

mod navigation;
pub use navigation::*;
mod camera;
pub use camera::*;
mod clip;
pub use clip::*;
mod canvas;
pub use canvas::*;
mod gpu;
pub use gpu::*;

#[test]
fn older_nodes_and_tiles_keep_their_defaults() {
    let node: Node2D = serde_json::from_str("{}").unwrap();
    let tile: tilemap::Tile = serde_json::from_str(r#"{"atlas":0,"region":[0,0,8,8]}"#).unwrap();
    assert!(node.clip.is_none());
    assert!(tile.one_way_polygons.is_empty());
    assert!(serde_json::to_value(node).unwrap().get("clip").is_none());
    assert!(
        serde_json::to_value(tile)
            .unwrap()
            .get("one_way_polygons")
            .is_none()
    );
}

#[test]
fn scene_round_trip() {
    let scene:Scene2D=serde_json::from_str(r#"{"nodes":[{"transform":{"position":[2,3],"scale":[2,1]},"children":[{"transform":{"position":[4,5]}}]}]}"#).unwrap();
    let mut points = vec![];
    scene.nodes[0].visit(Affine2::IDENTITY, &mut |_, t| points.push(t.translation));
    assert_eq!(points, [Vec2::new(2., 3.), Vec2::new(10., 8.)]);
    assert_eq!(
        scene,
        serde_json::from_str(&serde_json::to_string(&scene).unwrap()).unwrap()
    );
}

impl Scene2D {
    /// Replace the scene only after the entire edit parses successfully.
    pub fn reload(&mut self, json: &str) -> serde_json::Result<()> {
        *self = serde_json::from_str(json)?;
        Ok(())
    }
    /// Formats the whole scene as indented JSON.
    ///
    /// # Errors
    /// Propagates any failure to serialize a scene value.
    pub fn to_json(&self) -> serde_json::Result<String> {
        serde_json::to_string_pretty(self)
    }
}

#[test]
fn failed_reload_preserves_last_good_frame() {
    let mut scene = Scene2D::default();
    scene.reload(r#"{"nodes":[{"name":"coin"}]}"#).unwrap();
    let saved = scene.to_json().unwrap();
    assert!(scene.reload("{").is_err());
    assert_eq!(scene.to_json().unwrap(), saved);
}
