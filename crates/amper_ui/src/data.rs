use crate::expand::{Env, Origin, Site, is_name, merge_patch, substitute, substitute_properties};
use crate::mobile::SizeClass;
use crate::world::{LabelEffects, LabelOutline, LabelShadow, LabelStyle};
use crate::{Easing, Kind, LayerName, Model, Rgba, SlotId, TextRef, Value};
use amper_client_core::{DataPath, Error, IdMap};
use glam::Vec2;
use serde::Deserialize;
use serde_json::{Map, Value as Json};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use taffy::prelude::*;

/// The smallest text size without a theme `min_font_size`, in reference pixels (2560 by 1440).
pub const MIN_FONT_SIZE: f32 = 22.0;

/// The most theme token references one resolve may expand, counting each reuse: the whole
/// theme at each screen load, or one style a node names. Tokens that name each other many
/// times over (ten names a level, eleven levels deep) would otherwise take hours.
const MAX_EXPANSIONS: usize = 65_536;

/// Theme tokens being resolved: the names open now, outermost first, to catch a cycle, and
/// how many references were expanded, against [MAX_EXPANSIONS].
#[derive(Default)]
struct Expanding {
    chain: Vec<String>,
    expansions: usize,
}

#[derive(Default, Clone)]
pub struct ScreenAssets {
    tokens: Json,
    pub(crate) aliases: Option<Vec<String>>,
    fallbacks: IdMap<String, Vec<String>>,
    theme_file: String,
    pub(crate) number_style: Option<LabelStyle>,
    pub(crate) theme_changed: bool,
    strings: IdMap<String, String>,
    fragments: IdMap<String, Fragment>,
    counts: IdMap<String, i64>,
    /// The files read into these assets, for live reload.
    #[cfg(all(feature = "dev", not(target_arch = "wasm32")))]
    pub(crate) files: crate::source::Files,
}

/// A loaded fragment: a node template with a `root` (and optional `params`), or theme
/// tokens to merge.
#[derive(Clone)]
struct Fragment {
    json: Json,
    /// The file it came from, for errors and node origins.
    file: Arc<str>,
}

impl Fragment {
    /// What an instance binds: each parameter takes its argument or else its default. `None`
    /// for a fragment without `params`, whose strings are never filled.
    fn bind(&self, name: &str, args: Option<Map<String, Json>>) -> Result<Option<Env>, String> {
        let Some(params) = self.json.get("params") else {
            return match args.as_ref().and_then(|args| args.keys().next()) {
                Some(arg) => Err(format!("fragment {name} has no parameter {arg}")),
                None => Ok(None),
            };
        };
        let Json::Object(params) = params else {
            return Err(format!("fragment {name}: params must be an object"));
        };
        let mut args = args.unwrap_or_default();
        let mut env = Env::with_capacity(params.len());
        for (param, default) in params {
            if !is_name(param) {
                return Err(format!(
                    "fragment {name}: {param:?} is not a parameter name"
                ));
            }
            let value = match args.remove(param) {
                Some(value) => value,
                None if !default.is_null() => default.clone(),
                None => return Err(format!("fragment {name} needs argument {param}")),
            };
            env.push((param.clone(), value));
        }
        match args.keys().next() {
            Some(arg) => Err(format!("fragment {name} has no parameter {arg}")),
            None => Ok(Some(env)),
        }
    }
}

pub(crate) const DEFAULT_LINE_HEIGHT: f32 = 1.2;

fn text_colour(value: Option<&Json>, field: &str) -> Result<(), String> {
    if value.and_then(Json::as_array).is_some_and(|channels| {
        matches!(channels.len(), 3 | 4)
            && channels
                .iter()
                .all(|c| c.as_f64().is_some_and(|n| (0.0..=255.0).contains(&n)))
    }) {
        Ok(())
    } else {
        Err(format!("{field} requires RGB or RGBA channels in [0, 255]"))
    }
}

fn text_setting(
    value: Option<&Json>,
    field: &str,
    min: f64,
    max: f64,
) -> Result<Option<f32>, String> {
    value
        .map(|v| {
            v.as_f64()
                .filter(|n| (min..=max).contains(n))
                .map(|n| n as f32)
                .ok_or_else(|| format!("{field} must be a finite number in [{min}, {max}]"))
        })
        .transpose()
}

/// Registered OpenType layout tags. A registered feature may be absent in a
/// particular font, in which case the shaper leaves that face unchanged.
pub(crate) fn font_features(value: Option<&Json>) -> Result<cosmic_text::FontFeatures, String> {
    const TAGS: &str = "aalt abvf abvm abvs afrc akhn blwf blwm blws c2pc c2sc calt case ccmp cfar
        chws cjct clig cpct cpsp cswh curs dist dlig dnom dtls expt falt fin2 fin3 fina flac frac fwid
        half haln halt hist hkna hlig hngl hojo hwid init isol ital jalt jp04 jp78 jp83 jp90 kern
        lfbd liga ljmo lnum locl ltra ltrm mark med2 medi mgrk mkmk mset nalt nlck nukt numr onum
        opbd ordn ornm palt pcap pkna pnum pref pres pstf psts pwid qwid rand rclt rkrf rlig rphf
        rtbd rtla rtlm ruby rvrn salt sinf size smcp smpl ssty stch subs sups swsh titl tjmo tnam
        tnum trad twid unic valt vatu vchw vert vhal vjmo vkna vkrn vpal vrt2 vrtr zero";
    let mut features = cosmic_text::FontFeatures::new();
    let Some(value) = value else {
        return Ok(features);
    };
    for (name, value) in value.as_object().ok_or("features must be an object")? {
        let unknown = || format!("features: unknown OpenType tag {name:?}");
        let tag: &[u8; 4] = name.as_bytes().try_into().map_err(|_| unknown())?;
        let numbered = name
            .get(2..)
            .and_then(|s| s.parse::<u8>().ok())
            .filter(|_| tag[2].is_ascii_digit() && tag[3].is_ascii_digit());
        if !TAGS.split_ascii_whitespace().any(|t| t == name)
            && !matches!(
                (&tag[..2], numbered),
                (b"ss", Some(1..=20)) | (b"cv", Some(1..=99))
            )
        {
            return Err(unknown());
        }
        let number = value
            .as_u64()
            .and_then(|n| u32::try_from(n).ok())
            .ok_or_else(|| format!("features.{name} requires an unsigned 32-bit integer"))?;
        features.set(cosmic_text::FeatureTag::new(tag), number);
    }
    Ok(features)
}

fn font_weight(fields: &mut Map<String, Json>) -> Result<Option<u16>, String> {
    fields
        .remove("weight")
        .or_else(|| fields.remove("font_weight"))
        .map(|value| {
            value
                .as_u64()
                .filter(|n| (1..=1000).contains(n))
                .map(|n| n as u16)
                .ok_or_else(|| "weight must be an integer in [1, 1000]".into())
        })
        .transpose()
}

fn check_aliases(
    chains: &IdMap<String, Vec<String>>,
    known: impl Fn(&str) -> bool,
) -> Result<(), String> {
    for (name, chain) in chains {
        for alias in std::iter::once(name).chain(chain) {
            if !known(alias) {
                return Err(format!("font_fallbacks: unknown alias {alias:?}"));
            }
        }
    }
    Ok(())
}

impl ScreenAssets {
    pub(crate) fn has_theme(&self) -> bool {
        !self.tokens.is_null()
    }

    pub(crate) fn validate_fonts(&self, text: &crate::text::Text) -> Result<(), String> {
        check_aliases(&self.fallbacks, |name| text.has_alias(name))
            .map_err(|e| format!("{}: {e}", self.theme_file))
    }

    /// Register aliases before using them in ordered `font_fallbacks` lists. Set `number_style` to a
    /// theme token for floating numbers. Both settings are optional.
    /// The theme floor `min_text_px` accepts 0–256 logical pixels (default 0). A node can
    /// override it. Style `line_height` is a font-size multiplier from 0.5 to 4 (default 1.2).
    /// OpenType `features` map supported four-byte tags to unsigned 32-bit values. Omit the map
    /// for normal shaping.
    pub fn load_theme(&mut self, path: &DataPath) -> Result<(), Error> {
        amper_client_core::heap_scope!(Ui);
        let tokens = path.json::<Map<String, Json>>()?;
        text_setting(tokens.get("min_text_px"), "min_text_px", 0.0, 256.0)
            .map_err(|e| path.error(e))?;
        let fallbacks = tokens
            .get("font_fallbacks")
            .map(|v| {
                serde_json::from_value::<std::collections::BTreeMap<String, Vec<String>>>(v.clone())
                    .map_err(|e| path.error(format!("font_fallbacks: {e}")))
            })
            .transpose()?
            .unwrap_or_default()
            .into_iter()
            .collect();
        if let Some(aliases) = &self.aliases {
            check_aliases(&fallbacks, |name| aliases.iter().any(|a| a == name))
                .map_err(|e| path.error(e))?;
        }
        let theme = Self {
            tokens: tokens.into(),
            fallbacks,
            ..Default::default()
        };
        self.number_style = theme
            .compile_number_style()
            .map_err(|e| path.error(format!("number_style: {e}")))?;
        self.theme_changed = true;
        self.theme_file = path.as_path().display().to_string();
        self.fallbacks = theme.fallbacks;
        self.tokens = theme.tokens;
        #[cfg(all(feature = "dev", not(target_arch = "wasm32")))]
        self.files.note(crate::source::Role::Theme, path);
        Ok(())
    }

    fn compile_number_style(&self) -> Result<Option<LabelStyle>, String> {
        let Some(value) = self.tokens.get("number_style") else {
            return Ok(None);
        };
        let name = value
            .as_str()
            .filter(|s| !s.is_empty())
            .ok_or("expected a style name")?;
        let mut value = self.resolve(self.token(name)?.clone())?;
        let fields = value.as_object_mut().ok_or("expected a text style")?;
        if fields.get("size").is_some_and(Json::is_number)
            && let Some(size) = fields.remove("size")
        {
            fields.insert("font_size".into(), size);
        }
        for (source, target) in [("outline", "text_outline"), ("shadow", "text_shadow")] {
            if let Some(v) = fields.remove(source)
                && fields.insert(target.into(), v).is_some()
            {
                return Err(format!("duplicate {target}"));
            }
        }
        let features = font_features(fields.remove("features").as_ref())?;
        let weight = font_weight(fields)?;
        let line_height = text_setting(
            fields.remove("line_height").as_ref(),
            "line_height",
            0.5,
            4.,
        )?
        .unwrap_or(DEFAULT_LINE_HEIGHT);
        let floor = text_setting(
            fields.remove("min_text_px").as_ref(),
            "min_text_px",
            0.,
            256.,
        )?
        .unwrap_or_default();
        let doc: StyleDoc = serde_json::from_value(value).map_err(|e| e.to_string())?;
        let size = doc.text_size.unwrap_or(22.);
        if !(22.0..=512.0).contains(&size) {
            return Err("font_size must be in [22, 512]".into());
        }
        let mut style = WorldLabelDoc {
            font: doc.font,
            font_size: size.round() as u16,
            colour: doc.colour,
            outline: doc.text_outline,
            shadow: doc.text_shadow.map(|s| WorldShadowDoc {
                colour: s.colour,
                offset: s.offset,
                softness: s.softness,
            }),
        }
        .compile()?;
        style.font.features = features;
        style.font.weight = weight;
        style.font.tabular = doc.tabular;
        style.font.spacing_bits = doc.letter_spacing.to_bits();
        style.font.line_height_bits = line_height.to_bits();
        style.font.min_text_px_bits = floor.to_bits();
        style.font.fallbacks = self
            .fallbacks
            .get(&style.font.family)
            .cloned()
            .unwrap_or_default();
        Ok(Some(style))
    }

    pub fn load_strings(&mut self, path: &DataPath) -> Result<(), Error> {
        amper_client_core::heap_scope!(Ui);
        self.strings = path.json()?;
        #[cfg(all(feature = "dev", not(target_arch = "wasm32")))]
        self.files.note(crate::source::Role::Strings, path);
        Ok(())
    }

    /// Registers fragment `name`: a node template (`{"root": node}`, with optional `"params"`)
    /// that screens place with `{"fragment": name}`, or theme tokens that a screen listing
    /// `name` in its `fragments` merges into the theme.
    pub fn load_fragment(&mut self, name: &str, path: &DataPath) -> Result<(), Error> {
        amper_client_core::heap_scope!(Ui);
        let fragment = Fragment {
            json: path.json()?,
            file: path.as_path().display().to_string().into(),
        };
        self.fragments.insert(name.into(), fragment);
        #[cfg(all(feature = "dev", not(target_arch = "wasm32")))]
        self.files
            .note(crate::source::Role::Fragment(name.into()), path);
        Ok(())
    }

    /// Names a number that a `for` block in a screen can use as its `count` or `from`: how many
    /// shop slots or players there are, so the screen file does not copy a game constant.
    /// Screens loaded afterwards see it; setting a name again replaces its value.
    pub fn set_count(&mut self, name: &str, count: usize) {
        amper_client_core::heap_scope!(Ui);
        self.counts
            .insert(name.to_owned(), i64::try_from(count).unwrap_or(i64::MAX));
    }

    fn count(&self, count: &CountDoc) -> Result<i64, String> {
        match count {
            CountDoc::Number(n) => Ok(*n),
            CountDoc::Name(name) => self.counts.get(name).copied().ok_or_else(|| {
                format!("unknown count {name}; a game names it with ScreenAssets::set_count")
            }),
        }
    }

    /// The smallest text size a screen may ask for, in reference pixels: the theme's
    /// `min_font_size`, or [MIN_FONT_SIZE] when the theme does not give one.
    fn min_font_size(&self) -> f32 {
        self.tokens
            .get("min_font_size")
            .and_then(Json::as_f64)
            .map_or(MIN_FONT_SIZE, |size| (size as f32).clamp(1.0, 512.0))
    }

    fn localized(&self, text: String) -> Result<String, String> {
        match text.strip_prefix('@') {
            Some(key) => self
                .strings
                .get(key)
                .cloned()
                .ok_or_else(|| format!("unknown UI string {key}")),
            None => Ok(text),
        }
    }

    fn token(&self, name: &str) -> Result<&Json, String> {
        name.trim_start_matches('$')
            .split('.')
            .try_fold(&self.tokens, |value, part| value.get(part))
            .ok_or_else(|| format!("unknown theme token {name}"))
    }

    /// Replaces theme tokens with their values. An object with `"extends"` (a token, or a list
    /// of them) starts from the objects those tokens name, each patching the one before, and
    /// its own fields patch the result: objects merge field by field and `null` removes one.
    fn resolve(&self, value: Json) -> Result<Json, String> {
        self.resolve_in(value, 0, &mut Expanding::default())
    }

    fn resolve_in(
        &self,
        value: Json,
        depth: usize,
        expanding: &mut Expanding,
    ) -> Result<Json, String> {
        if depth > 24 {
            return Err("theme token chain exceeds 24 levels".into());
        }
        match value {
            Json::String(ref name) if name.starts_with('$') => {
                if let Some(at) = expanding.chain.iter().position(|open| open == name) {
                    let mut cycle = expanding.chain[at..].join(" -> ");
                    cycle.push_str(" -> ");
                    cycle.push_str(name);
                    return Err(format!("theme tokens form a cycle: {cycle}"));
                }
                expanding.expansions += 1;
                if expanding.expansions > MAX_EXPANSIONS {
                    return Err(format!(
                        "theme tokens expand more than {MAX_EXPANSIONS} times; {name} is reached \
                         through too many references"
                    ));
                }
                let token = self.token(name)?.clone();
                expanding.chain.push(name.clone());
                let resolved = self.resolve_in(token, depth + 1, expanding);
                expanding.chain.pop();
                resolved
            }
            Json::Array(values) => values
                .into_iter()
                .map(|v| self.resolve_in(v, depth + 1, expanding))
                .collect(),
            Json::Object(mut values) => {
                let Some(extends) = values.remove("extends") else {
                    return values
                        .into_iter()
                        .map(|(k, v)| Ok((k, self.resolve_in(v, depth + 1, expanding)?)))
                        .collect();
                };
                let names = match extends {
                    Json::Array(names) => names,
                    name => vec![name],
                };
                let mut base = Json::Object(Map::new());
                for name in names {
                    let name = match name {
                        Json::String(name) if name.starts_with('$') => name,
                        _ => {
                            return Err(
                                "extends takes theme tokens ($name) or a list of them".into()
                            );
                        }
                    };
                    let parent =
                        self.resolve_in(Json::String(name.clone()), depth + 1, expanding)?;
                    if !parent.is_object() {
                        return Err(format!("extends {name}: not an object"));
                    }
                    merge_patch(&mut base, parent);
                }
                merge_patch(
                    &mut base,
                    self.resolve_in(Json::Object(values), depth + 1, expanding)?,
                );
                Ok(base)
            }
            value => Ok(value),
        }
    }

    pub(crate) fn colour(&self, token: &str) -> Option<Rgba> {
        let first = if token.contains('.') {
            self.token(token).ok()?
        } else {
            self.tokens
                .get("colours")?
                .get(token.trim_start_matches('$'))?
        };
        // Dynamic colour bindings use a direct token. Aliases are expanded during load.
        serde_json_colour(first)
    }
}

fn serde_json_colour(value: &Json) -> Option<Rgba> {
    let components = value.as_array()?;
    if !(3..=4).contains(&components.len()) {
        return None;
    }
    let mut rgba = [1.0; 4];
    for (out, component) in rgba.iter_mut().zip(components) {
        *out = component.as_f64()? as f32;
    }
    Some(normalized(rgba, components.len()))
}

fn normalized(mut rgba: Rgba, count: usize) -> Rgba {
    if rgba[..count].iter().any(|v| *v > 1.0) {
        for channel in &mut rgba[..count] {
            *channel /= 255.0;
        }
    }
    rgba.map(|v| v.clamp(0.0, 1.0))
}

fn merge(base: &mut Json, patch: Json) {
    match (base, patch) {
        (Json::Object(base), Json::Object(patch)) => {
            for (k, v) in patch {
                merge(base.entry(k).or_insert(Json::Null), v);
            }
        }
        (base, patch) => *base = patch,
    }
}

#[derive(Deserialize)]
struct Document {
    enter: Option<Animation>,
    exit: Option<Animation>,
    #[serde(default)]
    min_text_px: f32,
    /// The most logical pixels one layout unit takes, before the player's own UI scale.
    #[serde(default)]
    max_scale: Option<f32>,
    #[serde(default)]
    no_truncation: bool,
    #[serde(default)]
    sounds: Json,
    screen: String,
    layer: LayerName,
    root: Json,
    #[serde(default)]
    fragments: Vec<String>,
    default_focus: Option<String>,
    on_back: Option<String>,
    #[serde(default)]
    world_labels: Map<String, Json>,
    /// The window shapes the screen adapts to, in order, or a theme token naming them.
    #[serde(default)]
    size_classes: Json,
}

/// `{"for": {...}}`: nodes stamped once per index when the screen loads.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ForDoc {
    /// The placeholder name the index fills, `i` unless given.
    #[serde(default = "default_index")]
    index: String,
    count: CountDoc,
    /// The first index, 0 unless given.
    #[serde(default)]
    from: CountDoc,
    nodes: Vec<Json>,
}

fn default_index() -> String {
    "i".into()
}

/// A number written in the screen, or the name of one the game set with
/// [ScreenAssets::set_count].
#[derive(Deserialize)]
#[serde(untagged)]
enum CountDoc {
    Number(i64),
    Name(String),
}

impl Default for CountDoc {
    fn default() -> Self {
        Self::Number(0)
    }
}

/// The most passes one `for` block may make.
const MAX_COUNT: i64 = 4096;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct WorldLabelDoc {
    #[serde(default)]
    font: String,
    #[serde(default = "world_label_size")]
    font_size: u16,
    colour: Option<Colour>,
    outline: Option<OutlineDoc>,
    shadow: Option<WorldShadowDoc>,
}

fn world_label_size() -> u16 {
    22
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct WorldShadowDoc {
    colour: Colour,
    offset: [f32; 2],
    #[serde(default)]
    softness: f32,
}

impl WorldLabelDoc {
    fn compile(self) -> Result<LabelStyle, &'static str> {
        if !(22..=512).contains(&self.font_size) {
            return Err("font_size must be in [22, 512]");
        }
        let effects = LabelEffects {
            outline: self.outline.map(|outline| LabelOutline {
                width: outline.width,
                colour: outline.colour.rgba(),
            }),
            shadow: self.shadow.map(|shadow| LabelShadow {
                offset: shadow.offset,
                colour: shadow.colour.rgba(),
                softness: shadow.softness,
            }),
        };
        if !effects.valid() {
            return Err(
                "outline width and shadow softness must be in [0, 4], and shadow offset must be finite",
            );
        }
        Ok(LabelStyle {
            font: FontStyle {
                family: self.font,
                size: self.font_size,
                ..Default::default()
            },
            colour: self.colour.map_or([1.0; 4], Colour::rgba),
            effects,
        })
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum WidgetKind {
    Box,
    Text,
    Image,
    Icon,
    Nine,
    Button,
    Toggle,
    Slider,
    Select,
    List,
    Scroll,
    TextInput,
    Progress,
    Bar,
    Radial,
    Tooltip,
    Custom,
    Repeat,
}

impl WidgetKind {
    pub(crate) fn scrolls(self) -> bool {
        matches!(self, Self::Scroll | Self::List)
    }

    pub(crate) fn focusable(self) -> bool {
        matches!(
            self,
            Self::Button | Self::Toggle | Self::Slider | Self::Select | Self::TextInput
        )
    }

    pub(crate) fn has_text(self) -> bool {
        matches!(
            self,
            Self::Text
                | Self::Button
                | Self::Toggle
                | Self::Select
                | Self::TextInput
                | Self::Tooltip
        )
    }

    fn binding_kinds(self) -> &'static [Kind] {
        match self {
            Self::Progress | Self::Bar | Self::Radial | Self::Slider => &[Kind::Float],
            Self::Image | Self::Icon | Self::Nine | Self::TextInput => &[Kind::Text],
            Self::Toggle => &[Kind::Bool],
            Self::Select => &[Kind::Int],
            Self::List | Self::Repeat => &[Kind::List],
            _ => &[Kind::Text, Kind::Int, Kind::Float, Kind::Bool],
        }
    }
}

#[derive(Clone, Copy, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Pop {
    pub scale: f32,
    pub flash: Rgba,
    pub seconds: f32,
}
#[derive(Clone, Copy, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Drain {
    pub delay: f32,
    pub seconds: f32,
    pub colour: Rgba,
}
#[derive(Clone, Copy, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Shake {
    pub pixels: f32,
    pub seconds: f32,
}

#[derive(Clone, Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
struct Properties {
    enter: Option<Animation>,
    exit: Option<Animation>,
    momentum: bool,
    scrollbar: bool,
    tab: Option<u32>,
    panel: Option<u32>,
    sounds: Json,
    pop: Option<Pop>,
    drain: Option<Drain>,
    shake: Option<Shake>,
    id: String,
    bind: Option<String>,
    list: Option<String>,
    item: Option<Json>,
    children: Vec<Json>,
    widget: Option<String>,
    label: String,
    accessible_name: String,
    accessible_description: String,
    text: String,
    image: String,
    style: Json,
    visible: Option<BindingDoc>,
    enabled: Option<BindingDoc>,
    state_bind: Option<String>,
    colour: Option<Colour>,
    colour_bind: Option<String>,
    threshold_bind: Option<String>,
    measure_bind: Option<String>,
    position_bind: PositionDoc,
    shape: Shape,
    on: Actions,
    nav: Navigation,
    coordinates: Coordinates,
    interactive: bool,
    password: bool,
    autofill: Option<crate::Autofill>,
    row_height: Option<f32>,
    options: Vec<String>,
    size_classes: Map<String, Json>,
}

/// What a node changes under one size class.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ClassDoc {
    /// Patched over the node's own style, as a JSON merge patch.
    #[serde(default)]
    style: Json,
    /// Replaces the node's own `visible`.
    visible: Option<BindingDoc>,
}

#[derive(Clone, Deserialize)]
#[serde(untagged)]
enum BindingDoc {
    Name(String),
    Literal(bool),
}

#[derive(Clone, Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
struct PositionDoc {
    x: Option<String>,
    y: Option<String>,
    width: Option<String>,
    height: Option<String>,
}

#[derive(Clone, Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub(crate) struct Actions {
    activate: Option<String>,
    change: Option<String>,
    submit: Option<String>,
}

#[derive(Clone, Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub(crate) struct Navigation {
    pub(crate) next: Option<Box<str>>,
    pub(crate) previous: Option<Box<str>>,
    pub(crate) left: Option<Box<str>>,
    pub(crate) right: Option<Box<str>>,
    pub(crate) up: Option<Box<str>>,
    pub(crate) down: Option<Box<str>>,
}

#[derive(Clone, Copy, Default, Deserialize)]
#[serde(rename_all = "snake_case")]
enum Shape {
    #[default]
    Bar,
    Radial,
}

#[derive(Clone, Copy, Default, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum Coordinates {
    #[default]
    Local,
    Viewport,
}

#[derive(Clone, Copy, Deserialize)]
#[serde(untagged)]
enum Colour {
    Rgb([f32; 3]),
    Rgba(Rgba),
}

impl Colour {
    fn rgba(self) -> Rgba {
        match self {
            Self::Rgb([r, g, b]) => normalized([r, g, b, 1.0], 3),
            Self::Rgba(v) => normalized(v, 4),
        }
    }
}

#[derive(Clone, Copy, Default, Deserialize)]
#[serde(rename_all = "snake_case")]
enum Axis {
    Row,
    #[default]
    Column,
}

#[derive(Clone, Copy, Deserialize)]
#[serde(rename_all = "snake_case")]
enum Alignment {
    Start,
    Center,
    End,
    Stretch,
    SpaceBetween,
    SpaceAround,
    SpaceEvenly,
}

#[derive(Clone, Copy, Deserialize)]
#[serde(rename_all = "snake_case")]
enum Anchor {
    TopLeft,
    TopCenter,
    TopRight,
    Left,
    Center,
    Right,
    BottomLeft,
    BottomCenter,
    BottomRight,
}

impl Anchor {
    fn alignment(self) -> Vec2 {
        use Anchor::*;
        let x = match self {
            TopLeft | Left | BottomLeft => 0.0,
            TopCenter | Center | BottomCenter => 0.5,
            _ => 1.0,
        };
        let y = match self {
            TopLeft | TopCenter | TopRight => 0.0,
            Left | Center | Right => 0.5,
            _ => 1.0,
        };
        Vec2::new(x, y)
    }
}

#[derive(Clone, Deserialize)]
#[serde(untagged)]
enum Length {
    Fixed(f32),
    Named(String),
}

impl Length {
    fn dimension<
        T: taffy::style_helpers::FromLength
            + taffy::style_helpers::FromPercent
            + taffy::style_helpers::TaffyAuto,
    >(
        &self,
    ) -> Result<T, String> {
        match self {
            Self::Fixed(v) if v.is_finite() && *v >= 0.0 => Ok(length(*v)),
            Self::Named(v) if v == "auto" => Ok(auto()),
            Self::Named(v) if v.ends_with('%') => {
                let part = v
                    .trim_end_matches('%')
                    .parse::<f32>()
                    .map_err(|_| format!("invalid length {v}"))?;
                if !part.is_finite() || part < 0.0 {
                    return Err(format!("invalid length {v}"));
                }
                Ok(percent(part / 100.0))
            }
            _ => Err("length must be finite nonnegative pixels, a percentage, or auto".into()),
        }
    }
}

#[derive(Clone, Copy, Default, Deserialize)]
#[serde(rename_all = "snake_case")]
enum PositionDocKind {
    #[default]
    Relative,
    Absolute,
}

/// How text is drawn when it exceeds its box.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TextOverflow {
    Clip,
    Ellipsis,
}

#[derive(Clone, Copy, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Sheet {
    columns: u16,
    rows: u16,
    frames: u16,
    fps: f32,
    #[serde(default, rename = "loop")]
    repeat: bool,
    #[serde(default)]
    ping_pong: bool,
}

#[test]
fn sheet_once_holds_the_final_cell() {
    let mut sheet = Sheet {
        columns: 3,
        rows: 1,
        frames: 3,
        fps: 1.,
        repeat: false,
        ping_pong: false,
    };
    assert_eq!(sheet.cell(20.)[2], 2);
    sheet.ping_pong = true;
    assert_eq!(sheet.cell(3.)[2], 1);
    assert_eq!(sheet.cell(20.)[2], 0);
}

impl Sheet {
    /// Whether another cell comes after the one shown `seconds` into the playback.
    pub(crate) fn runs(self, seconds: f64) -> bool {
        let count = u32::from(self.frames);
        let last = if self.ping_pong {
            2 * (count - 1)
        } else {
            count - 1
        };
        count > 1 && (self.repeat || seconds * f64::from(self.fps) < f64::from(last))
    }

    pub(crate) fn cell(self, seconds: f64) -> [u32; 3] {
        let count = u32::from(self.frames);
        let period = if self.ping_pong && count > 1 {
            2 * (count - 1)
        } else {
            count
        };
        let tick = (seconds * f64::from(self.fps)).floor() as u64;
        let phase = if self.repeat {
            (tick % u64::from(period)) as u32
        } else {
            tick.min(u64::from(period)) as u32
        };
        let index = if self.ping_pong && phase >= count {
            period - phase
        } else {
            phase.min(count - 1)
        };
        [self.columns.into(), self.rows.into(), index]
    }
}

#[derive(Clone, Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
struct StyleDoc {
    wrap_grid: bool,
    size: Option<[Length; 2]>,
    min_size: Option<[Length; 2]>,
    max_size: Option<[Length; 2]>,
    flex: Axis,
    grow: f32,
    shrink: f32,
    gap: f32,
    padding: f32,
    margin: f32,
    align: Option<Alignment>,
    justify: Option<Alignment>,
    position: PositionDocKind,
    anchor: Option<Anchor>,
    inset: Option<f32>,
    left: Option<f32>,
    top: Option<f32>,
    right: Option<f32>,
    bottom: Option<f32>,
    columns: Vec<Length>,
    rows: Vec<Length>,
    background: Option<Colour>,
    border: Option<Colour>,
    border_width: f32,
    radius: f32,
    opacity: Option<f32>,
    letter_spacing: f32,
    tile: bool,
    tile_scale: Option<f32>,
    blend: Option<String>,
    rotate: Option<f32>,
    pivot: Option<[f32; 2]>,
    mask: Option<String>,
    colour: Option<Colour>,
    ready: Option<Colour>,
    /// Background while the node's `state_bind` is true. Other nodes keep their own background.
    selected_background: Option<Colour>,
    /// Text colour while the node's `state_bind` is true, for the node and what it contains.
    selected_colour: Option<Colour>,
    font: String,
    #[serde(rename = "font_size")]
    text_size: Option<f32>,
    wrap: bool,
    overflow: Option<TextOverflow>,
    focus_ring: Option<Colour>,
    sheet: Option<Sheet>,
    slice: Option<f32>,
    /// Digits of equal width in running text. A string of only digits and separators
    /// already has them.
    tabular: bool,
    /// A two-colour background in place of `background`.
    gradient: Option<GradientDoc>,
    text_shadow: Option<ShadowDoc>,
    text_glow: Option<GlowDoc>,
    text_gradient: Option<TextGradientDoc>,
    text_outline: Option<OutlineDoc>,
    /// A registered image drawn nine-sliced (by `slice`) over the background: a skin.
    image: Option<String>,
    /// Multiplies an image, icon or nine node's pixels, and the skin `image`.
    tint: Option<Colour>,
    /// What changes while the node is selected, hovered, pressed or disabled.
    states: StatesDoc,
    /// Blends from one state's look to the next instead of switching.
    transition: Option<TransitionDoc>,
}

#[derive(Clone, Copy, Deserialize)]
#[serde(deny_unknown_fields)]
struct GradientDoc {
    from: Colour,
    to: Colour,
    /// Degrees, as CSS counts them: 0 runs bottom to top, 90 left to right, 180 (the
    /// default) top to bottom.
    #[serde(default = "down")]
    angle: f32,
}

fn down() -> f32 {
    180.0
}

impl GradientDoc {
    fn gradient(self) -> Gradient {
        Gradient {
            from: self.from.rgba(),
            to: self.to.rgba(),
            angle: if self.angle.is_finite() {
                self.angle
            } else {
                down()
            },
        }
    }
}

#[derive(Clone, Copy, Deserialize)]
#[serde(deny_unknown_fields)]
struct ShadowDoc {
    colour: Colour,
    /// Reference pixels right and down.
    #[serde(default = "shadow_offset")]
    offset: [f32; 2],
    #[serde(default)]
    softness: f32,
}

#[derive(Clone, Copy, Deserialize)]
#[serde(deny_unknown_fields)]
struct GlowDoc {
    colour: Colour,
    radius: f32,
}

#[derive(Clone, Copy, Deserialize)]
#[serde(deny_unknown_fields)]
struct TextGradientDoc {
    top: Colour,
    bottom: Colour,
}

fn shadow_offset() -> [f32; 2] {
    [0.0, 2.0]
}

#[derive(Clone, Copy, Deserialize)]
#[serde(deny_unknown_fields)]
struct OutlineDoc {
    colour: Colour,
    /// Reference pixels, at most 4.
    #[serde(default = "outline_width")]
    width: f32,
}

fn outline_width() -> f32 {
    2.0
}

#[derive(Clone, Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
struct StatesDoc {
    selected: Option<StateDoc>,
    hover: Option<StateDoc>,
    pressed: Option<StateDoc>,
    disabled: Option<StateDoc>,
    focused: Option<StateDoc>,
}

#[derive(Clone, Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
struct StateDoc {
    background: Option<Colour>,
    gradient: Option<GradientDoc>,
    border: Option<Colour>,
    colour: Option<Colour>,
    tint: Option<Colour>,
    image: Option<String>,
}

impl StateDoc {
    fn look(&self) -> StateLook {
        StateLook {
            background: self.background.map(Colour::rgba),
            gradient: self.gradient.map(GradientDoc::gradient),
            border: self.border.map(Colour::rgba),
            colour: self.colour.map(Colour::rgba),
            tint: self.tint.map(Colour::rgba),
            image: self.image.clone(),
        }
    }
}

#[derive(Clone, Copy, Deserialize)]
#[serde(deny_unknown_fields)]
struct TransitionDoc {
    seconds: f32,
    #[serde(default)]
    ease: Easing,
}

/// A background that runs from one colour to another across the node.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct Gradient {
    pub(crate) from: Rgba,
    pub(crate) to: Rgba,
    pub(crate) angle: f32,
}

/// What one state changes of a node's look. Absent fields keep the node's own.
#[derive(Clone, Default)]
pub(crate) struct StateLook {
    pub(crate) background: Option<Rgba>,
    pub(crate) gradient: Option<Gradient>,
    pub(crate) border: Option<Rgba>,
    pub(crate) colour: Option<Rgba>,
    pub(crate) tint: Option<Rgba>,
    pub(crate) image: Option<String>,
}

/// The states a style can dress, in the order `Visual::states` holds them.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum State {
    Selected,
    Hover,
    Pressed,
    Disabled,
    Focused,
}

#[derive(Clone)]
pub(crate) struct Visual {
    pub(crate) background: Rgba,
    pub(crate) colour: Rgba,
    pub(crate) explicit_colour: bool,
    pub(crate) border: Rgba,
    pub(crate) focus: Rgba,
    pub(crate) ready: Option<Rgba>,
    pub(crate) selected_background: Option<Rgba>,
    pub(crate) selected_colour: Option<Rgba>,
    pub(crate) border_width: f32,
    pub(crate) radius: f32,
    pub(crate) opacity: f32,
    pub(crate) mask: Option<String>,
    pub(crate) rotate: f32,
    pub(crate) pivot: Vec2,
    pub(crate) font: usize,
    pub(crate) wrap: bool,
    pub(crate) overflow: Option<TextOverflow>,
    pub(crate) tile_scale: Option<f32>,
    pub(crate) multiply: bool,
    pub(crate) sheet: Option<Sheet>,
    pub(crate) slice: f32,
    pub(crate) gradient: Option<Gradient>,
    pub(crate) text_shadow: Option<LabelShadow>,
    pub(crate) text_gradient: Option<[Rgba; 2]>,
    pub(crate) text_glow: Option<(Rgba, f32)>,
    /// Colour and width in reference pixels.
    pub(crate) text_outline: Option<(Rgba, f32)>,
    pub(crate) image: Option<String>,
    pub(crate) tint: Option<Rgba>,
    /// Boxed, because most nodes dress no state.
    pub(crate) states: [Option<Box<StateLook>>; 5],
    /// Seconds and easing of a change of state.
    pub(crate) transition: Option<(f32, Easing)>,
}

impl Visual {
    pub(crate) fn state(&self, state: State) -> Option<&StateLook> {
        self.states[state as usize].as_deref()
    }

    /// Whether the style dresses its own states, which replaces the built-in hover and
    /// press shading.
    pub(crate) fn skinned(&self) -> bool {
        self.image.is_some() || self.states.iter().any(Option::is_some)
    }
}

#[derive(Clone, PartialEq, Eq, Hash)]
pub(crate) struct FontStyle {
    pub(crate) min_text_px_bits: u32,
    pub(crate) line_height_bits: u32,
    pub(crate) spacing_bits: u32,
    pub(crate) family: String,
    pub(crate) size: u16,
    /// Every digit takes the width of the widest, so a counter does not shift as it runs.
    pub(crate) tabular: bool,
    pub(crate) fallbacks: Vec<String>,
    pub(crate) weight: Option<u16>,
    pub(crate) features: cosmic_text::FontFeatures,
}

impl Default for FontStyle {
    fn default() -> Self {
        Self {
            min_text_px_bits: 0,
            line_height_bits: DEFAULT_LINE_HEIGHT.to_bits(),
            spacing_bits: 0,
            family: String::new(),
            size: 22,
            tabular: false,
            weight: None,
            features: Default::default(),
            fallbacks: Vec::new(),
        }
    }
}

impl StyleDoc {
    fn layout(&self, kind: WidgetKind) -> Result<(Style, Vec2), String> {
        if kind == WidgetKind::TextInput && self.wrap {
            return Err("text_input is single-line and cannot use wrap".into());
        }
        if !self.shrink.is_finite() || self.shrink < 0.0 {
            return Err("shrink must be a finite nonnegative number".into());
        }
        let mut style = Style {
            flex_direction: match self.flex {
                Axis::Row => FlexDirection::Row,
                Axis::Column => FlexDirection::Column,
            },
            position: Position::Relative,
            flex_shrink: self.shrink,
            flex_grow: self.grow,
            gap: Size {
                width: length(self.gap),
                height: length(self.gap),
            },
            padding: taffy::Rect {
                left: length(self.padding),
                right: length(self.padding),
                top: length(self.padding),
                bottom: length(self.padding),
            },
            margin: taffy::Rect {
                left: length(self.margin),
                right: length(self.margin),
                top: length(self.margin),
                bottom: length(self.margin),
            },
            ..Default::default()
        };
        if self.wrap_grid {
            style.flex_direction = FlexDirection::Row;
            style.flex_wrap = FlexWrap::Wrap;
            style.align_content = AlignContent::START;
        }
        if let Some(alignment) = self.align {
            style.align_items = match alignment {
                Alignment::Start => AlignItems::START,
                Alignment::Center => AlignItems::CENTER,
                Alignment::End => AlignItems::END,
                Alignment::Stretch => AlignItems::STRETCH,
                _ => return Err("invalid cross-axis alignment".into()),
            };
        } else {
            style.align_items = AlignItems::START;
        }
        style.justify_content = match self.justify.unwrap_or(Alignment::Start) {
            Alignment::Start => JustifyContent::START,
            Alignment::Center => JustifyContent::CENTER,
            Alignment::End => JustifyContent::END,
            Alignment::Stretch => JustifyContent::STRETCH,
            Alignment::SpaceBetween => JustifyContent::SPACE_BETWEEN,
            Alignment::SpaceAround => JustifyContent::SPACE_AROUND,
            Alignment::SpaceEvenly => JustifyContent::SPACE_EVENLY,
        };
        if let Some([w, h]) = &self.size {
            style.size = Size {
                width: w.dimension()?,
                height: h.dimension()?,
            };
        }
        for (doc, out) in [
            (&self.min_size, &mut style.min_size),
            (&self.max_size, &mut style.max_size),
        ] {
            if let Some([w, h]) = doc {
                *out = Size {
                    width: w.dimension()?,
                    height: h.dimension()?,
                };
            }
        }
        if self.shrink > 0.0 {
            // Allow flex items to shrink below their intrinsic minimum. Explicit
            // min_size still takes precedence, and painting has its own clip.
            style.overflow.x = taffy::style::Overflow::Hidden;
            style.overflow.y = taffy::style::Overflow::Hidden;
        }
        if kind.scrolls() {
            if self.max_size.is_none() && self.size.is_none() {
                style.max_size.height = length(360.0);
            }
            style.overflow.y = taffy::style::Overflow::Scroll;
        }
        if !self.columns.is_empty() || !self.rows.is_empty() {
            style.display = Display::Grid;
            for (tracks, out) in [
                (&self.columns, &mut style.grid_template_columns),
                (&self.rows, &mut style.grid_template_rows),
            ] {
                for track in tracks {
                    let item: TrackSizingFunction = match track {
                        Length::Named(s) if s.ends_with("fr") => {
                            let n: f32 = s
                                .trim_end_matches("fr")
                                .parse()
                                .map_err(|_| format!("invalid grid track {s}"))?;
                            if n <= 0.0 || !n.is_finite() {
                                return Err(format!("invalid grid track {s}"));
                            }
                            fr(n)
                        }
                        Length::Named(s) if s == "auto" => auto(),
                        Length::Fixed(n) => length(*n),
                        Length::Named(s) => percent(
                            s.strip_suffix('%')
                                .and_then(|p| p.parse::<f32>().ok())
                                .ok_or_else(|| format!("invalid grid track {s}"))?
                                / 100.0,
                        ),
                    };
                    out.push(item.into());
                }
            }
        }
        let anchor = self.anchor.map_or(Vec2::ZERO, Anchor::alignment);
        if self.anchor.is_some() || matches!(self.position, PositionDocKind::Absolute) {
            style.position = Position::Absolute;
            style.inset.left = self.left.or(self.inset).map_or_else(
                || {
                    if anchor.x == 1.0 {
                        auto()
                    } else {
                        percent(anchor.x)
                    }
                },
                length,
            );
            style.inset.top = self.top.or(self.inset).map_or_else(
                || {
                    if anchor.y == 1.0 {
                        auto()
                    } else {
                        percent(anchor.y)
                    }
                },
                length,
            );
            style.inset.right = self.right.or(self.inset).map_or_else(
                || {
                    if anchor.x == 1.0 { length(0.0) } else { auto() }
                },
                length,
            );
            style.inset.bottom = self.bottom.or(self.inset).map_or_else(
                || {
                    if anchor.y == 1.0 { length(0.0) } else { auto() }
                },
                length,
            );
        }
        if kind.focusable() && self.padding == 0.0 {
            style.padding = taffy::Rect {
                left: length(12.0),
                right: length(12.0),
                top: length(6.0),
                bottom: length(6.0),
            };
        }
        let shift = Vec2::new(
            if anchor.x == 0.5 && self.left.is_none() {
                0.5
            } else {
                0.0
            },
            if anchor.y == 0.5 && self.top.is_none() {
                0.5
            } else {
                0.0
            },
        );
        Ok((style, shift))
    }

    fn visual(&self, kind: WidgetKind, font: usize) -> Visual {
        let background = if kind.focusable() {
            [0.21, 0.18, 0.23, 1.0]
        } else {
            [0.0; 4]
        };
        Visual {
            background: self.background.map_or(background, Colour::rgba),
            colour: self.colour.map_or([0.95, 0.89, 0.75, 1.0], Colour::rgba),
            explicit_colour: self.colour.is_some(),
            border: self.border.map_or([0.34, 0.30, 0.39, 1.0], Colour::rgba),
            focus: self
                .focus_ring
                .map_or([0.88, 0.70, 0.34, 1.0], Colour::rgba),
            ready: self.ready.map(Colour::rgba),
            selected_background: self.selected_background.map(Colour::rgba),
            selected_colour: self.selected_colour.map(Colour::rgba),
            border_width: self.border_width,
            radius: self.radius.max(if kind.focusable() { 5.0 } else { 0.0 }),
            mask: self.mask.clone(),
            rotate: self.rotate.unwrap_or_default(),
            pivot: self.pivot.unwrap_or([0.5; 2]).into(),
            opacity: self.opacity.unwrap_or(1.0).clamp(0.0, 1.0),
            font,
            wrap: self.wrap,
            overflow: self.overflow,
            tile_scale: self.tile.then(|| self.tile_scale.unwrap_or(1.0)),
            multiply: self.blend.as_deref() == Some("multiply"),
            sheet: self.sheet,
            slice: self.slice.unwrap_or(8.0).max(0.0),
            gradient: self.gradient.map(GradientDoc::gradient),
            text_gradient: self.text_gradient.map(|g| [g.top.rgba(), g.bottom.rgba()]),
            text_shadow: self
                .text_shadow
                .map(|shadow| LabelShadow {
                    colour: shadow.colour.rgba(),
                    offset: shadow.offset,
                    softness: shadow.softness,
                })
                .filter(|shadow| Vec2::from(shadow.offset).is_finite()),
            text_glow: self
                .text_glow
                .filter(|g| g.radius > 0.0)
                .map(|g| (g.colour.rgba(), g.radius)),
            text_outline: self
                .text_outline
                .map(|outline| (outline.colour.rgba(), outline.width.clamp(0.0, 4.0)))
                .filter(|(_, width)| *width > 0.0),
            image: self.image.clone(),
            tint: self.tint.map(Colour::rgba),
            states: [
                &self.states.selected,
                &self.states.hover,
                &self.states.pressed,
                &self.states.disabled,
                &self.states.focused,
            ]
            .map(|state| state.as_ref().map(|state| Box::new(state.look()))),
            transition: self
                .transition
                .filter(|transition| transition.seconds.is_finite() && transition.seconds > 0.0)
                .map(|transition| (transition.seconds, transition.ease)),
        }
    }
}

#[derive(Clone, PartialEq, Eq)]
pub(crate) enum Binding {
    Root(SlotId),
    /// Boxed, because a node has room for a dozen bindings and most have none.
    Item(Box<ItemField>),
}

/// A field of the row a node sits in, and the kinds of value it takes.
#[derive(Clone, PartialEq, Eq)]
pub(crate) struct ItemField {
    pub(crate) name: String,
    kinds: &'static [Kind],
}

impl Binding {
    pub(crate) fn read<'a>(&self, root: &'a Model, item: &'a Model) -> Option<&'a Value> {
        match self {
            Self::Root(id) => root.value(*id),
            Self::Item(field) => item
                .named(&field.name)
                .filter(|v| field.kinds.contains(&v.kind())),
        }
    }
}

#[derive(Clone)]
pub(crate) enum Flag {
    Constant(bool),
    Bound(Binding),
}

impl Flag {
    pub(crate) fn read(&self, root: &Model, item: &Model) -> bool {
        match self {
            Self::Constant(v) => *v,
            Self::Bound(b) => matches!(b.read(root, item), Some(Value::Bool(true))),
        }
    }
}

/// A node's layout, paint and visibility under one size class.
pub(crate) struct Look {
    style: Style,
    anchor_shift: Vec2,
    visual: Visual,
    visible: Flag,
}

#[derive(Clone, Copy, Deserialize, PartialEq, Eq, PartialOrd, Ord)]
#[serde(rename_all = "snake_case")]
pub(crate) enum SoundEvent {
    Hover,
    Press,
    FocusMove,
    Open,
    Close,
    Error,
    ValueTick,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct UiCue {
    pub sound: String,
    #[serde(default = "unit_volume")]
    pub volume: f32,
    #[serde(default)]
    pub pitch_jitter: f32,
    #[serde(default)]
    pub min_interval: f64,
    #[serde(skip)]
    pub last: std::cell::Cell<Option<f64>>,
}
fn unit_volume() -> f32 {
    1.
}
type Sounds = std::collections::BTreeMap<SoundEvent, std::rc::Rc<UiCue>>;
fn sounds(value: Json) -> Result<Sounds, String> {
    if value.is_null() {
        return Ok(Sounds::new());
    }
    let cues: std::collections::BTreeMap<SoundEvent, UiCue> =
        serde_json::from_value(value).map_err(|e| e.to_string())?;
    cues.into_iter()
        .map(|(event, c)| {
            if c.sound.is_empty()
                || !c.volume.is_finite()
                || c.volume < 0.
                || !(0.0..1.0).contains(&c.pitch_jitter)
                || c.min_interval < 0.
            {
                return Err(format!("invalid UI sound {:?}", c.sound));
            }
            Ok((event, std::rc::Rc::new(c)))
        })
        .collect()
}

pub(crate) struct Node {
    pub(crate) accessible_name: String,
    pub(crate) accessible_description: String,
    pub(crate) animations: [Option<Animation>; 2],
    pub(crate) momentum: bool,
    pub(crate) scrollbar: bool,
    pub(crate) tab: Option<u32>,
    pub(crate) panel: Option<u32>,
    pub(crate) sounds: Sounds,
    pub pop: Option<Pop>,
    pub drain: Option<Drain>,
    pub shake: Option<Shake>,
    pub(crate) name: String,
    pub(crate) kind: WidgetKind,
    pub(crate) style: Style,
    pub(crate) anchor_shift: Vec2,
    pub(crate) visual: Visual,
    pub(crate) visible: Flag,
    pub(crate) enabled: Flag,
    pub(crate) state: Option<Binding>,
    pub(crate) bind: Option<Binding>,
    pub(crate) list: Option<Binding>,
    pub(crate) colour: Option<Binding>,
    pub(crate) threshold: Option<Binding>,
    pub(crate) measure: Option<Binding>,
    pub(crate) position: [Option<Binding>; 4],
    pub(crate) coordinates: Coordinates,
    pub(crate) text: String,
    pub(crate) image: String,
    pub(crate) widget: Option<usize>,
    pub(crate) interactive: bool,
    pub(crate) password: bool,
    /// What the field holds, for the platform's password AutoFill.
    pub(crate) autofill: crate::Autofill,
    pub(crate) children: Vec<usize>,
    pub(crate) item: Option<usize>,
    pub(crate) row_height: Option<f32>,
    pub(crate) activate: Option<TextRef>,
    pub(crate) change: Option<TextRef>,
    pub(crate) submit: Option<TextRef>,
    pub(crate) nav: Navigation,
    pub(crate) options: Vec<String>,
    // Preserve which property wins when the panel writes an override.
    #[cfg(all(feature = "dev", not(target_arch = "wasm32")))]
    pub(crate) uses_label: bool,
    #[cfg(all(feature = "dev", not(target_arch = "wasm32")))]
    pub(crate) own_colour: bool,
    #[cfg(all(feature = "dev", not(target_arch = "wasm32")))]
    pub(crate) class_fields: Vec<(String, Vec<String>)>,
    /// Where the node was written, through any fragments and `for` blocks.
    pub(crate) origin: Origin,
    /// The looks this node is not wearing, by size class (`None` for its own). The worn one
    /// is in `style`, `anchor_shift`, `visual` and `visible`.
    looks: Vec<(Option<usize>, Look)>,
    /// The size class whose look the node wears, `None` for its own.
    class: Option<usize>,
}

impl Node {
    /// Puts on the look for size `class`: the one the node gives that class, or else its
    /// own. Swaps fields, so it allocates nothing. Returns whether the look changed.
    pub(crate) fn wear(&mut self, class: Option<usize>) -> bool {
        let want = if self.class == class || self.looks.iter().any(|(c, _)| *c == class) {
            class
        } else {
            None
        };
        if want == self.class {
            return false;
        }
        let Some((key, look)) = self.looks.iter_mut().find(|(c, _)| *c == want) else {
            unreachable!("every look but the worn one is stored");
        };
        std::mem::swap(&mut self.style, &mut look.style);
        std::mem::swap(&mut self.anchor_shift, &mut look.anchor_shift);
        std::mem::swap(&mut self.visual, &mut look.visual);
        std::mem::swap(&mut self.visible, &mut look.visible);
        *key = self.class;
        self.class = want;
        true
    }

    /// Whether the look this node wears under size `class` hides it outright: a constant
    /// `visible: false`, not a binding. Answers without wearing the look.
    pub(crate) fn hidden_under(&self, class: Option<usize>) -> bool {
        let want = if self.class == class || self.looks.iter().any(|(c, _)| *c == class) {
            class
        } else {
            None
        };
        let visible = if want == self.class {
            &self.visible
        } else {
            match self.looks.iter().find(|(c, _)| *c == want) {
                Some((_, look)) => &look.visible,
                None => &self.visible,
            }
        };
        matches!(visible, Flag::Constant(false))
    }
}

pub(crate) struct Compiled {
    pub(crate) min_text_px: f32,
    pub(crate) max_scale: Option<f32>,
    pub(crate) no_truncation: bool,
    pub(crate) sounds: Sounds,
    pub(crate) label_styles: Vec<(String, LabelStyle)>,
    pub(crate) name: String,
    pub(crate) layer: LayerName,
    pub(crate) root: usize,
    pub(crate) nodes: Vec<Node>,
    pub(crate) assets: ScreenAssets,
    pub(crate) default_focus: Option<String>,
    pub(crate) back: Option<TextRef>,
    pub(crate) size_classes: Vec<SizeClass>,
    /// The size class the nodes wear, `None` for their own looks.
    pub(crate) class: Option<usize>,
}

impl Compiled {
    /// The first size class that holds for a window of `viewport` physical pixels at
    /// `scale_factor`. A minimized window keeps the class the screen wears.
    pub(crate) fn pick(&self, viewport: [u32; 2], scale_factor: f32) -> Option<usize> {
        if self.size_classes.is_empty() {
            return None;
        }
        if viewport.contains(&0) {
            return self.class;
        }
        let logical = Vec2::new(viewport[0] as f32, viewport[1] as f32) / scale_factor.max(0.01);
        self.size_classes
            .iter()
            .position(|class| class.holds(logical))
    }
}

pub(crate) struct Compiler<'a> {
    pub(crate) model: &'a Model,
    pub(crate) widget: &'a dyn Fn(&str) -> Option<usize>,
    pub(crate) actions: &'a mut IdMap<String, ()>,
    pub(crate) fonts: &'a mut IdMap<FontStyle, ()>,
    pub(crate) item_kinds: &'a IdMap<String, IdMap<String, Kind>>,
}

/// The most nodes one screen may expand to, so a runaway `for` count fails at load.
const MAX_NODES: usize = 65_536;

/// The most `for` passes one screen may make in all. Blocks that make no nodes still cost
/// their passes, and a block with a count of 0 costs one, so nested blocks are bounded even
/// when [MAX_NODES] is never reached: every node or block the load visits is counted.
const MAX_PASSES: usize = 65_536;

/// A text binding at load time, before any list rows have been instantiated.
#[derive(PartialEq, Eq, Hash)]
enum InputSlot {
    Root(SlotId),
    Item(String, String),
}

/// What one screen load builds up.
struct Pass<'a> {
    assets: &'a ScreenAssets,
    classes: &'a [SizeClass],
    nodes: Vec<Node>,
    input_copies: IdMap<(String, InputSlot), Vec<usize>>,
    inferred: IdMap<(String, String), Vec<Kind>>,
    /// `for` passes made so far, against [MAX_PASSES].
    passes: usize,
}

/// A compiled node before its children and item template are compiled, with the JSON for
/// them and the list scope its item binds in.
struct Widget {
    node: Node,
    children: Vec<Json>,
    item: Option<(Json, String)>,
}

impl Compiler<'_> {
    pub(crate) fn load(
        &mut self,
        path: &DataPath,
        provided: &ScreenAssets,
    ) -> Result<Compiled, Error> {
        let doc: Document = path.json()?;
        if doc.screen.is_empty() {
            return Err(path.error("a screen needs a name"));
        }
        let mut assets = provided.clone();
        let directory = path.as_path().parent().and_then(Path::parent);
        if let Some(dir) = directory
            && assets.tokens.is_null()
            && dir.join("theme.json").exists()
        {
            assets.load_theme(&DataPath::new(dir.join("theme.json")))?;
        }
        for name in &doc.fragments {
            if Path::new(name).file_name().and_then(|p| p.to_str()) != Some(name) {
                return Err(path.error(format!("invalid fragment name {name}")));
            }
            if !assets.fragments.contains_key(name) {
                let base = directory.unwrap_or(Path::new(""));
                let file: PathBuf = base.join("fragments").join(format!("{name}.json"));
                assets.load_fragment(name, &DataPath::new(file))?;
            }
            let fragment = &assets.fragments[name].json;
            if fragment.get("root").is_none() {
                merge(&mut assets.tokens, fragment.clone());
            }
        }
        let size_classes = match doc.size_classes {
            Json::Null => Vec::new(),
            classes => {
                let classes = assets.resolve(classes).map_err(|e| path.error(e))?;
                let classes: Vec<SizeClass> = serde_json::from_value(classes)
                    .map_err(|e| path.error(format!("size_classes: {e}")))?;
                for (i, class) in classes.iter().enumerate() {
                    class.validate().map_err(|e| path.error(e))?;
                    if classes[..i].iter().any(|other| other.name == class.name) {
                        return Err(path.error(format!("size class {} is named twice", class.name)));
                    }
                }
                classes
            }
        };
        let mut pass = Pass {
            assets: &assets,
            classes: &size_classes,
            nodes: Vec::new(),
            input_copies: IdMap::new(),
            inferred: IdMap::new(),
            passes: 0,
        };
        let site = Site::screen(path.as_path().display().to_string());
        let root = self
            .one(&mut pass, doc.root, "", 0, &site)
            .map_err(|error| path.error(error))?;
        // A game keeps every screen it loads, and a node is large: hold no spare room.
        let mut nodes = pass.nodes;
        nodes.shrink_to_fit();
        // A plain copy would reveal the shared model value even without focus.
        for copies in pass.input_copies.values() {
            if copies.iter().any(|&i| nodes[i].password) {
                for &i in copies {
                    nodes[i].password = true;
                }
            }
        }
        for (phase, screen) in [doc.enter, doc.exit].into_iter().enumerate() {
            nodes[root].animations[phase] = nodes[root].animations[phase].or(screen);
            for i in (0..nodes.len()).rev() {
                let Some(a) = nodes[i].animations[phase] else {
                    continue;
                };
                if ![a.duration, a.delay, a.stagger, a.scale.unwrap_or_default()]
                    .into_iter()
                    .all(|v| v.is_finite() && v >= 0.)
                {
                    return Err(
                        path.error("animation times and scale must be finite and nonnegative")
                    );
                }
                if a.stagger > 0. {
                    for j in 0..nodes[i].children.len() {
                        let child = nodes[i].children[j];
                        let anim = nodes[child].animations[phase]
                            .get_or_insert(Animation { stagger: 0., ..a });
                        anim.delay += a.stagger * j as f32;
                    }
                    nodes[i].animations[phase] = None;
                }
            }
        }
        // Dynamic colour bindings need cheap, already resolved theme lookups.
        if !assets.tokens.is_null() {
            assets.tokens = assets
                .resolve(assets.tokens.clone())
                .map_err(|error| path.error(error))?;
        }
        let label_styles = doc
            .world_labels
            .into_iter()
            .map(|(name, value)| {
                let error = |message: &dyn std::fmt::Display| {
                    path.error(format!("world_labels {name:?}: {message}"))
                };
                if name.is_empty() {
                    return Err(error(&"a style needs a name"));
                }
                let value = assets.resolve(value).map_err(|e| error(&e))?;
                let style: WorldLabelDoc = serde_json::from_value(value).map_err(|e| error(&e))?;
                let mut style = style.compile().map_err(|e| error(&e))?;
                style.font.fallbacks = assets
                    .fallbacks
                    .get(&style.font.family)
                    .cloned()
                    .unwrap_or_default();
                Ok((name, style))
            })
            .collect::<Result<_, Error>>()?;
        if !(0.0..=256.0).contains(&doc.min_text_px) {
            return Err(path.error("min_text_px must be between 0 and 256"));
        }
        if doc
            .max_scale
            .is_some_and(|scale| !(0.1..=16.0).contains(&scale))
        {
            return Err(path.error("max_scale must be between 0.1 and 16"));
        }
        let mut defaults = sounds(assets.tokens.get("ui_sounds").cloned().unwrap_or_default())
            .map_err(|e| path.error(e))?;
        defaults.extend(
            sounds(assets.resolve(doc.sounds).map_err(|e| path.error(e))?)
                .map_err(|e| path.error(e))?,
        );
        Ok(Compiled {
            min_text_px: doc.min_text_px,
            max_scale: doc.max_scale,
            no_truncation: doc.no_truncation,
            sounds: defaults,
            label_styles,
            name: doc.screen,
            layer: doc.layer,
            root,
            nodes,
            assets,
            default_focus: doc.default_focus,
            back: self.action(doc.on_back),
            size_classes,
            class: None,
        })
    }

    fn action(&mut self, name: Option<String>) -> Option<TextRef> {
        name.filter(|v| !v.is_empty())
            .map(|v| TextRef(self.actions.insert_full(v, ()).0 as u32))
    }

    /// Compiles `raw` where exactly one node must stand: a screen's root or a list's item.
    fn one(
        &mut self,
        pass: &mut Pass<'_>,
        raw: Json,
        scope: &str,
        depth: usize,
        site: &Site,
    ) -> Result<usize, String> {
        let mut out = Vec::with_capacity(1);
        self.nodes(pass, raw, scope, depth, site, None, &mut out)?;
        match out[..] {
            [node] => Ok(node),
            _ => Err(site.locate(format!(
                "one node must stand here, and this expands to {}",
                out.len()
            ))),
        }
    }

    /// Compiles `raw` into the nodes it stands for and pushes them on `out`: one for a widget
    /// or a fragment instance, any number for a `for` block. `patch` is a fragment instance's overrides for its root.
    #[allow(clippy::too_many_arguments)]
    fn nodes(
        &mut self,
        pass: &mut Pass<'_>,
        raw: Json,
        scope: &str,
        depth: usize,
        site: &Site,
        patch: Option<Map<String, Json>>,
        out: &mut Vec<usize>,
    ) -> Result<(), String> {
        // The root is at depth 0, so this allows the root and 64 levels below it, as the
        // engine always has.
        if depth > 64 {
            return Err(site.locate("UI tree exceeds 64 levels"));
        }
        let Json::Object(mut raw) = raw else {
            return Err(site.locate("expected a UI node"));
        };
        if raw.contains_key("fragment") {
            return self.instance(pass, raw, scope, depth, site, patch, out);
        }
        if raw.len() != 1 {
            return Err(site.locate("a UI node needs exactly one widget kind"));
        }
        if let Some(block) = raw.remove("for") {
            if patch.is_some() {
                return Err(site.locate(
                    "a fragment instance overrides its root, and this fragment's root is a for block",
                ));
            }
            return self.stamp(pass, block, scope, depth, site, out);
        }
        out.push(self.node(pass, raw, scope, depth, site, patch)?);
        Ok(())
    }

    /// Expands a `for` block: its nodes once per index, from `from` for `count` passes, each
    /// pass with the index bound to the `index` name.
    fn stamp(
        &mut self,
        pass: &mut Pass<'_>,
        block: Json,
        scope: &str,
        depth: usize,
        site: &Site,
        out: &mut Vec<usize>,
    ) -> Result<(), String> {
        let Json::Object(mut block) = block else {
            return Err(site.locate("for must be an object"));
        };
        // The block's own fields are filled here; its nodes are filled once per pass.
        if let Some(env) = site.env() {
            for (key, value) in &mut block {
                if key != "nodes" {
                    substitute(value, env).map_err(|e| site.locate(e))?;
                }
            }
        }
        let block: ForDoc = serde_json::from_value(Json::Object(block))
            .map_err(|e| site.locate(format!("for: {e}")))?;
        if !is_name(&block.index) {
            return Err(site.locate(format!(
                "for: index {:?} is not a placeholder name",
                block.index
            )));
        }
        let count = pass
            .assets
            .count(&block.count)
            .map_err(|e| site.locate(e))?;
        let from = pass.assets.count(&block.from).map_err(|e| site.locate(e))?;
        if !(0..=MAX_COUNT).contains(&count) || from.checked_add(count).is_none() {
            return Err(site.locate(format!(
                "for: count must be from 0 to {MAX_COUNT}, and is {count}"
            )));
        }
        // The whole block is charged before its first pass, so a runaway nest fails at once. A
        // block that makes no passes costs one, so every block visited is charged.
        pass.passes += count.max(1) as usize;
        if pass.passes > MAX_PASSES {
            return Err(site.locate(format!(
                "for: the screen's for blocks make more than {MAX_PASSES} passes in all"
            )));
        }
        for index in from..from + count {
            let stamp = site.stamp(&block.index, index);
            for (k, node) in block.nodes.iter().enumerate() {
                let at = stamp.at(format_args!("for/nodes/{k}"));
                self.nodes(pass, node.clone(), scope, depth + 1, &at, None, out)?;
            }
        }
        Ok(())
    }

    /// Expands a fragment reference: `{"fragment": name, "args": {..}}` plus any properties
    /// that override the fragment root's own.
    #[allow(clippy::too_many_arguments)]
    fn instance(
        &mut self,
        pass: &mut Pass<'_>,
        mut raw: Map<String, Json>,
        scope: &str,
        depth: usize,
        site: &Site,
        patch: Option<Map<String, Json>>,
        out: &mut Vec<usize>,
    ) -> Result<(), String> {
        // Arguments and overrides are written in the caller's scope.
        if let Some(env) = site.env() {
            substitute_properties(&mut raw, env, &[]).map_err(|e| site.locate(e))?;
        }
        let Some(Json::String(name)) = raw.remove("fragment") else {
            return Err(site.locate("fragment reference must be a name"));
        };
        let args = match raw.remove("args") {
            None => None,
            Some(Json::Object(args)) => Some(args),
            Some(_) => {
                return Err(site.locate(format!("fragment {name}: args must be an object")));
            }
        };
        let mut overrides = Json::Object(raw);
        if let Some(patch) = patch {
            merge_patch(&mut overrides, Json::Object(patch));
        }
        let Json::Object(overrides) = overrides else {
            unreachable!("a merge patch of two objects is an object");
        };
        let fragment = pass
            .assets
            .fragments
            .get(&name)
            .filter(|fragment| fragment.json.get("root").is_some())
            .ok_or_else(|| site.locate(format!("unknown node fragment {name}")))?;
        if site.inside(&name) {
            return Err(site.locate(format!("fragment {name} includes itself")));
        }
        let env = fragment.bind(&name, args).map_err(|e| site.locate(e))?;
        let root = fragment.json["root"].clone();
        let inner = site.fragment(&name, fragment.file.clone(), env);
        let patch = (!overrides.is_empty()).then_some(overrides);
        self.nodes(pass, root, scope, depth + 1, &inner, patch, out)
    }

    fn node(
        &mut self,
        pass: &mut Pass<'_>,
        raw: Map<String, Json>,
        scope: &str,
        depth: usize,
        site: &Site,
        patch: Option<Map<String, Json>>,
    ) -> Result<usize, String> {
        let (kind_name, props) = raw.into_iter().next().unwrap();
        let Widget {
            mut node,
            children,
            item,
        } = self
            .widget(pass, &kind_name, props, scope, site, patch)
            .map_err(|e| site.locate(e))?;
        for (k, child) in children.into_iter().enumerate() {
            let at = site.at(format_args!("{kind_name}/children/{k}"));
            self.nodes(pass, child, scope, depth + 1, &at, None, &mut node.children)?;
        }
        if let Some((item, item_scope)) = item {
            let at = site.at(format_args!("{kind_name}/item"));
            node.item = Some(self.one(pass, item, &item_scope, depth + 1, &at)?);
        }
        if pass.nodes.len() >= MAX_NODES {
            return Err(site.locate(format!("a screen may have at most {MAX_NODES} nodes")));
        }
        if !pass.classes.is_empty()
            && node.kind == WidgetKind::TextInput
            && !node.name.is_empty()
            && let Some(binding) = &node.bind
        {
            let slot = match binding {
                Binding::Root(slot) => InputSlot::Root(*slot),
                Binding::Item(field) => InputSlot::Item(scope.to_owned(), field.name.clone()),
            };
            pass.input_copies
                .entry((node.name.clone(), slot))
                .or_default()
                .push(pass.nodes.len());
        }
        pass.nodes.push(node);
        Ok(pass.nodes.len() - 1)
    }

    /// Compiles a node's resolved style (an object, or null for none) into its layout, its
    /// anchor shift and its paint.
    fn look(
        &mut self,
        assets: &ScreenAssets,
        kind: WidgetKind,
        kind_name: &str,
        style: Json,
        colour: Option<Colour>,
    ) -> Result<(Style, Vec2, Visual), String> {
        let mut style = match style {
            Json::Null => Map::new(),
            Json::Object(style) => style,
            _ => {
                return Err(format!(
                    "{kind_name} style must be an object or a theme token"
                ));
            }
        };
        if style.get("size").is_some_and(Json::is_number)
            && let Some(size) = style.remove("size")
        {
            style.insert("font_size".into(), size);
        }
        let floor = style.remove("min_text_px");
        let min_text_px = text_setting(
            floor.as_ref().or_else(|| assets.tokens.get("min_text_px")),
            "min_text_px",
            0.0,
            256.0,
        )?
        .unwrap_or_default();
        let line_height = text_setting(
            style.remove("line_height").as_ref(),
            "line_height",
            0.5,
            4.0,
        )?
        .unwrap_or(DEFAULT_LINE_HEIGHT);
        if let Some(shadow) = style.get("text_shadow") {
            text_setting(shadow.get("softness"), "text_shadow.softness", 0.0, 16.0)?;
        }
        if let Some(glow) = style.get("text_glow").filter(|v| !v.is_null()) {
            text_setting(glow.get("radius"), "text_glow.radius", 0.0, 16.0)?
                .ok_or("text_glow.radius is required")?;
            text_colour(glow.get("colour"), "text_glow.colour")?;
        }
        if let Some(fill) = style.get("text_gradient").filter(|v| !v.is_null()) {
            text_colour(fill.get("top"), "text_gradient.top")?;
            text_colour(fill.get("bottom"), "text_gradient.bottom")?;
        }
        let features = font_features(style.remove("features").as_ref())?;
        let weight = font_weight(&mut style)?;
        let style: StyleDoc = serde_json::from_value(Json::Object(style))
            .map_err(|e| format!("{kind_name} style: {e}"))?;
        if !style.letter_spacing.is_finite() {
            return Err(format!("{kind_name} requires finite letter_spacing"));
        }
        if style
            .tile_scale
            .is_some_and(|s| !s.is_finite() || s <= 0.0 || !style.tile)
        {
            return Err(format!(
                "{kind_name} tile_scale requires tile and a positive finite scale"
            ));
        }
        if let Some(sheet) = style.sheet
            && (!matches!(
                kind,
                WidgetKind::Image | WidgetKind::Icon | WidgetKind::Nine
            ) || style.tile
                || sheet.frames == 0
                || u32::from(sheet.frames) > u32::from(sheet.columns) * u32::from(sheet.rows)
                || !sheet.fps.is_finite()
                || sheet.fps <= 0.0)
        {
            return Err(format!(
                "{kind_name} requires a non-tiled image sheet with positive fps and frames within the grid"
            ));
        }
        if style.tile && (style.slice.is_some() || kind == WidgetKind::Nine) {
            return Err(format!("{kind_name} tile and nine-slice are exclusive"));
        }
        if style
            .blend
            .as_deref()
            .is_some_and(|b| !matches!(b, "alpha" | "multiply"))
        {
            return Err(format!("{kind_name} blend must be alpha or multiply"));
        }
        if style.rotate.is_some_and(|r| !r.is_finite())
            || style
                .pivot
                .is_some_and(|p| p.iter().any(|x| !(0.0..=1.0).contains(x)))
        {
            return Err(format!(
                "{kind_name} style requires finite rotate and pivot coordinates in [0, 1]"
            ));
        }
        let (layout, anchor_shift) = style.layout(kind)?;
        let font = self
            .fonts
            .insert_full(
                FontStyle {
                    min_text_px_bits: min_text_px.to_bits(),
                    line_height_bits: line_height.to_bits(),
                    spacing_bits: style.letter_spacing.to_bits(),
                    family: style.font.clone(),
                    fallbacks: assets
                        .fallbacks
                        .get(&style.font)
                        .cloned()
                        .unwrap_or_default(),
                    size: style
                        .text_size
                        .unwrap_or(22.0)
                        .round()
                        .clamp(assets.min_font_size().round(), 512.0)
                        as u16,
                    tabular: style.tabular,
                    weight,
                    features,
                },
                (),
            )
            .0;
        let mut visual = style.visual(kind, font);
        if let Some(colour) = colour {
            visual.colour = colour.rgba();
            visual.explicit_colour = true;
        }
        Ok((layout, anchor_shift, visual))
    }

    /// Compiles one widget's own properties. Its children and item template are left to the
    /// caller, which compiles them where they stand in the source.
    fn widget(
        &mut self,
        pass: &mut Pass<'_>,
        kind_name: &str,
        raw: Json,
        scope: &str,
        site: &Site,
        patch: Option<Map<String, Json>>,
    ) -> Result<Widget, String> {
        let assets = pass.assets;
        let mut kind: WidgetKind = serde_json::from_value(Json::String(kind_name.to_owned()))
            .map_err(|_| format!("unknown UI widget {kind_name}"))?;
        let Json::Object(mut raw) = raw else {
            return Err(format!("{kind_name} properties must be an object"));
        };
        // Children and the item template are filled where they are compiled.
        if let Some(env) = site.env() {
            substitute_properties(&mut raw, env, &["children", "item"])?;
        }
        if let Some(patch) = patch {
            if let Some(key) = ["children", "item"]
                .into_iter()
                .find(|key| patch.contains_key(*key))
            {
                return Err(format!("a fragment instance cannot override {key}"));
            }
            // A style named by a theme token is resolved, so an override patches its fields
            // instead of replacing it, and an override's own `extends` is expanded first.
            let mut patch = patch;
            if let Some(over) = patch.get_mut("style") {
                *over = assets.resolve(over.take())?;
                if let Some(style) = raw.get_mut("style") {
                    *style = assets.resolve(style.take())?;
                }
            }
            let mut merged = Json::Object(raw);
            merge_patch(&mut merged, Json::Object(patch));
            let Json::Object(merged) = merged else {
                unreachable!("a merge patch of two objects is an object");
            };
            raw = merged;
        }
        if let Some(value) = raw.get_mut("colour") {
            *value = assets.resolve(value.take())?;
        }
        let p: Properties =
            serde_json::from_value(Json::Object(raw)).map_err(|e| format!("{kind_name}: {e}"))?;
        if kind == WidgetKind::Progress && matches!(p.shape, Shape::Radial) {
            kind = WidgetKind::Radial;
        }
        let valid = |seconds: f32| seconds.is_finite() && seconds > 0.;
        if p.pop.is_some_and(|v| {
            kind != WidgetKind::Text
                || p.bind.is_none()
                || !valid(v.seconds)
                || !v.scale.is_finite()
                || v.scale < 1.
        }) {
            return Err("pop requires bound text, positive seconds and scale >= 1".into());
        }
        if p.drain.is_some_and(|v| {
            !matches!(kind, WidgetKind::Bar | WidgetKind::Progress)
                || p.bind.is_none()
                || !valid(v.seconds)
                || !v.delay.is_finite()
                || v.delay < 0.
        }) {
            return Err(
                "drain requires a bound bar or progress, positive seconds and nonnegative delay"
                    .into(),
            );
        }
        if p.shake
            .is_some_and(|v| !valid(v.seconds) || !v.pixels.is_finite() || v.pixels < 0.)
        {
            return Err("shake requires positive seconds and nonnegative pixels".into());
        }
        // Every look is compiled before the binding closures borrow the compiler.
        let style = assets.resolve(p.style)?;
        let (mut layout, anchor_shift, visual) =
            self.look(assets, kind, kind_name, style.clone(), p.colour)?;
        let mut classes = Vec::with_capacity(p.size_classes.len());
        #[cfg(all(feature = "dev", not(target_arch = "wasm32")))]
        let mut class_fields = Vec::new();
        for (name, over) in p.size_classes {
            let class = pass
                .classes
                .iter()
                .position(|class| class.name == name)
                .ok_or_else(|| format!("unknown size class {name}"))?;
            let over: ClassDoc =
                serde_json::from_value(over).map_err(|e| format!("size_classes {name}: {e}"))?;
            let mut style = style.clone();
            if !over.style.is_null() {
                let patch = assets.resolve(over.style)?;
                #[cfg(all(feature = "dev", not(target_arch = "wasm32")))]
                if let Some(fields) = patch.as_object() {
                    class_fields.push((name.clone(), fields.keys().cloned().collect()));
                }
                merge_patch(&mut style, patch);
            }
            let (layout, anchor_shift, visual) = self
                .look(assets, kind, kind_name, style, p.colour)
                .map_err(|e| format!("size_classes {name}: {e}"))?;
            classes.push((class, layout, anchor_shift, visual, over.visible));
        }
        let inferred = &mut pass.inferred;
        let bind = |name: &str,
                    kinds: &'static [Kind],
                    inferred: &mut IdMap<(String, String), Vec<Kind>>| {
            let item_field = !scope.is_empty() && !name.contains('.');
            let declared = item_field
                && self
                    .item_kinds
                    .get(scope)
                    .is_some_and(|fields| fields.contains_key(name));
            if !declared && let Some(id) = self.model.find(name) {
                let actual = self.model.value(id).unwrap().kind();
                if !kinds.contains(&actual) {
                    return Err(format!(
                        "binding {name} has kind {actual:?}, expected {kinds:?}"
                    ));
                }
                Ok(Binding::Root(id))
            } else if item_field {
                if let Some(fields) = self.item_kinds.get(scope) {
                    let actual = fields
                        .get(name)
                        .ok_or_else(|| format!("unknown field {scope}.{name}"))?;
                    if !kinds.contains(actual) {
                        return Err(format!(
                            "field {scope}.{name} has kind {actual:?}, expected {kinds:?}"
                        ));
                    }
                }
                // Legacy item models declare their fields as their rows are populated. Enforce
                // one compatible type per field even for those late-bound models.
                let allowed = inferred
                    .entry((scope.into(), name.into()))
                    .or_insert_with(|| kinds.to_vec());
                allowed.retain(|k| kinds.contains(k));
                if allowed.is_empty() {
                    return Err(format!("conflicting uses of {scope}.{name}"));
                }
                Ok(Binding::Item(Box::new(ItemField {
                    name: name.into(),
                    kinds,
                })))
            } else {
                Err(format!("unknown UI binding {name}"))
            }
        };
        let flag = |prop: Option<BindingDoc>, inferred: &mut IdMap<(String, String), Vec<Kind>>| {
            match prop {
                Some(BindingDoc::Name(name)) => {
                    bind(&name, &[Kind::Bool], inferred).map(Flag::Bound)
                }
                Some(BindingDoc::Literal(value)) => Ok(Flag::Constant(value)),
                None => Ok(Flag::Constant(true)),
            }
        };
        let optional =
            |name: Option<String>, kinds, inferred: &mut IdMap<(String, String), Vec<Kind>>| {
                name.map(|name| bind(&name, kinds, inferred)).transpose()
            };
        let visible = flag(p.visible, inferred)?;
        let enabled = flag(p.enabled, inferred)?;
        let state = optional(p.state_bind, &[Kind::Bool], inferred)?;
        let colour = optional(p.colour_bind, &[Kind::Text], inferred)?;
        let threshold = optional(p.threshold_bind, &[Kind::Float], inferred)?;
        let measure = optional(
            p.measure_bind,
            &[Kind::Float, Kind::Int, Kind::Bool, Kind::Text],
            inferred,
        )?;
        let position = [
            optional(p.position_bind.x, &[Kind::Float], inferred)?,
            optional(p.position_bind.y, &[Kind::Float], inferred)?,
            optional(p.position_bind.width, &[Kind::Float], inferred)?,
            optional(p.position_bind.height, &[Kind::Float], inferred)?,
        ];
        let mut looks = Vec::with_capacity(classes.len());
        for (class, mut style, anchor_shift, visual, shown) in classes {
            let visible = match shown {
                Some(shown) => flag(Some(shown), inferred)?,
                None => visible.clone(),
            };
            if position.iter().any(Option::is_some) {
                style.position = Position::Absolute;
            }
            looks.push((
                Some(class),
                Look {
                    style,
                    anchor_shift,
                    visual,
                    visible,
                },
            ));
        }
        if position.iter().any(Option::is_some) {
            layout.position = Position::Absolute;
        }
        let list_name = p.list.as_deref().or(if kind == WidgetKind::List {
            p.bind.as_deref()
        } else {
            None
        });
        let list = list_name
            .map(|name| bind(name, &[Kind::List], inferred))
            .transpose()?;
        let value = if kind == WidgetKind::List {
            None
        } else {
            optional(
                p.bind.clone(),
                if p.pop.is_some() {
                    &[Kind::Int, Kind::Float]
                } else {
                    kind.binding_kinds()
                },
                inferred,
            )?
        };
        let widget = if kind == WidgetKind::Custom {
            Some(p.widget.as_deref().and_then(self.widget).ok_or_else(|| {
                format!(
                    "unregistered custom widget {}",
                    p.widget.as_deref().unwrap_or_default()
                )
            })?)
        } else {
            None
        };
        if kind == WidgetKind::Repeat && (list.is_none() || p.item.is_none()) {
            return Err("repeat needs a list and an item template".into());
        }
        if p.item.is_some() != list.is_some() {
            return Err(format!(
                "{kind_name} needs both a list binding and an item template"
            ));
        }
        if p.row_height
            .is_some_and(|h| h <= 0.0 || kind != WidgetKind::List)
        {
            return Err("row_height must be positive and belongs on a list".into());
        }
        let item_scope = list_name
            .zip(list.as_ref())
            .map(|(name, binding)| match binding {
                Binding::Root(_) => name.to_owned(),
                Binding::Item(field) => format!("{scope}.{}", field.name),
            });
        let item = p.item.zip(item_scope);
        let coordinates = p.coordinates;
        let name = if p.id.is_empty() {
            p.widget.unwrap_or_default()
        } else {
            p.id
        };
        let node = Node {
            accessible_name: assets.localized(p.accessible_name)?,
            accessible_description: assets.localized(p.accessible_description)?,
            animations: [p.enter, p.exit],
            momentum: p.momentum,
            scrollbar: p.scrollbar,
            tab: p.tab,
            panel: p.panel,
            sounds: sounds(assets.resolve(p.sounds)?)?,
            pop: p.pop,
            drain: p.drain,
            shake: p.shake,
            name,
            kind,
            style: layout,
            anchor_shift,
            visual,
            visible,
            enabled,
            state,
            bind: value,
            list,
            colour,
            threshold,
            measure,
            position,
            coordinates,
            #[cfg(all(feature = "dev", not(target_arch = "wasm32")))]
            uses_label: !p.label.is_empty(),
            #[cfg(all(feature = "dev", not(target_arch = "wasm32")))]
            own_colour: p.colour.is_some(),
            #[cfg(all(feature = "dev", not(target_arch = "wasm32")))]
            class_fields,
            text: assets.localized(if p.label.is_empty() { p.text } else { p.label })?,
            image: p.image,
            widget,
            interactive: p.interactive,
            password: p.password,
            autofill: p.autofill.unwrap_or(if p.password {
                crate::Autofill::Password
            } else {
                crate::Autofill::Off
            }),
            children: Vec::new(),
            item: None,
            row_height: p.row_height,
            activate: self.action(p.on.activate),
            change: self.action(p.on.change),
            submit: self.action(p.on.submit),
            nav: p.nav,
            options: p
                .options
                .into_iter()
                .map(|option| assets.localized(option))
                .collect::<Result<_, _>>()?,
            origin: site.origin(),
            looks,
            class: None,
        };
        Ok(Widget {
            node,
            children: p.children,
            item,
        })
    }
}

#[derive(Clone, Copy, Debug, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum Edge {
    Left,
    Right,
    Top,
    Bottom,
}
#[derive(Clone, Copy, Debug, Default, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum During {
    #[default]
    Block,
    Allow,
}
#[derive(Clone, Copy, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Animation {
    #[serde(default)]
    pub fade: bool,
    pub slide: Option<Edge>,
    pub scale: Option<f32>,
    #[serde(alias = "seconds")]
    pub duration: f32,
    #[serde(default)]
    pub delay: f32,
    #[serde(default)]
    pub stagger: f32,
    #[serde(default, alias = "ease")]
    pub easing: Easing,
    #[serde(default)]
    pub input: During,
}
