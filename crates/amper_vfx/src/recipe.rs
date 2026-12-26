//! File recipe schema, layer validation and curve sampling.
use amper_client_core::Error;
use glam::FloatExt;
use serde::Deserialize;

#[derive(Deserialize)]
pub(crate) struct Recipe {
    pub recipe: String,
    pub light_curve: Option<crate::LightCurve>,
    #[serde(default)]
    pub disable_light: bool,
    pub tip_socket: Option<u32>,
    pub decal_limit: Option<usize>,
    pub anchor: String,
    pub clock: Clock,
    pub life: f32,
    pub priority: Priority,
    pub layers: Vec<Layer>,
    #[serde(default)]
    pub draw_order: Order,
    pub release: Option<f32>,
    #[serde(default)]
    pub state_bound: bool,
    /// Lives until it is stopped or released: `life` does not end it.
    #[serde(rename = "loop", default)]
    pub looping: bool,
}

#[derive(Clone, Copy, Default, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum Clock {
    #[default]
    World,
    Source,
    Target,
    Ui,
    Actors,
}

/// Which instances a full pool gives up first (client spec 5.7). A spawn evicts the
/// lowest priority below its own, and the instance spawned first among equals; it never
/// evicts its own priority or above.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Priority {
    /// Lowest priority for decorative effects that can yield pool space.
    Ambient,
    /// Effects that matter to the scene but not to play, such as a hit spark.
    #[serde(alias = "cast")]
    Minor,
    /// Effects a player should notice, such as a strong impact.
    #[serde(alias = "contact")]
    Major,
    /// The most important effects; a full pool gives these up last.
    #[serde(alias = "ultimate")]
    Critical,
}

#[allow(non_upper_case_globals)]
impl Priority {
    /// The former name of [`Priority::Minor`].
    #[deprecated(note = "renamed to Priority::Minor")]
    pub const Cast: Self = Self::Minor;
    /// The former name of [`Priority::Major`].
    #[deprecated(note = "renamed to Priority::Major")]
    pub const Contact: Self = Self::Major;
    /// The former name of [`Priority::Critical`].
    #[deprecated(note = "renamed to Priority::Critical")]
    pub const Ultimate: Self = Self::Critical;
}

#[derive(Clone, Copy, Default, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum Order {
    #[default]
    #[serde(alias = "signature")]
    Default,
    #[serde(alias = "gameplay_telegraph")]
    Overlay,
}

/// The scene queue of an effect drawn in the base order.
pub const BASE_QUEUE: i32 = 3010;
/// The scene queue of an effect drawn over the base order.
pub const OVERLAY_QUEUE: i32 = 3024;

/// The former name of [`BASE_QUEUE`].
#[deprecated(note = "renamed to BASE_QUEUE")]
pub const SIGNATURE_QUEUE: i32 = BASE_QUEUE;
/// The former name of [`OVERLAY_QUEUE`].
#[deprecated(note = "renamed to OVERLAY_QUEUE")]
pub const GAMEPLAY_TELEGRAPH_QUEUE: i32 = OVERLAY_QUEUE;

impl Order {
    /// Maps the draw order to its base or overlay queue number.
    pub fn queue(self) -> i32 {
        match self {
            Self::Default => BASE_QUEUE,
            Self::Overlay => OVERLAY_QUEUE,
        }
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum Layer {
    Mesh(Box<crate::mesh::MeshLayer>),
    Flipbook(Flipbook),
    Quad(QuadLayer),
    Burst(QuadLayer),
    Emitter(QuadLayer),
    Trail(QuadLayer),
    Beam(QuadLayer),
    Decal(QuadLayer),
    Light(QuadLayer),
    Telegraph(QuadLayer),
    Shake(Shake),
}

impl Recipe {
    pub(crate) fn cpu_bytes(&self) -> usize {
        self.recipe.capacity()
            + self.anchor.capacity()
            + amper_client_core::vec_bytes(&self.layers)
            + self.layers.iter().map(Layer::cpu_bytes).sum::<usize>()
    }
}

impl Layer {
    fn cpu_bytes(&self) -> usize {
        match self {
            Self::Mesh(layer) => size_of_val(layer.as_ref()) + layer.cpu_bytes(),
            Self::Flipbook(layer) => {
                layer.atlas.atlas.capacity()
                    + layer
                        .low_res
                        .as_ref()
                        .map_or(0, |atlas| atlas.atlas.capacity())
            }
            Self::Quad(layer)
            | Self::Burst(layer)
            | Self::Emitter(layer)
            | Self::Trail(layer)
            | Self::Beam(layer)
            | Self::Decal(layer)
            | Self::Light(layer)
            | Self::Telegraph(layer) => layer.cpu_bytes(),
            Self::Shake(_) => 0,
        }
    }

    /// Timing and ordering settings shared by every layer variant.
    pub fn common(&self) -> &Common {
        match self {
            Self::Mesh(layer) => &layer.common,
            Self::Flipbook(layer) => &layer.common,
            Self::Quad(layer)
            | Self::Burst(layer)
            | Self::Emitter(layer)
            | Self::Trail(layer)
            | Self::Beam(layer)
            | Self::Decal(layer)
            | Self::Light(layer)
            | Self::Telegraph(layer) => &layer.common,
            Self::Shake(layer) => &layer.common,
        }
    }

    /// Checks shared timing and variant-specific constraints before registration.
    ///
    /// # Errors
    /// Rejects invalid timing, silhouettes, GPU emission settings, mesh materials or scales,
    /// and flipbook atlases. Mesh playback names are unchecked.
    pub fn validate(&self) -> Result<(), Error> {
        let common = self.common();
        if !common.time_scale.is_finite()
            || common.time_scale < 0.0
            || !common.delay.is_finite()
            || common.delay < 0.0
            || common.seconds.is_some_and(|s| !s.is_finite() || s <= 0.0)
        {
            return Err("invalid layer timing".into());
        }
        match self {
            Self::Quad(layer) | Self::Burst(layer) | Self::Emitter(layer) | Self::Decal(layer) => {
                if let Some(options) = &layer.gpu {
                    options.validate()?;
                }
                for (field, value) in [("primitive", &layer.primitive), ("shape", &layer.shape)] {
                    if let Some(name) = value
                        && crate::layers::silhouette(name).is_none()
                    {
                        return Err(format!("unknown {field} {name:?}, replace it with a built-in silhouette or omit it and set shader separately").into());
                    }
                }
                Ok(())
            }
            Self::Telegraph(layer) => {
                if let Some(name) = layer.shape.as_deref()
                    && !matches!(name, "circle" | "ring" | "cone" | "line" | "dash" | "rect")
                {
                    return Err(format!("unknown telegraph shape {name:?}").into());
                }
                Ok(())
            }
            Self::Mesh(layer) => layer.validate(),
            Self::Flipbook(layer) => {
                layer.atlas.validate()?;
                if let Some(low) = &layer.low_res {
                    low.validate()?;
                }
                Ok(())
            }
            _ => Ok(()),
        }
    }
}

pub(crate) const fn one() -> f32 {
    1.0
}

#[derive(Deserialize)]
pub(crate) struct Common {
    pub clock: Option<Clock>,
    #[serde(default = "one")]
    pub time_scale: f32,
    #[serde(default)]
    pub delay: f32,
    pub seconds: Option<f32>,
    #[serde(default)]
    pub color: Color,
    #[serde(default = "one", alias = "tintAlpha")]
    pub tint_alpha: f32,
    pub draw_order: Option<Order>,
    /// Explicit scene queue for this layer. Overrides named draw order.
    pub queue: Option<i32>,
}

impl Default for Common {
    fn default() -> Self {
        Self {
            clock: None,
            time_scale: 1.0,
            delay: 0.0,
            seconds: None,
            color: Color::default(),
            tint_alpha: 1.0,
            draw_order: None,
            queue: None,
        }
    }
}

impl Common {
    /// Resolves the explicit queue first, then the layer order and finally the supplied recipe
    /// order.
    pub fn queue(&self, order: Order) -> i32 {
        self.queue
            .unwrap_or_else(|| self.draw_order.unwrap_or(order).queue())
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub(crate) enum Color {
    #[default]
    White,
    Cue,
    Accent(usize),
    /// A per-instance colour, set by the spawn's tint.
    Tint,
    Linear([f32; 4]),
}

impl<'de> Deserialize<'de> for Color {
    fn deserialize<D: serde::Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        #[derive(Deserialize)]
        #[serde(untagged)]
        enum Input {
            Text(String),
            Rgb([f32; 3]),
            Rgba([f32; 4]),
        }
        match Input::deserialize(d)? {
            Input::Text(text) => match text.as_str() {
                "accent" => Ok(Self::Accent(0)),
                "accent2" => Ok(Self::Accent(1)),
                "cue" => Ok(Self::Cue),
                "tint" | "team" => Ok(Self::Tint),
                _ => hex_color(&text)
                    .map(Self::Linear)
                    .map_err(serde::de::Error::custom),
            },
            Input::Rgb([r, g, b]) => Ok(Self::Linear([r, g, b, 1.0])),
            Input::Rgba(rgba) => Ok(Self::Linear(rgba)),
        }
    }
}

fn hex_color(text: &str) -> Result<[f32; 4], &'static str> {
    let hex = text
        .strip_prefix('#')
        .ok_or("expected #RRGGBB or #RRGGBBAA")?;
    if !matches!(hex.len(), 6 | 8) || !hex.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Err("expected #RRGGBB or #RRGGBBAA");
    }
    let mut rgba = [1.0; 4];
    for (i, pair) in hex.as_bytes().as_chunks::<2>().0.iter().enumerate() {
        let pair = std::str::from_utf8(pair).expect("ASCII hex");
        let value = f32::from(u8::from_str_radix(pair, 16).expect("ASCII hex")) / 255.0;
        rgba[i] = if i == 3 {
            value
        } else if value <= 0.04045 {
            value / 12.92
        } else {
            ((value + 0.055) / 1.055).powf(2.4)
        };
    }
    Ok(rgba)
}

#[derive(Clone, Copy, Debug, Default, Deserialize, PartialEq)]
#[serde(rename_all = "snake_case")]
pub(crate) enum Blend {
    Opaque,
    Alpha,
    #[default]
    Additive,
}

#[derive(Clone, Copy, Default, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum Placement {
    #[default]
    Billboard,
    Ground,
    Strip,
}

#[derive(Deserialize)]
pub(crate) struct Atlas {
    pub atlas: String,
    pub grid: [u32; 2],
    pub fps: f32,
}

impl Atlas {
    fn validate(&self) -> Result<(), Error> {
        if self.atlas.is_empty()
            || self.grid.contains(&0)
            || self.grid[0].checked_mul(self.grid[1]).is_none()
            || !self.fps.is_finite()
            || self.fps < 0.0
        {
            return Err("invalid flipbook atlas, grid or fps".into());
        }
        Ok(())
    }
}

#[derive(Deserialize)]
pub(crate) struct Flipbook {
    #[serde(flatten)]
    pub common: Common,
    #[serde(flatten)]
    pub atlas: Atlas,
    pub low_res: Option<Atlas>,
    #[serde(default)]
    pub placement: Placement,
    #[serde(default)]
    pub blend: Blend,
    #[serde(rename = "loop", default)]
    pub looped: bool,
    #[serde(default = "one")]
    pub size: f32,
    #[serde(default = "one")]
    pub radius_scale: f32,
    #[serde(default)]
    pub random_start: f32,
    #[serde(default)]
    pub alpha: AtlasAlpha,
    #[serde(default = "one")]
    pub intensity: f32,
    pub tile_meters: Option<f32>,
}

#[derive(Clone, Copy, Default, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum AtlasAlpha {
    #[default]
    Straight,
    Premultiplied,
}

#[derive(Deserialize)]
#[serde(untagged)]
pub(crate) enum Count {
    Fixed(u32),
    Range([u32; 2]),
}

#[derive(Deserialize)]
#[serde(untagged)]
pub(crate) enum Scalar {
    Value(f32),
    Curve(Vec<[f32; 2]>),
}

impl Scalar {
    /// Evaluates a constant or interpolates curve keys at normalized time. An empty curve samples
    /// as zero.
    pub fn sample(&self, t: f32) -> f32 {
        match self {
            Self::Value(v) => *v,
            Self::Curve(keys) => {
                let Some(&[mut time, mut value]) = keys.first() else {
                    return 0.0;
                };
                for &[end, next] in &keys[1..] {
                    if t <= end {
                        return value.lerp(
                            next,
                            ((t - time) / (end - time).max(f32::EPSILON)).clamp(0.0, 1.0),
                        );
                    }
                    time = end;
                    value = next;
                }
                value
            }
        }
    }
}

#[derive(Default, Deserialize)]
pub(crate) struct QuadLayer {
    pub gpu: Option<Box<crate::gpu::Options>>,
    #[serde(flatten)]
    pub common: Common,
    pub primitive: Option<String>,
    pub shape: Option<String>,
    pub motion: Option<String>,
    pub secondary: Option<Color>,
    pub size: Option<Scalar>,
    pub width: Option<f32>,
    pub half_width: Option<f32>,
    pub length: Option<f32>,
    pub radius: Option<f32>,
    pub range: Option<f32>,
    pub arc: Option<f32>,
    pub reach: Option<f32>,
    pub span: Option<f32>,
    pub count: Option<Count>,
    pub life: Option<[f32; 2]>,
    pub speed: Option<[f32; 2]>,
    pub cone: Option<f32>,
    pub gravity: Option<f32>,
    pub drag: Option<f32>,
    pub intensity: Option<Scalar>,
    pub radius_meters: Option<f32>,
    pub dimensions: Option<String>,
    pub outline: Option<f32>,
    pub opacity: Option<f32>,
    pub texture: Option<String>,
    pub forward: Option<f32>,
    pub height: Option<f32>,
    pub tile_meters: Option<f32>,
    pub interpolate_seconds: Option<f32>,
    pub projection_height: Option<f32>,
    pub shader: Option<String>,
    #[serde(default)]
    pub data: [f32; 4],
    /// `alpha` blends particles over the scene; the default adds their light to it.
    #[serde(default)]
    pub blend: Blend,
    /// Half extents of a box around the anchor that an `emitter` fills: its particles drift
    /// at `velocity` and wrap at the faces instead of leaving from the anchor.
    pub volume: Option<[f32; 3]>,
    /// Drift of a `volume` emitter's particles in metres per second, scaled per particle
    /// by a factor from `speed`.
    pub velocity: Option<[f32; 3]>,
    /// Sideways sway of a `volume` emitter's particles: metres, then cycles per second.
    pub sway: Option<[f32; 2]>,
}

impl QuadLayer {
    fn cpu_bytes(&self) -> usize {
        let strings = [
            &self.primitive,
            &self.shape,
            &self.motion,
            &self.dimensions,
            &self.texture,
            &self.shader,
        ];
        let curves = [&self.size, &self.intensity];
        strings
            .into_iter()
            .flatten()
            .map(String::capacity)
            .sum::<usize>()
            + curves
                .into_iter()
                .flatten()
                .map(|scalar| match scalar {
                    Scalar::Curve(keys) => amper_client_core::vec_bytes(keys),
                    Scalar::Value(_) => 0,
                })
                .sum::<usize>()
    }
}

#[derive(Deserialize)]
pub(crate) struct Shake {
    #[serde(flatten)]
    pub common: Common,
    #[serde(rename = "trauma")]
    pub _trauma: f32,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn validate_both_silhouette_fields_before_loading() {
        for value in [
            r#"{"quad":{"primitive":"obsolete","shape":"ring"}}"#,
            r#"{"burst":{"primitive":"spark","shape":"obsolete"}}"#,
            r#"{"telegraph":{"shape":"obsolete"}}"#,
        ] {
            let layer: Layer = serde_json::from_str(value).unwrap();
            assert!(
                layer
                    .validate()
                    .unwrap_err()
                    .to_string()
                    .contains("obsolete")
            );
        }
        for name in [
            "core", "ring", "spark", "dust", "shard", "ribbon", "glyph", "cross", "trail", "stamp",
            "glow",
        ] {
            assert!(crate::layers::silhouette(name).is_some());
        }
    }

    #[test]
    fn telegraph_load_names_unknown_shapes_and_defaults_to_circle() {
        let mut fx = crate::Vfx::with_capacity(1);
        let mut load = |shape: Option<&str>| {
            let mut telegraph = serde_json::json!({});
            if let Some(name) = shape {
                telegraph["shape"] = name.into();
            }
            let recipe = serde_json::json!({
                "recipe":"warning","anchor":"point","clock":"world","life":1,"priority":"minor",
                "layers":[{"telegraph":telegraph}]
            });
            fx.load_recipes(&crate::DataPath::from_bytes(
                "warning.json",
                recipe.to_string().into_bytes(),
                0,
            ))
        };
        load(None).unwrap();
        for name in ["circle", "ring", "cone", "line", "dash", "rect"] {
            load(Some(name)).unwrap();
        }
        for name in ["rectangle", "Cone"] {
            let error = load(Some(name)).unwrap_err().to_string();
            assert!(
                error.contains("unknown telegraph shape") && error.contains(name),
                "{error}"
            );
        }
    }

    fn priority(text: &str) -> Priority {
        serde_json::from_str(&format!("\"{text}\"")).expect("a priority name")
    }

    #[test]
    fn old_priority_strings_load_as_their_new_tiers() {
        assert_eq!(priority("ambient"), Priority::Ambient);
        assert_eq!(priority("cast"), Priority::Minor);
        assert_eq!(priority("contact"), Priority::Major);
        assert_eq!(priority("ultimate"), Priority::Critical);
        // The new names load too.
        assert_eq!(priority("minor"), Priority::Minor);
        assert_eq!(priority("major"), Priority::Major);
        assert_eq!(priority("critical"), Priority::Critical);
    }

    #[test]
    fn a_recipe_with_the_old_priority_and_order_strings_loads_unchanged() {
        let json = r#"{
            "recipe": "spark", "anchor": "point", "clock": "world", "life": 1.0,
            "priority": "cast", "draw_order": "gameplay_telegraph",
            "layers": [{"quad": {}}]
        }"#;
        let recipe: Recipe = serde_json::from_str(json).expect("an old recipe");
        assert_eq!(recipe.priority, Priority::Minor);
        assert_eq!(recipe.draw_order.queue(), OVERLAY_QUEUE);
        assert!(matches!(recipe.draw_order, Order::Overlay));

        for (old, new) in [("signature", "default"), ("gameplay_telegraph", "overlay")] {
            let order = |text: &str| {
                let json = format!(
                    r#"{{"recipe": "spark", "anchor": "point", "clock": "world", "life": 1.0,
                        "priority": "ambient", "draw_order": "{text}",
                        "layers": [{{"quad": {{}}}}]}}"#
                );
                let recipe: Recipe = serde_json::from_str(&json).expect("a draw order");
                recipe.draw_order.queue()
            };
            assert_eq!(order(old), order(new), "draw order {old} then {new}");
        }
    }

    #[test]
    fn the_instance_tint_colour_reads_its_old_name() {
        let old: Color = serde_json::from_str("\"team\"").expect("the old colour name");
        let new: Color = serde_json::from_str("\"tint\"").expect("the new colour name");
        assert_eq!(old, Color::Tint);
        assert_eq!(new, Color::Tint);
    }
}
