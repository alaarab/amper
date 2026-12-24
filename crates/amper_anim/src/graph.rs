//! Animation graph definitions, model binding and preview data.

use amper_client_core::{Error, IdMap};
use serde::Deserialize;

use crate::{
    ClipId, MarkerId, Skeleton,
    condition::{Condition, Kind},
    inertia::{FLINCH_BLEND_FLOOR, POSE_BLEND_FLOOR},
    model::Model,
    procedural::{Lean, SpringPreset},
};

#[derive(Deserialize)]
pub(crate) struct Graph {
    graph: String,
    #[serde(default)]
    pub params: IdMap<String, Kind>,
    #[serde(default)]
    masks: IdMap<String, Mask>,
    #[serde(default)]
    blends: IdMap<String, BlendSpec>,
    pub layers: Vec<LayerSpec>,
    #[serde(default)]
    foot_lock: FootSpec,
    look: Option<LookSpec>,
    #[serde(default)]
    pub springs: IdMap<String, SpringPreset>,
    #[serde(default)]
    lean: IdMap<String, Lean>,
    #[serde(default)]
    lean_fallback: IdMap<String, Lean>,
}

impl Graph {
    pub(crate) fn lean(&self, name: Option<&str>) -> Option<Lean> {
        match name {
            Some(name) => self.lean.get(name).or_else(|| self.lean_fallback.get(name)),
            None => self.lean_fallback.get("default"),
        }
        .copied()
    }

    /// A graph with one base-layer state that loops `clip` forever, built without JSON.
    pub(crate) fn looping(clip: &str) -> Self {
        let state = StateSpec {
            clip: Some(Names::Single(clip.to_owned())),
            looped: Some(true),
            ..StateSpec::default()
        };
        Self {
            graph: format!("single_clip:{clip}"),
            params: IdMap::default(),
            masks: IdMap::default(),
            blends: IdMap::default(),
            layers: vec![LayerSpec {
                name: "base".to_owned(),
                timeline: Timeline::World,
                driven: false,
                additive: false,
                flinch: false,
                mask: None,
                initial: None,
                states: [("loop".to_owned(), state)].into_iter().collect(),
                transitions: Vec::new(),
            }],
            foot_lock: FootSpec::default(),
            look: None,
            springs: IdMap::default(),
            lean: IdMap::default(),
            lean_fallback: IdMap::new(),
        }
    }
}

#[derive(Deserialize)]
pub(crate) struct LayerSpec {
    pub name: String,
    timeline: Timeline,
    #[serde(default)]
    driven: bool,
    #[serde(default)]
    additive: bool,
    #[serde(default)]
    flinch: bool,
    mask: Option<String>,
    initial: Option<String>,
    #[serde(default)]
    states: IdMap<String, StateSpec>,
    #[serde(default)]
    transitions: Vec<TransitionSpec>,
}

#[derive(Clone, Copy, Deserialize)]
#[serde(rename_all = "lowercase")]
pub(crate) enum Timeline {
    World,
    Rig,
}

#[derive(Deserialize)]
struct Mask {
    root: Option<String>,
    #[serde(default, alias = "exclusions")]
    exclude: Vec<String>,
    #[serde(default = "one")]
    falloff: f32,
}

fn one() -> f32 {
    1.0
}

#[derive(Deserialize)]
struct FootSpec {
    #[serde(default = "default_ease")]
    ease: f32,
    #[serde(default = "enabled")]
    enabled: bool,
}

impl Default for FootSpec {
    fn default() -> Self {
        Self {
            ease: default_ease(),
            enabled: true,
        }
    }
}

fn default_ease() -> f32 {
    0.065
}
fn enabled() -> bool {
    true
}

#[derive(Deserialize)]
struct LookSpec {
    #[serde(default)]
    half_life: f32,
    chain: Vec<String>,
    shares: Option<Vec<f32>>,
    max_deg: f32,
}

impl LookSpec {
    fn validate(&self) -> Result<(), Error> {
        if !self.half_life.is_finite() || self.half_life < 0. {
            return Err("half_life must be finite and non-negative".into());
        }
        if self.chain.is_empty() {
            return Err("\"chain\" is empty".into());
        }
        if !self.max_deg.is_finite() || self.max_deg < 0.0 {
            return Err("\"max_deg\" must be a finite number of degrees, 0 or more".into());
        }
        if let Some(shares) = &self.shares {
            if shares.len() != self.chain.len() {
                return Err(format!(
                    "\"shares\" must give one number for each bone of \"chain\" ({} for {})",
                    shares.len(),
                    self.chain.len()
                )
                .into());
            }
            if shares.iter().any(|&w| !w.is_finite() || w < 0.0) {
                return Err("\"shares\" must be finite numbers, 0 or more".into());
            }
            if shares.iter().sum::<f32>() <= 0.0 {
                return Err("\"shares\" must not all be 0".into());
            }
        }
        Ok(())
    }
}

#[derive(Deserialize)]
struct TransitionSpec {
    from: String,
    to: String,
    when: String,
    blend: Option<f32>,
    #[serde(default)]
    immediate: bool,
}

#[derive(Clone, Deserialize)]
#[serde(untagged)]
enum Names {
    Single(String),
    Fallbacks(Vec<String>),
}

impl Names {
    fn resolve(&self, model: &Model) -> Option<ClipId> {
        match self {
            Self::Single(name) => model.clip(name),
            Self::Fallbacks(names) => names.iter().find_map(|name| model.clip(name)),
        }
    }

    /// Why none of the names resolved, for a binding error.
    fn missing(&self) -> String {
        match self {
            Self::Single(name) => format!("no clip named {name:?} in the model"),
            Self::Fallbacks(names) => format!(
                "none of the clips {} is in the model",
                names
                    .iter()
                    .map(|name| format!("{name:?}"))
                    .collect::<Vec<_>>()
                    .join(", ")
            ),
        }
    }
}

#[derive(Default, Deserialize)]
#[serde(default)]
struct StateSpec {
    clip: Option<Names>,
    variants: Option<Variants>,
    pick: Option<Pick>,
    pick_param: Option<String>,
    fallback: Option<Fallback>,
    fallback_clip: Option<Names>,
    rate: Option<f32>,
    max_cycle_hz: Option<f32>,
    blend1d: Option<BlendSpec>,
    orient_warp: Option<OrientSpec>,
    terrain: bool,
    speed_warp: bool,
    #[serde(rename = "loop")]
    looped: Option<bool>,
    hold_last: bool,
    root_motion: bool,
    reverse: bool,
    contacts: Option<bool>,
    idle: bool,
    min_seconds: f32,
    exit: Option<ExitSpec>,
    exits: Vec<ExitSpec>,
    fidgets: Option<String>,
    /// Plays nothing: the layer fades out while it is in this state. Not allowed on the
    /// locomotion layer, which always poses the whole body.
    empty: bool,
}

#[derive(Deserialize)]
struct Variants {
    foot_l: Names,
    foot_r: Names,
}

#[derive(Clone, Copy, Deserialize)]
#[serde(rename_all = "snake_case")]
enum Pick {
    PlantedFoot,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum Fallback {
    ProceduralStart,
    ProceduralStop,
    ProceduralPivot,
    ProceduralDash,
    Rest,
}

const MAX_BLEND_POINTS: usize = 65_536;

// A state and a top-level blend can share a name. Only a bare string
// looks up the state first.
#[derive(Clone, Copy, PartialEq, Eq, Hash)]
enum BlendKey<'a> {
    State(&'a str),
    Named(&'a str),
}

#[derive(Deserialize)]
struct BlendSpec {
    param: String,
    points: Vec<(f32, BlendPoint)>,
}

#[derive(Deserialize)]
#[serde(untagged)]
enum BlendPoint {
    Named(String),
    Clip {
        clip: Names,
        #[serde(default)]
        cycle_offset: f32,
        #[serde(default = "one")]
        playback_scale: f32,
    },
    Blend {
        blend: String,
    },
}

#[derive(Deserialize)]
struct OrientSpec {
    param: String,
    max_deg: f32,
}

#[derive(Deserialize)]
struct ExitSpec {
    when: Option<String>,
    marker: Option<String>,
    to: String,
    sync: Option<Sync>,
}

#[derive(Clone, Copy, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum Sync {
    Phase,
    Marker,
}

pub(crate) struct BoundGraph {
    pub layers: Vec<Layer>,
    pub locomotion: usize,
    pub speed: Option<usize>,
    pub acceleration: Option<usize>,
    pub move_angle: Option<usize>,
    pub turn_angle: Option<usize>,
    pub foot_ease: Option<f32>,
    pub look: Vec<(usize, f32)>,
    pub look_half_life: f32,
    pub look_limit: f32,
}

pub(crate) struct Layer {
    pub timeline: Timeline,
    pub additive: bool,
    pub flinch: bool,
    pub mask: Vec<f32>,
    pub states: Vec<State>,
    pub initial: usize,
    pub transitions: Vec<Transition>,
}

pub(crate) struct Transition {
    pub from: Option<usize>,
    pub to: usize,
    pub when: Condition,
    /// Seconds, or zero for an immediate transition.
    pub blend: f32,
}

pub(crate) enum Source {
    Single(Option<ClipId>),
    Variants([Option<ClipId>; 2]),
    Blend(BlendNode),
    /// An empty state: the layer plays nothing and fades out.
    Empty,
}

#[derive(Clone, Copy, PartialEq)]
pub(crate) struct BlendClip {
    pub clip: ClipId,
    pub offset: f32,
    pub scale: f32,
}

pub(crate) enum BlendNode {
    Clip(BlendClip),
    Blend {
        param: usize,
        points: Vec<(f32, BlendNode)>,
    },
}

impl BoundGraph {
    pub(crate) fn heap_bytes(&self) -> usize {
        use amper_client_core::vec_bytes;

        vec_bytes(&self.look)
            + vec_bytes(&self.layers)
            + self
                .layers
                .iter()
                .map(|layer| {
                    vec_bytes(&layer.mask)
                        + vec_bytes(&layer.transitions)
                        + vec_bytes(&layer.states)
                        + layer
                            .transitions
                            .iter()
                            .map(|transition| transition.when.heap_bytes())
                            .sum::<usize>()
                        + layer
                            .states
                            .iter()
                            .map(|state| {
                                let source = match &state.source {
                                    Source::Blend(node) => node.heap_bytes(),
                                    _ => 0,
                                };
                                state.name.capacity()
                                    + source
                                    + vec_bytes(&state.exits)
                                    + vec_bytes(&state.fidgets)
                                    + state
                                        .exits
                                        .iter()
                                        .filter_map(|exit| exit.when.as_ref())
                                        .map(Condition::heap_bytes)
                                        .sum::<usize>()
                            })
                            .sum::<usize>()
                })
                .sum::<usize>()
    }
}

impl BlendNode {
    fn heap_bytes(&self) -> usize {
        match self {
            Self::Clip(_) => 0,
            Self::Blend { points, .. } => {
                amper_client_core::vec_bytes(points)
                    + points
                        .iter()
                        .map(|(_, node)| node.heap_bytes())
                        .sum::<usize>()
            }
        }
    }

    pub(crate) fn depth(&self) -> usize {
        match self {
            Self::Clip(_) => 0,
            Self::Blend { points, .. } => {
                1 + points
                    .iter()
                    .map(|(_, node)| node.depth())
                    .max()
                    .unwrap_or(0)
            }
        }
    }

    pub(crate) fn dominant(&self, params: &[f32]) -> BlendClip {
        match self {
            Self::Clip(clip) => *clip,
            Self::Blend { param, points } => {
                let (left, right, mix) = blend_span(points, params[*param]);
                if mix < 0.5 { left } else { right }.dominant(params)
            }
        }
    }

    pub(crate) fn leaves(&self) -> usize {
        match self {
            Self::Clip(_) => 1,
            Self::Blend { points, .. } => points.iter().map(|(_, node)| node.leaves()).sum(),
        }
    }

    fn all_clips(&self, matches: &impl Fn(ClipId) -> bool) -> bool {
        self.find_clip(&|clip| !matches(clip)).is_none()
    }

    /// The first leaf clip, depth first, that `matches`.
    fn find_clip(&self, matches: &impl Fn(ClipId) -> bool) -> Option<ClipId> {
        match self {
            Self::Clip(clip) => matches(clip.clip).then_some(clip.clip),
            Self::Blend { points, .. } => {
                points.iter().find_map(|(_, node)| node.find_clip(matches))
            }
        }
    }
}

pub(crate) fn blend_span(points: &[(f32, BlendNode)], value: f32) -> (&BlendNode, &BlendNode, f32) {
    let upper = points.partition_point(|point| point.0 <= value);
    let (a, left) = &points[upper.saturating_sub(1)];
    let (b, right) = &points[upper.min(points.len() - 1)];
    let mix = if a == b { 0.0 } else { (value - a) / (b - a) };
    (left, right, mix)
}

pub(crate) struct State {
    pub name: String,
    pub source: Source,
    pub fallback: Option<Fallback>,
    pub fallback_clip: Option<ClipId>,
    pub rate: f32,
    pub max_cycle_hz: Option<f32>,
    pub looped: Option<bool>,
    pub hold_last: bool,
    pub root_motion: bool,
    pub reverse: bool,
    pub contacts: bool,
    pub idle: bool,
    pub terrain: bool,
    pub speed_warp: bool,
    pub orient_warp: Option<(usize, f32)>,
    pub min_seconds: f32,
    pub exits: Vec<Exit>,
    pub pick_param: Option<usize>,
    pub fidgets: Vec<ClipId>,
}

pub(crate) struct Exit {
    pub marker: Option<MarkerId>,
    pub uses_marker: bool,
    pub to: usize,
    pub sync: Option<Sync>,
    pub when: Option<Condition>,
    pub legacy: bool,
}

impl Graph {
    /// Checks the graph on its own, before any model. An error names the graph, then the
    /// layer, state, transition, blend or look chain, then the one rule that failed.
    pub(crate) fn validate(&self) -> Result<(), Error> {
        if self.graph.is_empty() {
            return Err("\"graph\" is empty: a graph needs a name".into());
        }
        self.validate_named()
            .map_err(|error| format!("graph {:?}: {error}", self.graph).into())
    }

    fn validate_named(&self) -> Result<(), Error> {
        if self.layers.is_empty() {
            return Err("\"layers\" is empty: a graph needs at least one layer".into());
        }
        if !self.foot_lock.ease.is_finite() {
            return Err("foot_lock: \"ease\" must be a finite number of seconds".into());
        }
        if let Some(look) = &self.look {
            look.validate().map_err(|error| format!("look: {error}"))?;
        }
        let mut counts = IdMap::new();
        for (name, blend) in &self.blends {
            self.validate_blend(blend)
                .and_then(|()| self.check_blend_refs(blend, None, 0, &mut counts))
                .map_err(|error| format!("blend {name:?}: {error}"))?;
        }
        let locomotion = self.locomotion();
        for index in 0..self.layers.len() {
            self.validate_layer(index, index == locomotion)?;
        }
        Ok(())
    }

    fn validate_layer(&self, index: usize, locomotion: bool) -> Result<(), Error> {
        let layer = &self.layers[index];
        if layer.name.is_empty() {
            return Err(format!("layers[{index}]: \"name\" is empty").into());
        }
        let fail = |rule: String| -> Error { format!("layer {:?}: {rule}", layer.name).into() };
        if self.layers[..index]
            .iter()
            .any(|other| other.name == layer.name)
        {
            return Err(fail(format!(
                "another layer is also named {:?}",
                layer.name
            )));
        }
        if layer.driven && !layer.states.is_empty() {
            return Err(fail("a driven layer cannot have states".into()));
        }
        if !layer.driven && layer.states.is_empty() {
            return Err(fail(
                "it has no states; give it one, or set \"driven\": true".into(),
            ));
        }
        if layer.driven && !layer.transitions.is_empty() {
            return Err(fail("a driven layer cannot have transitions".into()));
        }
        if layer.name == "base" && !matches!(layer.timeline, Timeline::World) {
            return Err(fail(
                "the layer named \"base\" must use the \"world\" timeline".into(),
            ));
        }
        if let Some(mask) = &layer.mask
            && !self.masks.contains_key(mask)
        {
            return Err(fail(format!("mask {mask:?} is not in \"masks\"")));
        }
        if layer.driven {
            return Ok(());
        }
        let initial = layer.initial()?;
        for tr in &layer.transitions {
            layer.transition(tr, &self.params)?;
        }
        for (name, state) in &layer.states {
            self.validate_state(layer, locomotion, name, state)?;
        }
        let mut reachable = vec![false; layer.states.len()];
        reachable[initial] = true;
        for _ in 0..reachable.len() {
            for tr in &layer.transitions {
                if tr.from == "*" || reachable[layer.state(&tr.from)?] {
                    reachable[layer.state(&tr.to)?] = true;
                }
            }
            for (i, state) in layer.states.values().enumerate() {
                if reachable[i] {
                    for exit in state.exit.iter().chain(&state.exits) {
                        reachable[layer.state(&exit.to)?] = true;
                    }
                }
            }
        }
        if let Some(i) = reachable.iter().position(|&r| !r) {
            let name = |i| layer.states.get_index(i).expect("state index").0;
            return Err(fail(format!(
                "state {:?} cannot be reached from the initial state {:?}: no transition or \
                 exit leads to it",
                name(i),
                name(initial)
            )));
        }
        Ok(())
    }

    /// The parameter `name` as an `f32`, for blends, warps and the engine's own inputs.
    fn number(&self, name: &str) -> Result<usize, Error> {
        self.param(name, Kind::F32)
    }

    fn param(&self, name: &str, kind: Kind) -> Result<usize, Error> {
        match self.params.get_full(name) {
            Some((i, _, declared)) if *declared == kind => Ok(i),
            Some((_, _, declared)) => Err(format!(
                "parameter {name:?} is declared {:?}, but this needs {:?}",
                declared.name(),
                kind.name()
            )
            .into()),
            None => Err(format!("parameter {name:?} is not in \"params\"").into()),
        }
    }

    /// The layer whose states pose the whole body and drive foot placement: `base`, or the
    /// first layer when none is named that.
    fn locomotion(&self) -> usize {
        self.layers
            .iter()
            .position(|layer| layer.name == "base")
            .unwrap_or(0)
    }

    fn validate_state(
        &self,
        layer: &LayerSpec,
        locomotion: bool,
        name: &str,
        state: &StateSpec,
    ) -> Result<(), Error> {
        let place = format!("state {}.{name}", layer.name);
        let fail = |rule: &str| -> Error { format!("{place}: {rule}").into() };
        let exits = state.exit.iter().map(|exit| (None, exit));
        for (index, exit) in exits.chain(state.exits.iter().enumerate().map(|(i, e)| (Some(i), e)))
        {
            let at = match index {
                Some(index) => format!("exits[{index}] (to {:?})", exit.to),
                None => format!("exit (to {:?})", exit.to),
            };
            layer
                .state(&exit.to)
                .map_err(|error| fail(&format!("{at}: {error}")))?;
            if let Some(when) = &exit.when {
                Condition::compile(when, &self.params)
                    .map_err(|error| fail(&format!("{at}: condition {when:?}: {error}")))?;
            }
            if matches!(exit.sync, Some(Sync::Marker)) && exit.marker.is_none() {
                return Err(fail(&format!(
                    "{at}: sync \"marker\" needs a \"marker\" to sync on"
                )));
            }
        }
        if state.empty {
            return validate_empty(locomotion, &place, state);
        }
        let sources = [
            state.clip.is_some(),
            state.variants.is_some(),
            state.blend1d.is_some(),
        ]
        .into_iter()
        .filter(|x| *x)
        .count();
        let rule = if sources > 1 {
            Some(
                "it sets more than one of \"clip\", \"variants\" and \"blend1d\"; a state plays one",
            )
        } else if sources == 0 && state.fallback.is_none() {
            Some("it plays nothing: give it \"clip\", \"variants\", \"blend1d\" or \"fallback\"")
        } else if state.variants.is_some() && state.pick.is_none() {
            Some("\"variants\" needs \"pick\": \"planted_foot\"")
        } else if state.pick.is_some() && state.variants.is_none() {
            Some("\"pick\" needs \"variants\"")
        } else if state.pick_param.is_some()
            && state.pick.is_none()
            && state.fallback != Some(Fallback::ProceduralDash)
        {
            Some("\"pick_param\" needs \"pick\" or the \"procedural_dash\" fallback")
        } else if state.exit.is_some() && !state.exits.is_empty() {
            Some("it sets both \"exit\" and \"exits\"; use \"exits\"")
        } else if !state.min_seconds.is_finite() || state.min_seconds < 0.0 {
            Some("\"min_seconds\" must be a finite number, 0 or more")
        } else if state.rate.is_some_and(|v| !v.is_finite() || v <= 0.0) {
            Some("\"rate\" must be a finite number above 0")
        } else if state
            .max_cycle_hz
            .is_some_and(|v| !v.is_finite() || v <= 0.0)
        {
            Some("\"max_cycle_hz\" must be a finite number above 0")
        } else if state.fallback_clip.is_some() && state.fallback.is_none() {
            Some("\"fallback_clip\" needs \"fallback\"")
        } else {
            None
        };
        if let Some(rule) = rule {
            return Err(fail(rule));
        }
        if let Some(blend) = &state.blend1d {
            self.validate_blend(blend)
                .and_then(|()| self.check_blend_refs(blend, Some(layer), 0, &mut IdMap::new()))
                .and_then(|points| {
                    if points > MAX_BLEND_POINTS {
                        return Err("expands to more than 65,536 points".into());
                    }
                    Ok(())
                })
                .map_err(|error| fail(&format!("blend1d: {error}")))?;
        }
        self.pick_param(state)
            .map_err(|error| fail(&format!("\"pick_param\": {error}")))?;
        if let Some(warp) = &state.orient_warp {
            self.number(&warp.param)
                .map_err(|error| fail(&format!("orient_warp: \"param\": {error}")))?;
            if !(0.0..=60.0).contains(&warp.max_deg) {
                return Err(fail("orient_warp: \"max_deg\" must be between 0 and 60"));
            }
        }
        Ok(())
    }

    fn pick_param(&self, state: &StateSpec) -> Result<Option<usize>, Error> {
        state
            .pick_param
            .as_ref()
            .map(|name| self.param(name, Kind::Foot))
            .transpose()
    }

    /// Checks a blend's own fields. The caller names the blend.
    fn validate_blend(&self, blend: &BlendSpec) -> Result<(), Error> {
        self.number(&blend.param)
            .map_err(|error| format!("\"param\": {error}"))?;
        if blend.points.is_empty() {
            return Err("\"points\" is empty: a blend needs at least one point".into());
        }
        for (index, (value, point)) in blend.points.iter().enumerate() {
            if !value.is_finite() {
                return Err(format!("points[{index}]: the value is not a finite number").into());
            }
            if let Some((before, _)) = index.checked_sub(1).map(|i| &blend.points[i])
                && before >= value
            {
                return Err(format!(
                    "points[{index}]: {value} is not above the point before it, {before}; \
                     point values must increase"
                )
                .into());
            }
            if let BlendPoint::Clip {
                cycle_offset,
                playback_scale,
                ..
            } = point
            {
                if !(0.0..=1.0).contains(cycle_offset) {
                    return Err(format!(
                        "points[{index}]: \"cycle_offset\" must be between 0 and 1"
                    )
                    .into());
                }
                if !playback_scale.is_finite() || *playback_scale <= 0.0 {
                    return Err(format!(
                        "points[{index}]: \"playback_scale\" must be a finite number above 0"
                    )
                    .into());
                }
            }
        }
        Ok(())
    }

    fn child_blend<'a>(
        &'a self,
        point: &'a BlendPoint,
        layer: Option<&'a LayerSpec>,
    ) -> Option<(BlendKey<'a>, &'a BlendSpec)> {
        let name = match point {
            BlendPoint::Named(name) => {
                if let Some(child) = layer
                    .and_then(|l| l.states.get(name))
                    .and_then(|s| s.blend1d.as_ref())
                {
                    return Some((BlendKey::State(name), child));
                }
                name
            }
            BlendPoint::Blend { blend } => blend,
            BlendPoint::Clip { .. } => return None,
        };
        self.blends
            .get(name)
            .map(|child| (BlendKey::Named(name), child))
    }

    // Count each occurrence, but traverse a shared subtree only once at
    // each depth. Reuse at a deeper level must still check the depth limit.
    fn check_blend_refs<'a>(
        &'a self,
        blend: &'a BlendSpec,
        layer: Option<&'a LayerSpec>,
        depth: usize,
        counts: &mut IdMap<(BlendKey<'a>, usize), usize>,
    ) -> Result<usize, Error> {
        if depth >= 8 {
            return Err(
                "blends nest more than eight levels deep, or refer back to themselves".into(),
            );
        }
        let mut total = blend.points.len();
        for (index, (_, point)) in blend.points.iter().enumerate() {
            if let Some((key, child)) = self.child_blend(point, layer) {
                let count = if let Some(&count) = counts.get(&(key, depth)) {
                    count
                } else {
                    let count = self.check_blend_refs(child, layer, depth + 1, counts)?;
                    counts.insert((key, depth), count);
                    count
                };
                total = total.saturating_add(count);
            } else if let BlendPoint::Blend { blend } = point {
                return Err(
                    format!("points[{index}]: blend {blend:?} is not in \"blends\"").into(),
                );
            }
        }
        Ok(total)
    }

    // Called only for points without a child blend, in both inspection and binding.
    fn blend_leaf(
        point: &BlendPoint,
        layer: &LayerSpec,
        model: &Model,
    ) -> Result<BlendClip, String> {
        match point {
            BlendPoint::Named(name) => {
                let clip = layer
                    .states
                    .get(name)
                    .and_then(|named| named.clip.as_ref())
                    .and_then(|names| names.resolve(model))
                    .or_else(|| model.clip(name))
                    .ok_or_else(|| {
                        format!(
                            "blend point {name:?} is neither a clip in the model, \
                         a blend, nor a state of layer {} with a clip that resolves",
                            layer.name
                        )
                    })?;
                Ok(BlendClip {
                    clip,
                    offset: 0.0,
                    scale: 1.0,
                })
            }
            BlendPoint::Clip {
                clip,
                cycle_offset,
                playback_scale,
            } => {
                let clip = clip
                    .resolve(model)
                    .ok_or_else(|| format!("blend point: {}", clip.missing()))?;
                Ok(BlendClip {
                    clip,
                    offset: *cycle_offset,
                    scale: *playback_scale,
                })
            }
            BlendPoint::Blend { .. } => unreachable!("validated blend reference"),
        }
    }

    pub(crate) fn blend_clips(
        &self,
        model: &Model,
        layer: &str,
        state: &str,
    ) -> Option<Vec<ClipId>> {
        let layer = self.layers.iter().find(|l| l.name == layer)?;
        let root = layer.states.get(state)?.blend1d.as_ref()?;
        let mut clips = IdMap::new();
        self.collect_clips(root, layer, model, &mut IdMap::new(), &mut clips);
        Some(clips.into_values().collect())
    }

    fn collect_clips<'a>(
        &'a self,
        blend: &'a BlendSpec,
        layer: &'a LayerSpec,
        model: &Model,
        seen: &mut IdMap<BlendKey<'a>, ()>,
        clips: &mut IdMap<u32, ClipId>,
    ) {
        for (_, point) in &blend.points {
            if let Some((key, child)) = self.child_blend(point, Some(layer)) {
                if seen.insert(key, ()).is_none() {
                    self.collect_clips(child, layer, model, seen, clips);
                }
            } else if let Ok(leaf) = Self::blend_leaf(point, layer, model) {
                clips.insert(leaf.clip.0, leaf.clip);
            }
        }
    }

    /// Binds a blend tree; `state` is the `layer.state` it belongs to, for errors.
    fn bind_blend(
        &self,
        blend: &BlendSpec,
        layer: &LayerSpec,
        state: &str,
        model: &Model,
    ) -> Result<BlendNode, Error> {
        let mut points = Vec::with_capacity(blend.points.len());
        for (value, point) in &blend.points {
            let node = if let Some((_, child)) = self.child_blend(point, Some(layer)) {
                self.bind_blend(child, layer, state, model)?
            } else {
                let leaf = Self::blend_leaf(point, layer, model)
                    .map_err(|error| format!("state {state}: {error}"))?;
                BlendNode::Clip(leaf)
            };
            points.push((*value, node));
        }
        Ok(BlendNode::Blend {
            param: self.number(&blend.param)?,
            points,
        })
    }

    /// The graph's name, as its file gives it.
    pub(crate) fn name(&self) -> &str {
        &self.graph
    }

    /// Resolves the graph's clips, markers and bones against a model. An error names the
    /// graph, then the layer and state or the mask, and the clip, marker or bone not found.
    pub(crate) fn bind(&self, model: &Model) -> Result<BoundGraph, Error> {
        self.bind_unnamed(model)
            .map_err(|error| format!("graph {:?}: {error}", self.graph).into())
    }

    fn bind_unnamed(&self, model: &Model) -> Result<BoundGraph, Error> {
        let locomotion = self.locomotion();
        let layers = self
            .layers
            .iter()
            .enumerate()
            .map(|(index, layer)| {
                let mask = match &layer.mask {
                    Some(name) => self.masks[name].bind(&model.skeleton).map_err(|error| {
                        format!("mask {name:?} on layer {}: {error}", layer.name)
                    })?,
                    None => vec![1.0; model.skeleton.bone_count()],
                };
                let transitions = layer
                    .transitions
                    .iter()
                    .map(|tr| layer.transition(tr, &self.params))
                    .collect::<Result<Vec<_>, Error>>()?;
                let states = layer
                    .states
                    .iter()
                    .enumerate()
                    .map(|(state_index, (name, spec))| {
                        let state = self.bind_state(name, spec, layer, model)?;
                        let terminal = state.exits.is_empty()
                            && !transitions.iter().any(|tr| {
                                tr.to != state_index
                                    && tr.from.is_none_or(|from| from == state_index)
                            });
                        if index == locomotion && terminal && !state.hold_last && !state.idle {
                            let looped = |clip| model.take(clip).is_some_and(|take| take.looped);
                            let all_looped = match &state.source {
                                Source::Single(clip) => clip.is_some_and(looped),
                                Source::Variants(clips) => {
                                    clips.iter().flatten().copied().all(looped)
                                }
                                Source::Blend(tree) => tree.all_clips(&looped),
                                Source::Empty => false,
                            };
                            let (why, fix) = if state.fallback.is_some() {
                                ("it has a \"fallback\", which can end", "")
                            } else {
                                ("its clip does not loop", "\"loop\", ")
                            };
                            if !state.looped.unwrap_or(all_looped) || state.fallback.is_some() {
                                return Err(format!(
                                    "state {}.{name}: nothing leads out of it and {why}, and the \
                                     locomotion layer must keep playing; set {fix}\"hold_last\" \
                                     or \"idle\", or add an exit or a transition from it",
                                    layer.name
                                )
                                .into());
                            }
                        }
                        Ok(state)
                    })
                    .collect::<Result<_, Error>>()?;
                Ok(Layer {
                    timeline: layer.timeline,
                    additive: layer.additive,
                    flinch: layer.flinch || layer.name == "additive",
                    mask,
                    states,
                    initial: layer.initial()?,
                    transitions,
                })
            })
            .collect::<Result<_, Error>>()?;
        let (look, look_limit) = if let Some(spec) = &self.look {
            let sum = spec
                .shares
                .as_ref()
                .map_or(spec.chain.len() as f32, |s| s.iter().sum());
            let joints = spec
                .chain
                .iter()
                .enumerate()
                .map(|(i, name)| {
                    Ok((
                        joint(&model.skeleton, name)
                            .map_err(|error| format!("look chain: {error}"))?,
                        spec.shares.as_ref().map_or(1.0, |s| s[i]) / sum,
                    ))
                })
                .collect::<Result<_, Error>>()?;
            (joints, spec.max_deg.to_radians())
        } else {
            (Vec::new(), 0.0)
        };
        Ok(BoundGraph {
            layers,
            locomotion,
            speed: self.number("speed").ok(),
            acceleration: self.number("accel").ok(),
            move_angle: self.number("move_angle").ok(),
            turn_angle: self.number("turn_angle").ok(),
            foot_ease: self
                .foot_lock
                .enabled
                .then_some(self.foot_lock.ease.max(0.060)),
            look,
            look_limit,
            look_half_life: self.look.as_ref().map_or(0., |look| look.half_life),
        })
    }

    fn bind_state(
        &self,
        name: &str,
        spec: &StateSpec,
        layer: &LayerSpec,
        model: &Model,
    ) -> Result<State, Error> {
        let state = format!("{}.{name}", layer.name);
        let source = if spec.empty {
            Source::Empty
        } else if let Some(blend) = &spec.blend1d {
            Source::Blend(self.bind_blend(blend, layer, &state, model)?)
        } else if let Some(variants) = &spec.variants {
            let clips = [
                variants.foot_l.resolve(model),
                variants.foot_r.resolve(model),
            ];
            if clips == [None; 2] && spec.fallback.is_none() {
                return Err(format!(
                    "state {state}: neither variant resolves (foot_l: {}; foot_r: {})",
                    variants.foot_l.missing(),
                    variants.foot_r.missing()
                )
                .into());
            }
            Source::Variants(clips)
        } else {
            let clip = spec.clip.as_ref().and_then(|names| names.resolve(model));
            if clip.is_none() && spec.fallback.is_none() {
                let missing = spec
                    .clip
                    .as_ref()
                    .map_or_else(|| "it names no clip".to_owned(), Names::missing);
                return Err(format!("state {state}: {missing}").into());
            }
            Source::Single(clip)
        };
        let orient_warp = spec
            .orient_warp
            .as_ref()
            .map(|warp| {
                self.number(&warp.param)
                    .map(|id| (id, warp.max_deg.to_radians()))
            })
            .transpose()?;
        let exits = spec
            .exit
            .iter()
            .chain(&spec.exits)
            .map(|exit| {
                let marker = exit.marker.as_deref().and_then(|name| model.marker(name));
                let legacy = spec.exit.is_some();
                if legacy && exit.marker.is_some() {
                    let has_marker = |clip| {
                        marker.is_some_and(|id| {
                            model.take(clip).and_then(|take| take.marker(id)).is_some()
                        })
                    };
                    let lacking = match &source {
                        Source::Single(clip) => clip.filter(|&clip| !has_marker(clip)),
                        Source::Variants(clips) => clips
                            .iter()
                            .flatten()
                            .copied()
                            .find(|&clip| !has_marker(clip)),
                        Source::Blend(tree) => tree.find_clip(&|clip| !has_marker(clip)),
                        Source::Empty => None,
                    };
                    if let Some(clip) = lacking {
                        let clip = model.take(clip).map_or("?", |take| take.clip.name.as_str());
                        return Err(format!(
                            "state {state}: exit marker {:?} is missing from clip {clip:?}",
                            exit.marker.as_deref().unwrap_or_default()
                        )
                        .into());
                    }
                }
                Ok(Exit {
                    to: layer.state(&exit.to)?,
                    marker,
                    uses_marker: exit.marker.is_some(),
                    sync: exit.sync,
                    when: exit
                        .when
                        .as_ref()
                        .map(|when| Condition::compile(when, &self.params))
                        .transpose()?,
                    legacy,
                })
            })
            .collect::<Result<_, Error>>()?;
        let fidgets = spec.fidgets.as_ref().map_or_else(Vec::new, |pattern| {
            model
                .clips
                .iter()
                .filter_map(|clip| {
                    let matches = if let Some((prefix, suffix)) = pattern.split_once('*') {
                        clip.clip
                            .name
                            .strip_prefix(prefix)
                            .is_some_and(|rest| rest.ends_with(suffix))
                    } else {
                        clip.clip.name == *pattern
                    };
                    matches.then_some(clip.id)
                })
                .collect()
        });
        let fallback_clip = spec
            .fallback_clip
            .as_ref()
            .map(|clip| {
                clip.resolve(model)
                    .ok_or_else(|| format!("state {state}: fallback_clip: {}", clip.missing()))
            })
            .transpose()?;
        Ok(State {
            name: name.to_owned(),
            source,
            fallback: spec.fallback,
            fallback_clip,
            rate: spec.rate.unwrap_or(1.0),
            max_cycle_hz: spec.max_cycle_hz,
            looped: spec.looped,
            hold_last: spec.hold_last,
            root_motion: spec.root_motion,
            reverse: spec.reverse,
            contacts: spec.contacts.unwrap_or(true),
            idle: spec.idle || name == "idle",
            terrain: spec.terrain,
            speed_warp: spec.speed_warp,
            orient_warp,
            min_seconds: spec.min_seconds,
            exits,
            pick_param: self.pick_param(spec)?,
            fidgets,
        })
    }
}

/// An empty state plays nothing, so it takes none of the fields that choose or time a clip.
/// `place` is `state layer.name`.
fn validate_empty(locomotion: bool, place: &str, state: &StateSpec) -> Result<(), Error> {
    if locomotion {
        return Err(format!(
            "{place}: an empty state cannot be on the locomotion layer (\"base\", or the first \
             layer when none is named that), which must always play something"
        )
        .into());
    }
    let set = [
        ("clip", state.clip.is_some()),
        ("variants", state.variants.is_some()),
        ("pick", state.pick.is_some()),
        ("pick_param", state.pick_param.is_some()),
        ("fallback", state.fallback.is_some()),
        ("fallback_clip", state.fallback_clip.is_some()),
        ("rate", state.rate.is_some()),
        ("max_cycle_hz", state.max_cycle_hz.is_some()),
        ("blend1d", state.blend1d.is_some()),
        ("orient_warp", state.orient_warp.is_some()),
        ("speed_warp", state.speed_warp),
        ("loop", state.looped.is_some()),
        ("hold_last", state.hold_last),
        ("root_motion", state.root_motion),
        ("reverse", state.reverse),
        ("contacts", state.contacts.is_some()),
        ("idle", state.idle),
        ("exit", state.exit.is_some()),
        ("exits", !state.exits.is_empty()),
        ("fidgets", state.fidgets.is_some()),
    ];
    if let Some((field, _)) = set.into_iter().find(|(_, set)| *set) {
        return Err(format!(
            "{place}: an empty state cannot set {field:?}; it takes only \"min_seconds\", and \
             transitions lead out of it"
        )
        .into());
    }
    if !state.min_seconds.is_finite() || state.min_seconds < 0.0 {
        return Err(format!("{place}: \"min_seconds\" must be a finite number, 0 or more").into());
    }
    Ok(())
}

impl LayerSpec {
    fn state(&self, name: &str) -> Result<usize, Error> {
        self.states
            .get_index_of(name)
            .ok_or_else(|| format!("state {name:?} is not in layer {}", self.name).into())
    }

    fn initial(&self) -> Result<usize, Error> {
        self.initial.as_ref().map_or(Ok(0), |name| {
            self.state(name).map_err(|_| {
                format!(
                    "layer {:?}: initial state {name:?} is not one of its states",
                    self.name
                )
                .into()
            })
        })
    }

    fn transition(
        &self,
        tr: &TransitionSpec,
        params: &IdMap<String, Kind>,
    ) -> Result<Transition, Error> {
        let fail = |rule: String| -> Error {
            format!("transition {}.{} -> {}: {rule}", self.name, tr.from, tr.to).into()
        };
        let flinch = self.additive && (self.flinch || self.name == "additive");
        let floor = if flinch {
            FLINCH_BLEND_FLOOR
        } else {
            POSE_BLEND_FLOOR
        };
        let blend = match tr.blend {
            None | Some(0.0) if tr.immediate => 0.0,
            Some(_) if tr.immediate => {
                return Err(fail(
                    "an \"immediate\" transition takes no \"blend\"".into(),
                ));
            }
            Some(blend) => blend,
            None => {
                return Err(fail(
                    "give it \"blend\" in seconds, or \"immediate\": true".into(),
                ));
            }
        };
        if !tr.immediate && (!blend.is_finite() || blend < floor) {
            let layer = if flinch {
                " on an additive flinch layer"
            } else {
                ""
            };
            return Err(fail(format!(
                "\"blend\" is {blend} seconds; the shortest blend{layer} is {floor}"
            )));
        }
        let from = (tr.from != "*")
            .then(|| self.state(&tr.from))
            .transpose()
            .map_err(|error| fail(format!("\"from\": {error}")))?;
        let to = self
            .state(&tr.to)
            .map_err(|error| fail(format!("\"to\": {error}")))?;
        let when = Condition::compile(&tr.when, params)
            .map_err(|error| fail(format!("condition {:?}: {error}", tr.when)))?;
        Ok(Transition {
            from,
            to,
            when,
            blend,
        })
    }
}

impl Mask {
    fn bind(&self, skeleton: &Skeleton) -> Result<Vec<f32>, Error> {
        if !(0.0..=1.0).contains(&self.falloff) {
            return Err("\"falloff\" must be between 0 and 1".into());
        }
        let root = self
            .root
            .as_deref()
            .map(|name| joint(skeleton, name))
            .transpose()?;
        let excluded = self
            .exclude
            .iter()
            .map(|name| joint(skeleton, name))
            .collect::<Result<Vec<_>, _>>()?;
        let mut weights = vec![0.0; skeleton.bone_count()];
        for (i, parent) in skeleton.parents.iter().enumerate() {
            if !excluded.contains(&i) {
                weights[i] = if root == Some(i) {
                    1.0
                } else if let Some(parent) = parent {
                    weights[*parent] * if root.is_some() { self.falloff } else { 1.0 }
                } else {
                    if root.is_none() { 1.0 } else { 0.0 }
                };
            }
        }
        Ok(weights)
    }
}

pub(crate) fn joint(skeleton: &Skeleton, name: &str) -> Result<usize, Error> {
    skeleton
        .find(name)
        .ok_or_else(|| format!("no bone named {name:?} in the model").into())
}

#[cfg(test)]
mod tests {
    use super::Graph;

    #[test]
    fn graph_supplies_optional_lean_fallback() {
        let default = Graph::looping("idle");
        let custom: Graph = serde_json::from_str(
            r#"{
                "graph": "custom",
                "layers": [],
                "lean_fallback": {
                    "default": {
                        "Bob": 0.174, "Sway": 0.11, "Chest": 21.0,
                        "StopPitch": 18.0, "StopTime": 0.39,
                        "StopReach": 0.21, "StartReach": 0.32
                    }
                }
            }"#,
        )
        .unwrap();

        assert!(default.lean(None).is_none());
        for name in [None, Some("default")] {
            assert_eq!(custom.lean(name).unwrap().reach(0.071, false).0, 0.32);
        }
    }

    #[test]
    fn every_load_error_for_nonfinite_fields_has_a_location() {
        // The streaming JSON reader rejects 1e39 before validation. Going via
        // Value narrows f64 to f32 on deserialization, exercising both guards.
        for (fields, rule) in [
            (
                r#""foot_lock":{"ease":1e39}"#,
                r#"foot_lock: "ease" must be a finite number of seconds"#,
            ),
            (
                r#""blends":{"gait":{"param":"speed","points":[[1e39,"idle"]]}}"#,
                r#"blend "gait": points[0]: the value is not a finite number"#,
            ),
        ] {
            let json = format!(
                r#"{{"graph":"bad","params":{{"speed":"f32"}},"layers":[{{"name":"base","timeline":"world","driven":true}}],{fields}}}"#
            );
            let value: serde_json::Value = serde_json::from_str(&json).unwrap();
            let graph: Graph = serde_json::from_value(value).unwrap();
            assert_eq!(
                graph.validate().unwrap_err().to_string(),
                format!("graph \"bad\": {rule}")
            );
        }
    }
}

/// A layer resolved against a particular model, in runtime state order.
#[derive(Debug)]
pub struct GraphLayer {
    /// Layer name used for graph lookups.
    pub name: String,
    /// Zero-based entry state index, unused when the layer has no states.
    pub initial: usize,
    /// States in the order used by transition indices.
    pub states: Vec<GraphState>,
    /// Source and destination indices, including marker exits. None means any state.
    pub edges: Vec<(Option<usize>, usize)>,
}

/// A snapshot of one state with all possible clips resolved for the preview model.
#[derive(Debug)]
pub struct GraphState {
    /// State name within this layer.
    pub name: String,
    /// Distinct clips available to the state, including fallback and fidget clips.
    pub clips: Vec<ClipId>,
    /// Preview loop override, or `None` to follow each clip’s own setting.
    pub looped: Option<bool>,
}

impl BlendNode {
    fn preview_clips(&self, out: &mut Vec<ClipId>) {
        match self {
            Self::Clip(c) => out.push(c.clip),
            Self::Blend { points, .. } => {
                for (_, child) in points {
                    child.preview_clips(out);
                }
            }
        }
    }
}

impl crate::Anim {
    /// Bind once when opening a graph. The owned snapshot can outlive a reload.
    pub fn graph_layers(
        &mut self,
        model: amper_assets::ModelId,
        id: crate::GraphId,
    ) -> Result<Vec<GraphLayer>, Error> {
        let spec = self
            .graphs
            .get(id.0 as usize)
            .ok_or("unknown animation graph")?;
        let entry = self
            .models
            .get_mut(&model)
            .ok_or("unknown animation model")?;
        let graph = crate::bind(&mut entry.graphs, id, spec, &entry.data)?;
        Ok(graph
            .layers
            .iter()
            .zip(&spec.layers)
            .map(|(layer, spec)| {
                let mut edges: Vec<_> = layer.transitions.iter().map(|t| (t.from, t.to)).collect();
                let states = layer
                    .states
                    .iter()
                    .enumerate()
                    .map(|(i, state)| {
                        edges.extend(state.exits.iter().map(|exit| (Some(i), exit.to)));
                        let mut clips = Vec::new();
                        match &state.source {
                            Source::Single(id) => clips.extend(*id),
                            Source::Variants(ids) => clips.extend(ids.iter().flatten().copied()),
                            Source::Blend(node) => node.preview_clips(&mut clips),
                            Source::Empty => {}
                        }
                        clips.extend(state.fallback_clip);
                        clips.extend(&state.fidgets);
                        let mut seen = std::collections::BTreeSet::new();
                        clips.retain(|id| seen.insert(id.0));
                        GraphState {
                            name: state.name.clone(),
                            clips,
                            looped: state.looped,
                        }
                    })
                    .collect();
                GraphLayer {
                    name: spec.name.clone(),
                    initial: layer.initial,
                    states,
                    edges,
                }
            })
            .collect())
    }
}
