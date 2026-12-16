//! Optional viewport data, independent of GPU resources.
use super::{Entity, Value};
use std::path::PathBuf;

#[derive(Clone, Copy, Debug)]
/// How a viewport light distributes its illumination.
pub enum LightKind {
    /// Parallel rays oriented by the node's rotation.
    Directional,
    /// Light radiating in all directions from the node.
    Point,
    /// Light restricted to a cone around the forward axis.
    Spot {
        /// Angle from the cone axis to its edge in radians.
        half_angle_radians: f32,
    },
}
#[derive(Clone, Copy, Debug)]
/// Viewport light whose placement comes from its owning entity.
pub struct SceneLight {
    /// Distribution of light around the node.
    pub kind: LightKind,
    /// RGB components of emitted light.
    pub color: [f32; 3],
    /// Intensity multiplier for the light color.
    pub power: f32,
    /// Reach of a local light in world units.
    pub range: f32,
}

#[derive(Clone, Copy, Debug)]
/// Scene-wide viewport lighting and atmospheric settings.
pub struct Environment {
    /// RGB background color for the viewport.
    pub sky: [f32; 3],
    /// RGB illumination applied independently of direct lights.
    pub ambient: [f32; 3],
    /// Fog attenuation per unit of distance, zero for clear air.
    pub fog_density: f32,
}

#[derive(Default, Clone, Debug)]
/// Optional assets and light data used to preview a scene node.
pub struct RenderDescription {
    /// Paths relative to a declared asset root.
    pub model: Option<PathBuf>,
    /// RGBA color applied to the rendered model.
    pub tint: Option<[f32; 4]>,
    /// Light placed at the node's pose.
    pub light: Option<SceneLight>,
    /// Asset path for the projected decal.
    pub decal: Option<PathBuf>,
    /// Asset path for the terrain surface.
    pub terrain: Option<PathBuf>,
}

impl RenderDescription {
    pub(crate) fn from_entity(e: &Entity) -> Option<Self> {
        let field =
            |component: &str, key: &str| e.components.get(component)?.get(key).map(|f| &f.value);
        let asset = |component| match field(component, "asset").or_else(|| field(component, "path"))
        {
            Some(Value::Asset { path, .. } | Value::Text(path)) if !path.is_empty() => {
                Some(PathBuf::from(path))
            }
            _ => None,
        };
        let color = |component, key| match field(component, key) {
            Some(Value::Color(c)) => Some(*c),
            _ => None,
        };
        let number = |key, default| match field("Light", key) {
            Some(Value::Number(n)) => *n as f32,
            _ => default,
        };
        let light = e.components.contains_key("Light").then(|| {
            let [r, g, b, _] = color("Light", "color").unwrap_or([1.; 4]);
            SceneLight {
                kind: match field("Light", "kind") {
                    Some(Value::Text(s) | Value::Choice { selected: s, .. })
                        if s == "directional" =>
                    {
                        LightKind::Directional
                    }
                    Some(Value::Text(s) | Value::Choice { selected: s, .. }) if s == "spot" => {
                        LightKind::Spot {
                            half_angle_radians: number("cone", 0.5),
                        }
                    }
                    _ => LightKind::Point,
                },
                color: [r, g, b],
                power: number("power", 1.),
                range: number("range", 8.),
            }
        });
        let data = Self {
            model: asset("Mesh"),
            tint: color("Mesh", "tint"),
            light,
            decal: asset("Decal"),
            terrain: asset("Terrain"),
        };
        (data.model.is_some()
            || light.is_some()
            || data.decal.is_some()
            || data.terrain.is_some()
            || data.tint.is_some())
        .then_some(data)
    }
}
