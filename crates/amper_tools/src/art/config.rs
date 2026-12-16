//! `art.json`: one unit's name, budgets, clips, export and pack options, references and style.

use std::{
    collections::BTreeSet,
    fmt::Write as _,
    fs,
    path::{Path, PathBuf},
};

use amper_assets::TexturePacking;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

/// The file `amper art` reads in a unit's folder.
pub const FILE: &str = "art.json";

/// Source inputs, export requirements and review settings for one art unit.
#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct UnitConfig {
    /// Lowercase letters, digits, `_` and `-`: it names the output files.
    pub name: String,
    /// Blender script and its supporting inputs, defaulting to `build.py`.
    #[serde(default)]
    pub build: Build,
    /// Named JSON values supplied to the unit's build script.
    #[serde(default)]
    pub palette: Map<String, Value>,
    /// Resource limits enforced against the imported and packed model.
    pub budgets: Budgets,
    /// Every clip the exported file carries, in review order. Empty for a static model.
    #[serde(default)]
    pub clips: Vec<ClipSpec>,
    /// Required rig names and foot planting metadata for animated models.
    #[serde(default)]
    pub skeleton: Skeleton,
    /// Options for converting the Blender scene into game assets.
    #[serde(default)]
    pub export: Export,
    /// Texture resizing and encoding applied when building the asset pack.
    #[serde(default)]
    pub pack: Pack,
    /// Reference images, relative to the unit folder. The review sheet and the critic see them.
    #[serde(default)]
    pub references: Vec<PathBuf>,
    /// Free text for the critic: the look the unit is aiming at.
    #[serde(default)]
    pub style: String,
    /// Blender render and contact sheet settings.
    #[serde(default)]
    pub review: Review,
    /// Named icon renders from the packed asset. An empty list skips portrait generation.
    #[serde(default, deserialize_with = "portraits")]
    pub portraits: Vec<Portrait>,
    /// Animation frames per second from 1 through 240, defaulting to 30.
    #[serde(default = "default_fps")]
    pub fps: u16,
}

/// One named icon rendered from the packed unit at a chosen pose and camera angle.
#[derive(Clone, Debug, Serialize)]
#[cfg_attr(not(feature = "golden"), allow(dead_code))]
pub struct Portrait {
    /// Case-insensitively unique filename stem of ASCII letters, digits, underscores or hyphens,
    /// excluding `sheet`.
    pub name: String,
    /// Output width and height in pixels, each from 16 through 1024.
    pub size: [u32; 2],
    /// Clip to sample, defaulting to the first configured clip found in the model, if any.
    pub clip: Option<String>,
    /// Finite nonnegative sample time in seconds, defaulting to zero.
    pub seconds: f32,
    /// Horizontal camera angle in degrees, defaulting to 30.
    pub yaw: f32,
    /// Camera elevation in degrees, defaulting to 10.
    pub pitch: f32,
    /// Automatic crop when no bone target is specified, defaulting to bust.
    pub frame: Frame,
    /// Optional bone name and positive finite framing radius in model units.
    pub target: Option<(String, f32)>,
    /// Fraction reserved on each side, from zero inclusive to 0.5 exclusive, defaulting to 0.08.
    pub margin: f32,
    /// Solid RGB bytes from 0 to 255 per channel, or transparency when absent.
    pub background: Option<[u8; 3]>,
}

/// Portion of the model's vertical extent used for automatic portrait framing.
#[derive(Clone, Copy, Debug, Deserialize, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Frame {
    /// Fit the entire model.
    Full,
    /// Frame the upper 45% of the model's height.
    Bust,
    /// Frame the upper 22% of the model's height.
    Head,
}

// Decode fields individually so even type errors identify the portrait and field.
fn portraits<'de, D: serde::Deserializer<'de>>(input: D) -> Result<Vec<Portrait>, D::Error> {
    use serde::de::Error;
    let entries = Vec::<Value>::deserialize(input)?;
    let mut names = BTreeSet::new();
    entries
        .into_iter()
        .enumerate()
        .map(|(i, entry)| {
            let name = entry.get("name").and_then(Value::as_str).unwrap_or("");
            let fail =
                |reason: String| D::Error::custom(format!("portraits[{i}] {name:?}: {reason}"));
            let portrait = Portrait::parse(entry.clone()).map_err(fail)?;
            if !names.insert(portrait.name.to_ascii_lowercase()) {
                return Err(fail("duplicate name".into()));
            }
            Ok(portrait)
        })
        .collect()
}

impl Portrait {
    fn parse(entry: Value) -> Result<Self, String> {
        let Value::Object(mut fields) = entry else {
            return Err("expected an object with name and size".into());
        };
        fn take<T: serde::de::DeserializeOwned>(
            fields: &mut Map<String, Value>,
            key: &str,
        ) -> Result<Option<T>, String> {
            fields
                .remove(key)
                .map(serde_json::from_value)
                .transpose()
                .map_err(|e| format!("{key}: {e}"))
        }
        let name: String = take(&mut fields, "name")?.ok_or("missing name")?;
        if name.is_empty()
            || name.eq_ignore_ascii_case("sheet")
            || !name
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-'))
        {
            return Err("name must use letters, digits, '_' or '-' and cannot be sheet".into());
        }
        let size: [u32; 2] = take(&mut fields, "size")?.ok_or("missing size")?;
        if !size.iter().all(|v| (16..=1024).contains(v)) {
            return Err("size must be 16 to 1024 on each side".into());
        }
        let clip = take(&mut fields, "clip")?;
        let seconds: f32 = take(&mut fields, "seconds")?.unwrap_or(0.);
        let yaw: f32 = take(&mut fields, "yaw")?.unwrap_or(30.);
        let pitch: f32 = take(&mut fields, "pitch")?.unwrap_or(10.);
        let frame = take(&mut fields, "frame")?.unwrap_or(Frame::Bust);
        let margin: f32 = take(&mut fields, "margin")?.unwrap_or(0.08);
        if !seconds.is_finite() || seconds < 0. {
            return Err("seconds must be finite and nonnegative".into());
        }
        if !yaw.is_finite() {
            return Err("yaw must be finite".into());
        }
        if !pitch.is_finite() {
            return Err("pitch must be finite".into());
        }
        if !(0.0..0.5).contains(&margin) {
            return Err("margin must be at least zero and below 0.5".into());
        }
        let target = match (
            take::<String>(&mut fields, "bone")?,
            take::<f32>(&mut fields, "radius")?,
        ) {
            (None, None) => None,
            (Some(bone), Some(radius))
                if !bone.trim().is_empty() && radius.is_finite() && radius > 0. =>
            {
                Some((bone, radius))
            }
            _ => return Err("bone needs a name and a positive finite radius".into()),
        };
        let background = match fields.remove("background") {
            None => None,
            Some(Value::String(s)) if s == "transparent" => None,
            Some(value) => Some(
                serde_json::from_value(value)
                    .map_err(|_| "background must be transparent or three bytes")?,
            ),
        };
        if let Some(key) = fields.keys().next() {
            return Err(format!("unknown field {key}"));
        }
        Ok(Self {
            name,
            size,
            clip,
            seconds,
            yaw,
            pitch,
            frame,
            target,
            margin,
            background,
        })
    }
}
/// Headless Blender entry point, arguments and dependencies for generating the scene.
#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields, default)]
pub struct Build {
    /// Build script path. Relative paths start at the unit folder.
    pub script: PathBuf,
    /// Passed to the script after `--out OUT`. `{out}`, `{export}`, `{unit}` and `{name}` are
    /// replaced.
    pub args: Vec<String>,
    /// Extra import folders for the script, relative to the unit folder.
    pub python_path: Vec<PathBuf>,
    /// Shared build libraries to resolve through `AMPER_ART_KIT_ROOTS`.
    pub kits: Vec<super::kits::Request>,
    /// Extra unit-relative files or directories included in the build input hash.
    pub inputs: Vec<PathBuf>,
}

impl Default for Build {
    fn default() -> Self {
        Self {
            script: "build.py".into(),
            args: Vec::new(),
            python_path: Vec::new(),
            kits: Vec::new(),
            inputs: Vec::new(),
        }
    }
}

/// Limits checked against the exported model and its packed representation.
#[derive(Clone, Debug, Deserialize, Serialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct Budgets {
    /// Triangles over every level-0 mesh.
    pub triangles: u64,
    /// Joints in the skin: the palette the GPU skins with. 0 for a static model.
    pub bones: u64,
    /// GPU texture bytes after packing, every mip level of every texture.
    pub texture_bytes: u64,
    /// Size of the packed `.zpak`.
    pub packed_bytes: u64,
    /// Optional lower bound on total level-zero triangles.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub min_triangles: Option<u64>,
    /// Maximum triangles per required lower-detail level, starting with level one.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub lod_triangles: Option<Vec<u64>>,
    /// Maximum width or height in pixels across packed texture mip levels.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub texture_edge: Option<u32>,
    /// Maximum combined duration of all imported clips in seconds.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub clip_seconds: Option<f32>,
}

impl ClipSpec {
    /// Resolve the Blender action name, falling back to the exported clip name.
    pub fn action(&self) -> &str {
        self.action.as_deref().unwrap_or(&self.name)
    }
}

/// Map a Blender action to an exported animation and its sidecar metadata.
#[derive(Clone, Debug, Deserialize, Serialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct ClipSpec {
    /// Optional source action override when the Blender name differs from the exported name.
    pub action: Option<String>,
    /// Exported clip identifier used by the sidecar and portrait requests.
    pub name: String,
    /// Whether the clip repeats during playback, serialized as `loop`.
    #[serde(rename = "loop")]
    pub looped: bool,
    /// Added to the action's pose markers in the sidecar. Zero-based frames.
    #[serde(default)]
    pub events: Vec<Event>,
    /// Inclusive start and end frame positions for the strike window, ordered within the clip.
    #[serde(default)]
    pub strike: Option<[f32; 2]>,
    /// Nonnegative ground speed in metres per second at normal playback. Zero or omission lets
    /// motion matching estimate speed from foot motion when available.
    #[serde(default)]
    pub cycle_speed: Option<f32>,
}

/// Named marker added to a clip alongside Blender pose markers.
#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Event {
    /// Marker identifier exposed to animation consumers.
    pub name: String,
    /// Zero-based frame position in the clip, allowing subframes.
    pub frame: f32,
}

/// Rig checks and named joints used for foot planting.
#[derive(Clone, Debug, Default, Deserialize, Serialize)]
#[serde(deny_unknown_fields, default)]
pub struct Skeleton {
    /// Bone names that must all be present in the imported skeleton.
    pub required_bones: Vec<String>,
    /// Socket names, each starting with `socket_`.
    pub sockets: Vec<String>,
    /// Left and right ankle bone names for foot planting.
    pub feet: Option<[String; 2]>,
    /// Left and right toe bone names for foot planting.
    pub toes: Option<[String; 2]>,
}
/// Shared exporter settings for baking material colours and optional team coverage into an
/// atlas.
#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Bake {
    /// Square atlas edge in pixels from 32 through 4096.
    pub size: u32,
    /// Material identifying team-coloured surfaces, mutually exclusive with a vertex group.
    pub team_material: Option<String>,
    /// Weighted vertex group defining team coverage instead of a material.
    pub team_group: Option<String>,
    /// Store coverage in base `alpha` by default or `mask_alpha` for the mask channel.
    pub team_channel: Option<String>,
    /// Optional linear RGB preview colour with each component from zero to one.
    pub preview_tint: Option<[f32; 3]>,
}

/// Shared Blender conversion settings or a custom exporter for the unit.
#[derive(Clone, Debug, Default, Deserialize, Serialize)]
#[serde(deny_unknown_fields, default)]
pub struct Export {
    /// Optional texture atlas bake for the shared exporter.
    pub bake: Option<Bake>,
    /// One to 256 strictly decreasing positive triangle targets starting at level zero for the
    /// shared exporter.
    pub lods: Option<Vec<u32>>,
    /// Custom Blender export script, with relative paths resolved from the unit folder. It must
    /// write `{export}/<name>.glb` and, for clips, `{export}/<name>.anim.json`.
    pub script: Option<PathBuf>,
    /// Arguments for that script. `{out}`, `{export}`, `{unit}` and `{name}` are replaced.
    pub args: Vec<String>,
    /// The one armature to summarize, export and review when the scene has several.
    pub armature: Option<String>,
    /// With the shared exporter, a PNG that replaces every material with one embedding it.
    /// `{out}`, `{export}`, `{unit}` and `{name}` are replaced; a relative path is relative to
    /// the unit folder.
    pub texture: Option<String>,
    /// Extras written on that one material.
    pub material_extras: Map<String, Value>,
}

/// Texture size and colour encoding for the engine's packed model.
#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields, default)]
pub struct Pack {
    /// `amper pack --max-texture-size`.
    pub max_texture_size: u32,
    /// `amper pack --color-encoding`: bc7, legacy or rgba8.
    pub color_encoding: String,
}

impl Default for Pack {
    fn default() -> Self {
        Self {
            max_texture_size: 1024,
            color_encoding: "bc7".into(),
        }
    }
}

impl Pack {
    /// Resolve the configured colour encoding to the engine's texture packing mode.
    ///
    /// # Errors
    ///
    /// Rejects unsupported encodings outside `bc7`, `legacy` and `rgba8`.
    pub fn texture_packing(&self) -> Result<TexturePacking, String> {
        crate::pack::texture_packing(&self.color_encoding).map_err(|_| {
            format!(
                "pack.color_encoding is {:?}; expected bc7, legacy or rgba8",
                self.color_encoding
            )
        })
    }
}

/// Blender renderer for review tiles.
#[derive(Clone, Copy, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum Engine {
    /// Use Blender's real-time shaded renderer, the review default.
    Eevee,
    /// Use Blender's viewport renderer for quick shape inspection.
    Workbench,
    /// Use Blender's path tracer for review images.
    Cycles,
}

/// Turntable, pose sampling and Blender quality settings for the contact sheet.
#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields, default)]
pub struct Review {
    /// Views in the turntable row.
    pub turntable: u32,
    /// Frames shown for each clip.
    pub poses: u32,
    /// Tile size in pixels.
    pub tile: u32,
    /// Renderer used to generate the review tiles, defaulting to Eevee.
    pub engine: Engine,
    /// Render sample count for Cycles or Eevee from 1 through 1024, defaulting to 16.
    pub samples: u32,
}

impl Default for Review {
    fn default() -> Self {
        Self {
            turntable: 8,
            poses: 5,
            tile: 320,
            engine: Engine::Eevee,
            samples: 16,
        }
    }
}

fn default_fps() -> u16 {
    30
}

impl UnitConfig {
    /// Reads and validates `<dir>/art.json`. Every problem is listed in the one error.
    pub fn load(dir: &Path) -> Result<Self, String> {
        let config = Self::read(dir)?;
        let path = dir.join(FILE);
        let problems = config.problems(dir);
        if problems.is_empty() {
            return Ok(config);
        }
        let mut message = format!("{} has {} problem(s):", path.display(), problems.len());
        for problem in problems {
            let _ = write!(message, "\n  {problem}");
        }
        Err(message)
    }

    pub(super) fn read(dir: &Path) -> Result<Self, String> {
        let path = dir.join(FILE);
        let text =
            fs::read_to_string(&path).map_err(|error| format!("{}: {error}", path.display()))?;
        let config: Self =
            serde_json::from_str(&text).map_err(|error| format!("{}: {error}", path.display()))?;
        Ok(config)
    }

    /// Collect configuration violations and input path problems relative to the unit directory.
    /// An empty list indicates success.
    pub fn problems(&self, dir: &Path) -> Vec<String> {
        self.validate(Some(dir))
    }

    // Doctor checks each input path separately.
    pub(super) fn validate(&self, dir: Option<&Path>) -> Vec<String> {
        let mut problems = Vec::new();
        let mut problem = |text: String| problems.push(text);
        if self.name.is_empty()
            || !self
                .name
                .bytes()
                .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_' || b == b'-')
        {
            problem(format!(
                "name {:?} must be lowercase letters, digits, '_' or '-'",
                self.name
            ));
        }
        for entry in &self.portraits {
            if let Some(name) = &entry.clip
                && !self.clips.iter().any(|clip| clip.name == *name)
            {
                problem(format!("portrait {:?}: unknown clip {name:?}", entry.name));
            }
            if self.clips.is_empty() && entry.seconds != 0.0 {
                problem(format!(
                    "portrait {:?}: seconds requires a clip",
                    entry.name
                ));
            }
        }
        if !(1..=240).contains(&self.fps) {
            problem(format!("fps {} must be from 1 to 240", self.fps));
        }
        for (i, input) in self.build.inputs.iter().enumerate() {
            if input.is_absolute() || dir.is_some_and(|dir| !dir.join(input).exists()) {
                problem(format!(
                    "build.inputs[{i}]: expected an existing relative file or folder, got {}",
                    input.display()
                ));
            }
        }
        if let Some(dir) = dir
            && !dir.join(&self.build.script).is_file()
        {
            problem(format!(
                "build.script: no file {}",
                dir.join(&self.build.script).display()
            ));
        }
        if let Some(dir) = dir
            && let Some(script) = &self.export.script
            && !dir.join(script).is_file()
        {
            problem(format!(
                "export.script: no file {}",
                dir.join(script).display()
            ));
        }
        if let Some(bake) = &self.export.bake {
            if self.export.texture.is_some() || self.export.script.is_some() {
                problem("export.bake cannot be combined with texture or script".into());
            }
            if !(32..=4096).contains(&bake.size) {
                problem("export.bake.size must be 32 to 4096".into());
            }
            if bake.team_material.is_some() && bake.team_group.is_some() {
                problem("export.bake: choose team_material or team_group".into());
            }
            if !matches!(
                bake.team_channel.as_deref(),
                None | Some("alpha" | "mask_alpha")
            ) {
                problem("export.bake.team_channel must be alpha or mask_alpha".into());
            }
            if bake
                .preview_tint
                .is_some_and(|rgb| rgb.iter().any(|v| !(0.0..=1.0).contains(v)))
            {
                problem("export.bake.preview_tint needs three linear values from 0 to 1".into());
            }
        }
        if let Some(levels) = &self.export.lods
            && (self.export.script.is_some()
                || levels.is_empty()
                || levels.len() > 256
                || levels.contains(&0)
                || levels.windows(2).any(|w| w[0] <= w[1]))
        {
            problem("export.lods requires 1 to 256 decreasing positive triangle targets and the shared exporter".into());
        }
        for (field, value) in [
            ("triangles", self.budgets.triangles),
            ("texture_bytes", self.budgets.texture_bytes),
            ("packed_bytes", self.budgets.packed_bytes),
        ] {
            if value == 0 {
                problem(format!("budgets.{field} must be more than 0"));
            }
        }
        if self.budgets.bones == 0 && !self.clips.is_empty() {
            problem("budgets.bones is 0 (a static model) but clips are listed".into());
        }
        if self.budgets.bones == 0 {
            let skeleton = &self.skeleton;
            for (field, set) in [
                ("required_bones", !skeleton.required_bones.is_empty()),
                ("sockets", !skeleton.sockets.is_empty()),
                ("feet", skeleton.feet.is_some()),
                ("toes", skeleton.toes.is_some()),
            ] {
                if set {
                    problem(format!(
                        "skeleton.{field} needs a skeleton, but budgets.bones is 0 (a static model)"
                    ));
                }
            }
        }
        let mut names = BTreeSet::new();
        for (index, clip) in self.clips.iter().enumerate() {
            if clip.action.as_deref() == Some("") {
                problem(format!("clips[{index}].action must not be empty"));
            }
            if clip.name.is_empty() {
                problem(format!("clips[{index}]: the name is empty"));
            } else if !names.insert(clip.name.as_str()) {
                problem(format!("clips[{index}]: {} is listed twice", clip.name));
            }
            for event in &clip.events {
                if event.name.is_empty() || !event.frame.is_finite() || event.frame < 0.0 {
                    problem(format!(
                        "clips[{index}] {}: event {:?} needs a name and a frame of 0 or more",
                        clip.name, event.name
                    ));
                }
            }
            if clip
                .strike
                .is_some_and(|[a, b]| !(a.is_finite() && b.is_finite() && 0.0 <= a && a <= b))
            {
                problem(format!(
                    "clips[{index}] {}: strike must be [start, end] with 0 <= start <= end",
                    clip.name
                ));
            }
            if clip.cycle_speed.is_some_and(|v| !v.is_finite() || v < 0.0) {
                problem(format!(
                    "clips[{index}] {}: cycle_speed must be 0 or more",
                    clip.name
                ));
            }
        }
        for socket in &self.skeleton.sockets {
            if !socket.starts_with("socket_") {
                problem(format!(
                    "skeleton.sockets: {socket} must start with socket_"
                ));
            }
        }
        if self.pack.max_texture_size == 0 {
            problem("pack.max_texture_size must be more than 0".into());
        }
        if let Err(error) = self.pack.texture_packing() {
            problem(error);
        }
        if !(1..=36).contains(&self.review.turntable) {
            problem(format!(
                "review.turntable {} must be from 1 to 36",
                self.review.turntable
            ));
        }
        if !(1..=12).contains(&self.review.poses) {
            problem(format!(
                "review.poses {} must be from 1 to 12",
                self.review.poses
            ));
        }
        if !(64..=1024).contains(&self.review.tile) {
            problem(format!(
                "review.tile {} must be from 64 to 1024 pixels",
                self.review.tile
            ));
        }
        if !(1..=1024).contains(&self.review.samples) {
            problem(format!(
                "review.samples {} must be from 1 to 1024",
                self.review.samples
            ));
        }
        if let Some(dir) = dir {
            for reference in &self.references {
                let path = dir.join(reference);
                if !path.is_file() {
                    problem(format!("references: no file {}", path.display()));
                }
            }
        }
        problems
    }

    /// Find the first declared clip by exact exported name, or `None` for an unexpected clip.
    pub fn clip(&self, name: &str) -> Option<&ClipSpec> {
        self.clips.iter().find(|clip| clip.name == name)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_dir() -> PathBuf {
        Path::new(env!("CARGO_MANIFEST_DIR")).join("../../tests/art/bobbin")
    }

    fn parse(text: &str) -> Result<UnitConfig, String> {
        serde_json::from_str(text).map_err(|error| error.to_string())
    }

    #[test]
    fn the_sample_unit_config_loads() {
        let config = UnitConfig::load(&sample_dir()).unwrap();
        assert_eq!(config.name, "bobbin");
        assert_eq!(config.clips.len(), 1);
        assert!(config.clips[0].looped);
        assert_eq!(config.references, [PathBuf::from("reference.png")]);
    }

    #[test]
    fn unknown_and_missing_fields_are_named() {
        let error = parse(r#"{"name":"a","budgets":{"triangles":1,"bones":1,"texture_bytes":1,"packed_bytes":1},"colour":1}"#)
            .unwrap_err();
        assert!(error.contains("unknown field `colour`"), "{error}");
        let error = parse(r#"{"name":"a","budgets":{"triangles":1,"bones":1,"packed_bytes":1}}"#)
            .unwrap_err();
        assert!(error.contains("missing field `texture_bytes`"), "{error}");
        let error = parse(r#"{"name":"a","budgets":{"triangles":1,"bones":1,"texture_bytes":1,"packed_bytes":1},"clips":[{"name":"idle"}]}"#)
            .unwrap_err();
        assert!(error.contains("missing field `loop`"), "{error}");
    }

    #[test]
    fn every_problem_is_listed_with_its_field() {
        let config = parse(
            r#"{"name":"Bad Name","fps":0,
                "budgets":{"triangles":0,"bones":0,"texture_bytes":1,"packed_bytes":1},
                "clips":[{"name":"idle","loop":true},{"name":"idle","loop":false,"strike":[4,2]}],
                "skeleton":{"sockets":["head"]},
                "pack":{"color_encoding":"jpeg","max_texture_size":0},
                "review":{"turntable":0,"tile":8},
                "references":["missing.png"]}"#,
        )
        .unwrap();
        let problems = config.problems(&sample_dir()).join("\n");
        for expected in [
            "name \"Bad Name\"",
            "fps 0",
            "budgets.triangles must be more than 0",
            "budgets.bones is 0 (a static model) but clips are listed",
            "clips[1]: idle is listed twice",
            "clips[1] idle: strike",
            "skeleton.sockets: head must start with socket_",
            "pack.max_texture_size",
            "pack.color_encoding is \"jpeg\"",
            "review.turntable 0",
            "review.tile 8",
            "references: no file",
        ] {
            assert!(
                problems.contains(expected),
                "missing {expected:?} in:\n{problems}"
            );
        }
    }

    #[test]
    fn a_skeleton_needs_a_skinned_unit() {
        let config = parse(
            r#"{"name":"rock",
                "budgets":{"triangles":1,"bones":0,"texture_bytes":1,"packed_bytes":1},
                "skeleton":{"required_bones":["root"],"sockets":["socket_top"],
                            "feet":["l","r"],"toes":["l","r"]}}"#,
        )
        .unwrap();
        let problems = config.problems(&sample_dir()).join("\n");
        for field in ["required_bones", "sockets", "feet", "toes"] {
            assert!(
                problems.contains(&format!("skeleton.{field} needs a skeleton")),
                "missing skeleton.{field} in:\n{problems}"
            );
        }
    }

    #[test]
    fn a_load_error_names_the_file() {
        let error = UnitConfig::load(Path::new("/nonexistent-unit")).unwrap_err();
        assert!(error.contains("/nonexistent-unit/art.json"), "{error}");
    }
}
