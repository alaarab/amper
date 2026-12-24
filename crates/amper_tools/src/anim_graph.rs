//! `amper anim-graph`: loads an animation graph against a model outside any game, prints what it
//! declares, reports binding errors, and steps a small parameter script headless so a graph can be
//! tried before a game runs it.

use std::{fmt::Write as _, fs, path::PathBuf};

use amper_anim::{
    Anim, ClipId, Foot, GraphId, GraphVars, LayerId, ParamId, Play, RigConfig, RigId,
};
use amper_assets::{Model, ModelId, read_model};
use amper_client_core::IdMap;
use amper_client_core::{AnimEvent, DataPath, Error, FrameTime, PaletteArena, Timelines};
use serde::Deserialize;
use serde_json::Value;

const USAGE: &str = "amper anim-graph GRAPH --model FILE [--sidecar FILE] [--var NAME=VALUE]...
    [--lean NAME] [--springs NAME] [--foot-presets FILE] [--foot-placement NAME]
    [--script FILE] [--seconds N] [--fps N] [--clips] [--markers] [--digest]

Loads GRAPH (JSON) against the model FILE (.glb, .apak or .zpak), prints its parameters, layers, states and
transitions, and binds it. A load or binding error is printed and the command fails. An exit whose
marker one of its state's clips does not carry is printed as a warning: the engine accepts it, and
it does not fire while that clip plays.

--foot-presets FILE checks numerical limits for Default and every FootPlacement unit.
--foot-placement NAME binds one unit (or Default if absent). --springs NAME binds a spring preset.
--lean NAME binds a lean or lean_fallback preset. Without --lean the rig checks lean_fallback.default
when present.

With --script it steps a rig headless and prints initial states and changes of state or on/off status. Script lines are

  <seconds> <param>=<value> ...        set parameters (numbers, true/false, left/right)
  <seconds> play <layer> <clip> [loop] play a clip on a layer, as a game's code would
  <seconds> stop <layer>               stop it

with '#' starting a comment and times from 0 to 3600. Every line is checked against the graph and
the model before the run starts. --seconds sets how long to run (above 0, at most 3600; default:
one second past the last line), --fps the update rate (1 to 1000, default 60). --clips lists the
model's clips. With --script, --markers prints the markers the playing clips pass, and --digest prints a hash of
every evaluated pose so two runs can be compared. The hash is of float bits: compare digests from
one build on one kind of machine, since another CPU, OS or compiler can change it.";

/// The longest run `--seconds` or a script may ask for.
const MAX_SECONDS: f64 = 3600.0;

pub(super) fn run(args: &[String]) -> Result<(), Error> {
    let mut graph = None;
    let mut model = None;
    let mut sidecar = None;
    let mut script = None;
    let mut options = Options::default();
    let mut vars = GraphVars::new();
    let mut args = args.iter();
    while let Some(arg) = args.next() {
        let mut value = |name: &str| args.next().ok_or_else(|| format!("missing {name}"));
        match arg.as_str() {
            "--help" => {
                println!("{USAGE}");
                return Ok(());
            }
            "--model" => model = Some(PathBuf::from(value("model path")?)),
            "--sidecar" => sidecar = Some(PathBuf::from(value("sidecar path")?)),
            "--script" => script = Some(PathBuf::from(value("script path")?)),
            "--var" => {
                let pair = value("NAME=VALUE")?;
                let (name, value) = pair
                    .split_once('=')
                    .ok_or_else(|| format!("--var expects NAME=VALUE, got {pair}"))?;
                vars.insert(name.to_owned(), value.to_owned());
            }
            "--lean" => options.rig.lean = Some(value("lean preset name")?.clone()),
            "--springs" => options.rig.springs = Some(value("spring preset name")?.clone()),
            "--foot-placement" => {
                options.rig.foot_placement = Some(value("foot placement unit name")?.clone());
            }
            "--foot-presets" => {
                options.foot_presets = Some(DataPath::new(value("foot placement presets path")?));
            }
            "--seconds" => options.seconds = Some(number(value("seconds")?, "seconds")?),
            "--fps" => options.fps = number(value("fps")?, "fps")?,
            "--clips" => options.clips = true,
            "--markers" => options.markers = true,
            "--digest" => options.digest = true,
            path if !path.starts_with('-') && graph.is_none() => graph = Some(PathBuf::from(path)),
            _ => return Err(format!("unknown anim-graph argument {arg}\nusage: {USAGE}").into()),
        }
    }
    let graph = graph.ok_or_else(|| format!("missing GRAPH\nusage: {USAGE}"))?;
    let model = model.ok_or_else(|| format!("missing --model\nusage: {USAGE}"))?;
    options.validate()?;
    let asset = read_model(&DataPath::new(model), sidecar.map(DataPath::new).as_ref())?;
    let script = script
        .map(|path| {
            let text =
                fs::read_to_string(&path).map_err(|error| DataPath::new(&path).error(error))?;
            Script::parse(&text).map_err(|error| DataPath::new(&path).error(error))
        })
        .transpose()?;
    let source = DataPath::new(graph);
    let bytes = source.read()?;
    let report = check(&source, &bytes, &vars, &asset, script.as_ref(), &options);
    print!("{}", report.text);
    report.result
}

#[derive(Clone)]
pub(crate) struct Options {
    pub seconds: Option<f64>,
    pub fps: f64,
    pub clips: bool,
    pub markers: bool,
    pub digest: bool,
    /// The presets the rig names, as a game's `RigConfig` does. The implicit lean fallback also applies without a name.
    pub rig: RigConfig,
    /// The FootPlacement table a game loads with `Anim::load_foot_placement_presets`.
    pub foot_presets: Option<DataPath>,
}

impl Default for Options {
    fn default() -> Self {
        Self {
            seconds: None,
            fps: 60.0,
            clips: false,
            markers: false,
            digest: false,
            rig: RigConfig::default(),
            foot_presets: None,
        }
    }
}

impl Options {
    fn validate(&self) -> Result<(), Error> {
        if let Some(seconds) = self.seconds
            && !(seconds > 0.0 && seconds <= MAX_SECONDS)
        {
            return Err(format!(
                "--seconds must be above 0 and at most {MAX_SECONDS}, not {seconds}"
            )
            .into());
        }
        if !(1.0..=1000.0).contains(&self.fps) {
            return Err(format!("--fps must be from 1 to 1000, not {}", self.fps).into());
        }
        Ok(())
    }
}

pub(crate) struct Report {
    pub text: String,
    pub result: Result<(), Error>,
}

/// Loads, describes, binds and optionally steps one graph. The text is what the command prints
/// before the error, if any; the result is an error when the graph does not load or bind.
pub(crate) fn check(
    path: &DataPath,
    bytes: &[u8],
    vars: &GraphVars,
    asset: &Model,
    script: Option<&Script>,
    options: &Options,
) -> Report {
    let mut text = String::new();
    let result = check_into(&mut text, path, bytes, vars, asset, script, options);
    Report { text, result }
}

fn check_into(
    out: &mut String,
    path: &DataPath,
    bytes: &[u8],
    vars: &GraphVars,
    asset: &Model,
    script: Option<&Script>,
    options: &Options,
) -> Result<(), Error> {
    options.validate()?;
    for clip in &asset.clips {
        asset.sidecar.validate_events(&clip.name, clip.duration)?;
    }
    describe_model(out, asset, options.clips);
    // The same substitution `Anim::load_graph` makes, so the description matches what loads.
    let mut source = std::str::from_utf8(bytes)
        .map_err(|error| path.error(error))?
        .to_owned();
    for (name, value) in vars {
        source = source.replace(&format!("{{{name}}}"), value);
    }
    let mut anim = Anim::with_capacity(1);
    if let Some(presets) = &options.foot_presets {
        let _ = writeln!(out, "foot placement limits: Default and all units");
        anim.load_foot_placement_presets(presets)?;
    }
    let model = ModelId(0);
    anim.register_model(model, asset)?;
    let graph = anim.load_graph(path, vars)?;
    let spec: Spec = serde_json::from_str(&source).map_err(|error| path.error(error))?;
    describe_graph(out, &spec);
    for warning in exit_warnings(&spec, asset, &anim, model, graph) {
        let _ = writeln!(out, "warning: {warning}");
    }
    if options.rig.lean.is_none() && anim.has_default_lean(graph) {
        let _ = writeln!(out, "implicit lean fallback: default");
    }
    describe_presets(out, options)?;
    anim.validate_graph(model, graph)
        .map_err(|error| path.error(error))?;
    let rig = anim.add_rig(model, graph, &options.rig);
    if let Some(error) = anim.binding_error(model, graph) {
        return Err(path.error(error));
    }
    let _ = writeln!(out, "binding: ok");
    if let Some(script) = script {
        step(
            out, &mut anim, asset, model, graph, rig, &spec, script, options,
        )?;
    }
    Ok(())
}

fn describe_model(out: &mut String, asset: &Model, clips: bool) {
    let bones = asset.skin.as_ref().map_or(0, |skin| skin.bones.len());
    let _ = writeln!(out, "model: {bones} bones, {} clips", asset.clips.len());
    if !clips {
        return;
    }
    for clip in &asset.clips {
        let markers = asset.sidecar.clips.get(&clip.name);
        let _ = write!(out, "  {} {:.3}s", clip.name, clip.duration);
        if markers.is_some_and(|m| m.looped) {
            let _ = write!(out, " loop");
        }
        if let Some(travel) = markers.and_then(|m| m.root_travel) {
            let _ = write!(
                out,
                " root_travel ({:.3}, {:.3}, {:.3})",
                travel.x, travel.y, travel.z
            );
        }
        let names: Vec<_> = markers
            .into_iter()
            .flat_map(|m| &m.events)
            .map(|event| event.name.as_str())
            .collect();
        if !names.is_empty() {
            let _ = write!(out, " markers {}", names.join(" "));
        }
        let _ = writeln!(out);
    }
}

/// List requested bindings before model validation can fail.
fn describe_presets(out: &mut String, options: &Options) -> Result<(), Error> {
    let rig = &options.rig;
    let presets = [
        ("lean", &rig.lean),
        ("springs", &rig.springs),
        ("foot placement", &rig.foot_placement),
    ];
    let named: Vec<_> = presets
        .iter()
        .filter_map(|(kind, name)| Some(format!("{kind} {:?}", name.as_ref()?)))
        .collect();
    if !named.is_empty() {
        let _ = writeln!(out, "rig presets: {}", named.join(", "));
    }
    if let Some(name) = &rig.foot_placement {
        let units = match &options.foot_presets {
            Some(path) => serde_json::from_slice::<Value>(&path.read()?)
                .map_err(|error| path.error(error))?["FootPlacement"]["Units"]
                .get(name)
                .is_some(),
            None => false,
        };
        if !units {
            let _ = writeln!(
                out,
                "warning: foot placement {name:?} is not a unit of the FootPlacement table, so the \
                 rig uses its Default"
            );
        }
    }
    Ok(())
}

/// The parts of a graph file the description and the script need, in file order: the engine's
/// state and parameter indices follow that order, and the first state is a layer's default.
#[derive(Deserialize)]
pub(crate) struct Spec {
    graph: String,
    #[serde(default)]
    params: IdMap<String, String>,
    layers: Vec<LayerSpec>,
}

#[derive(Deserialize)]
struct LayerSpec {
    name: String,
    #[serde(default)]
    timeline: Value,
    #[serde(default)]
    driven: bool,
    #[serde(default)]
    additive: bool,
    #[serde(default)]
    flinch: bool,
    mask: Option<String>,
    initial: Option<String>,
    #[serde(default)]
    states: IdMap<String, Value>,
    #[serde(default)]
    transitions: Vec<Value>,
}

fn describe_graph(out: &mut String, spec: &Spec) {
    let _ = writeln!(out, "graph: {}", spec.graph);
    let params: Vec<_> = spec
        .params
        .iter()
        .map(|(name, kind)| format!("{name} {kind}"))
        .collect();
    let _ = writeln!(
        out,
        "params: {}",
        if params.is_empty() {
            "none".into()
        } else {
            params.join(", ")
        }
    );
    for layer in &spec.layers {
        let mut flags = vec![layer.timeline.as_str().unwrap_or("?").to_owned()];
        for (flag, set) in [
            ("driven", layer.driven),
            ("additive", layer.additive),
            ("flinch", layer.flinch),
        ] {
            if set {
                flags.push(flag.to_owned());
            }
        }
        if let Some(mask) = &layer.mask {
            flags.push(format!("mask {mask}"));
        }
        let _ = writeln!(out, "layer {} ({})", layer.name, flags.join(", "));
        let initial = layer
            .initial
            .as_deref()
            .or_else(|| layer.states.keys().next().map(String::as_str));
        for (name, state) in &layer.states {
            let mark = if Some(name.as_str()) == initial {
                " (initial)"
            } else {
                ""
            };
            let _ = writeln!(out, "  state {name}{mark}: {}", compact(state));
        }
        for transition in &layer.transitions {
            let how = if transition["immediate"] == true {
                "immediate".into()
            } else {
                format!("blend {}", transition["blend"])
            };
            let _ = writeln!(
                out,
                "  {} -> {} when {} {how}",
                transition["from"].as_str().unwrap_or("?"),
                transition["to"].as_str().unwrap_or("?"),
                transition["when"].as_str().unwrap_or("?"),
            );
        }
    }
}

/// Exits in `exits` whose marker a clip of the state lacks. The engine binds them, and they do
/// not fire while that clip plays, so a misspelt marker leaves a state playing forever. Each
/// state is checked against the clips it plays, resolved the way the engine binds them.
fn exit_warnings(
    spec: &Spec,
    asset: &Model,
    anim: &Anim,
    model: ModelId,
    graph: GraphId,
) -> Vec<String> {
    let carries = |clip: &str, marker: &str| {
        asset
            .sidecar
            .clips
            .get(clip)
            .is_some_and(|clip| clip.events.iter().any(|event| event.name == marker))
    };
    let mut warnings = Vec::new();
    for layer in &spec.layers {
        for (name, state) in &layer.states {
            let place = format!("state {}.{name}", layer.name);
            let exits = state["exits"].as_array().into_iter().flatten();
            let mut markers = exits.filter_map(|exit| exit["marker"].as_str()).peekable();
            if markers.peek().is_none() {
                continue;
            }
            let blend = anim.blend_clips(model, graph, &layer.name, name);
            let source = plays(
                state,
                asset,
                blend.map(|ids| {
                    ids.into_iter()
                        .filter_map(|id| anim.clip_name(model, id))
                        .collect()
                }),
            );
            for marker in markers {
                let clips = match &source {
                    Plays::Clips(clips) => clips,
                    Plays::Fallback => {
                        warnings.push(format!(
                            "{place}: none of its clips is in the model, so it plays its {} \
                             fallback, and the exit on marker {marker:?} never fires",
                            state["fallback"]
                        ));
                        continue;
                    }
                };
                let lacking: Vec<_> = clips.iter().filter(|clip| !carries(clip, marker)).collect();
                match lacking.as_slice() {
                    [] => {}
                    [clip] if clips.len() == 1 => warnings.push(format!(
                        "{place}: exit marker {marker:?} is not in clip {clip:?}; the exit never fires"
                    )),
                    _ if lacking.len() == clips.len() => warnings.push(format!(
                        "{place}: exit marker {marker:?} is in none of its clips ({}); the exit \
                         never fires",
                        quoted(clips)
                    )),
                    _ => warnings.extend(lacking.iter().map(|clip| {
                        format!(
                            "{place}: exit marker {marker:?} is not in clip {clip:?}; the exit \
                             does not fire while that clip plays"
                        )
                    })),
                }
            }
        }
    }
    warnings
}

fn quoted(names: &[&str]) -> String {
    names
        .iter()
        .map(|name| format!("{name:?}"))
        .collect::<Vec<_>>()
        .join(", ")
}

/// What a state plays.
enum Plays<'a> {
    /// Its clips, in the order the engine binds them. Empty for an empty state, or for one that
    /// does not bind.
    Clips(Vec<&'a str>),
    /// None of its clips is in the model, so it plays its procedural fallback.
    Fallback,
}

/// The clips a state plays, chosen as the engine's binding chooses them: a blend's leaves, the
/// variants that resolve, or the first of a clip's names that the model has.
fn plays<'a>(state: &'a Value, asset: &Model, blend: Option<Vec<&'a str>>) -> Plays<'a> {
    if let Some(clips) = blend {
        return Plays::Clips(clips);
    }
    let mut clips = Vec::new();
    if state["empty"] == Value::Bool(true) {
        return Plays::Clips(clips);
    } else if let Some(variants) = state["variants"].as_object() {
        for side in ["foot_l", "foot_r"] {
            clips.extend(variants.get(side).and_then(|names| resolve(names, asset)));
        }
    } else {
        clips.extend(resolve(&state["clip"], asset));
    }
    if clips.is_empty() && !state["fallback"].is_null() {
        return Plays::Fallback;
    }
    clips.dedup();
    Plays::Clips(clips)
}

/// The first of `names` (one name or a list) that the model has.
fn resolve<'a>(names: &'a Value, asset: &Model) -> Option<&'a str> {
    let has = |name: &&str| asset.clips.iter().any(|clip| clip.name == *name);
    match names {
        Value::String(name) => Some(name.as_str()).filter(has),
        Value::Array(names) => names.iter().filter_map(Value::as_str).find(has),
        _ => None,
    }
}

/// One state's fields on one line, sorted by name.
fn compact(value: &Value) -> String {
    match value.as_object() {
        Some(fields) if fields.is_empty() => "{}".into(),
        Some(fields) => fields
            .iter()
            .map(|(key, value)| format!("{key} {value}"))
            .collect::<Vec<_>>()
            .join(", "),
        None => value.to_string(),
    }
}

#[derive(Debug, PartialEq)]
pub(crate) enum Action {
    Set(String, String),
    Play {
        layer: String,
        clip: String,
        looped: bool,
    },
    Stop(String),
}

/// One script action, with the line it was written on.
#[derive(Debug, PartialEq)]
pub(crate) struct Step {
    pub line: usize,
    pub time: f64,
    pub action: Action,
}

#[derive(Debug, Default)]
pub(crate) struct Script {
    pub steps: Vec<Step>,
}

impl Script {
    pub(crate) fn parse(text: &str) -> Result<Self, Error> {
        let mut steps = Vec::new();
        for (index, line) in text.lines().enumerate() {
            let text = line.split('#').next().unwrap_or_default().trim();
            if text.is_empty() {
                continue;
            }
            let line = index + 1;
            let fail = |why: &str| format!("line {line}: {why}: {text}");
            let mut words = text.split_whitespace();
            let time: f64 = words
                .next()
                .and_then(|word| word.parse().ok())
                .filter(|time| (0.0..=MAX_SECONDS).contains(time))
                .ok_or_else(|| fail("expected a time from 0 to 3600 seconds"))?;
            let rest: Vec<_> = words.collect();
            let step = |action| Step { line, time, action };
            match rest.as_slice() {
                ["play", layer, clip] | ["play", layer, clip, "loop"] => {
                    steps.push(step(Action::Play {
                        layer: (*layer).to_owned(),
                        clip: (*clip).to_owned(),
                        looped: rest.len() == 4,
                    }));
                }
                ["stop", layer] => steps.push(step(Action::Stop((*layer).to_owned()))),
                [] => return Err(fail("expected NAME=VALUE, play or stop").into()),
                assignments => {
                    for assignment in assignments {
                        let (name, value) = assignment
                            .split_once('=')
                            .ok_or_else(|| fail("expected NAME=VALUE"))?;
                        steps.push(step(Action::Set(name.to_owned(), value.to_owned())));
                    }
                }
            }
        }
        // Stable, so lines at one time apply in the order they were written.
        steps.sort_by(|a, b| a.time.total_cmp(&b.time));
        Ok(Self { steps })
    }
}

/// A script step checked against the graph and the model, so applying it cannot fail.
enum Ready {
    Number(ParamId, f32),
    Foot(ParamId, Foot),
    Play(LayerId, ClipId, bool),
    Stop(LayerId),
}

fn ready(
    anim: &Anim,
    model: ModelId,
    graph: GraphId,
    spec: &Spec,
    step: &Step,
) -> Result<Ready, Error> {
    let fail = |why: String| -> Error { format!("script line {}: {why}", step.line).into() };
    let layer = |name: &str| {
        anim.layer(graph, name)
            .ok_or_else(|| fail(format!("the graph has no layer {name:?}")))
    };
    Ok(match &step.action {
        Action::Set(name, value) => {
            let kind = spec
                .params
                .get(name)
                .ok_or_else(|| fail(format!("the graph declares no parameter {name:?}")))?;
            let param = anim.param(graph, name);
            match (kind.as_str(), value.as_str()) {
                ("foot", "left") => Ready::Foot(param, Foot::Left),
                ("foot", "right") => Ready::Foot(param, Foot::Right),
                ("foot", _) => {
                    return Err(fail(format!(
                        "{name} is a foot: left or right, not {value}"
                    )));
                }
                ("bool", "true" | "1") => Ready::Number(param, 1.0),
                ("bool", "false" | "0") => Ready::Number(param, 0.0),
                ("bool", _) => {
                    return Err(fail(format!(
                        "{name} is a bool: true or false, not {value}"
                    )));
                }
                _ => Ready::Number(
                    param,
                    value
                        .parse()
                        .ok()
                        .filter(|value: &f32| value.is_finite())
                        .ok_or_else(|| fail(format!("{name} is a number, not {value}")))?,
                ),
            }
        }
        Action::Play {
            layer: name,
            clip,
            looped,
        } => Ready::Play(
            layer(name)?,
            anim.clip(model, clip)
                .ok_or_else(|| fail(format!("the model has no clip {clip:?}")))?,
            *looped,
        ),
        Action::Stop(name) => Ready::Stop(layer(name)?),
    })
}

#[derive(Clone, PartialEq)]
struct Seen {
    state: Option<String>,
    on: bool,
}

#[allow(clippy::too_many_arguments)]
fn step(
    out: &mut String,
    anim: &mut Anim,
    asset: &Model,
    model: ModelId,
    graph: GraphId,
    rig: RigId,
    spec: &Spec,
    script: &Script,
    options: &Options,
) -> Result<(), Error> {
    let steps = script
        .steps
        .iter()
        .map(|step| ready(anim, model, graph, spec, step))
        .collect::<Result<Vec<_>, Error>>()?;
    let layers: Vec<(String, LayerId)> = spec
        .layers
        .iter()
        .filter_map(|layer| Some((layer.name.clone(), anim.layer(graph, &layer.name)?)))
        .collect();
    let width = layers.iter().map(|(name, _)| name.len()).max().unwrap_or(0);
    let markers = markers(anim, asset);
    let end = options.seconds.unwrap_or_else(|| {
        let last = script.steps.last().map_or(0.0, |step| step.time);
        (last + 1.0).min(MAX_SECONDS)
    });
    let dt = 1.0 / options.fps;
    let frames = (end / dt).ceil() as u64;
    // Division by dt can round an integral frame count up (0.14 s at 50 Hz).
    // Preserve the existing tick count and digest for those runs too.
    let whole_frames = end == (end * options.fps).round() / options.fps;
    for step in &script.steps {
        if step.time > end {
            let _ = writeln!(
                out,
                "warning: script line {}: at {:.3}s, after the run ends at {end:.3}s; it never applies",
                step.line, step.time
            );
        }
    }
    let _ = writeln!(
        out,
        "steps: {frames} at {} per second, to {end:.3}s",
        options.fps
    );
    let mut timelines = Timelines::new(1);
    let mut palettes = PaletteArena::new(1, 256);
    let mut seen = vec![
        Seen {
            state: None,
            on: false
        };
        layers.len()
    ];
    let mut next = 0;
    let mut digest = Digest::default();
    for frame in 0..=frames {
        let tick = frame as f64 * dt;
        let now = tick.min(end);
        while let Some(step) = script.steps.get(next) {
            if step.time > end || step.time > now + 1e-9 {
                break;
            }
            apply(out, anim, rig, now, step, &steps[next]);
            next += 1;
        }
        // Keep the original fixed step for every complete frame.
        let step_dt = if !whole_frames && tick > end {
            (end - (frame - 1) as f64 * dt).max(0.0) as f32
        } else {
            dt as f32
        };
        let time = FrameTime {
            index: frame,
            now: if whole_frames { tick } else { now },
            dt: if frame == 0 { 0.0 } else { step_dt },
            real_dt: step_dt,
            fixed: true,
        };
        timelines.begin(time);
        anim.update(time, &timelines, &mut palettes);
        timelines.end_frame();
        for (index, (name, layer)) in layers.iter().enumerate() {
            let Some(view) = anim.layer_view(rig, *layer) else {
                continue;
            };
            let now_seen = Seen {
                state: view.state_name().map(str::to_owned),
                on: view.weight() > 0.0,
            };
            if now_seen != seen[index] || frame == 0 {
                let state = now_seen.state.as_deref().unwrap_or("-");
                let mut line = format!("{now:8.3}  {name:width$}  ");
                if frame > 0 && now_seen.state != seen[index].state {
                    let before = seen[index].state.as_deref().unwrap_or("-");
                    let _ = write!(line, "{before} -> {state}");
                } else {
                    line.push_str(state);
                }
                if now_seen.on != seen[index].on || frame == 0 {
                    line.push_str(if now_seen.on { " (on)" } else { " (off)" });
                }
                let blend: Vec<_> = view
                    .blend()
                    .iter()
                    .map(|(clip, weight)| {
                        format!(
                            "{} {weight:.2}",
                            anim.clip_name(model, *clip).unwrap_or("?")
                        )
                    })
                    .collect();
                if !blend.is_empty() {
                    let _ = write!(line, " [{}]", blend.join(", "));
                }
                let _ = writeln!(out, "{line}");
                seen[index] = now_seen;
            }
        }
        for event in anim.events().iter().filter(|_| options.markers) {
            if let AnimEvent::Marker { layer, name, .. } = event {
                let layer = layers
                    .iter()
                    .find(|(_, id)| id == layer)
                    .map_or("?", |(name, _)| name.as_str());
                let marker = markers
                    .iter()
                    .find(|(id, _)| id == name)
                    .map_or("?", |(_, text)| text.as_str());
                let _ = writeln!(out, "{now:8.3}  {layer:width$}  marker {marker}");
            }
        }
        if let Some(pose) = anim.pose(rig) {
            digest.pose(pose);
        }
    }
    if options.digest {
        let _ = writeln!(out, "digest: {:016x}", digest.0);
    }
    Ok(())
}

/// The markers the model's clips carry, so a marker event can be printed by name.
fn markers(anim: &Anim, asset: &Model) -> Vec<(amper_anim::MarkerId, String)> {
    let mut markers: Vec<_> = asset
        .sidecar
        .clips
        .values()
        .flat_map(|clip| &clip.events)
        .filter_map(|event| Some((anim.marker(&event.name)?, event.name.clone())))
        .collect();
    markers.sort_by_key(|(id, _)| id.0);
    markers.dedup_by_key(|(id, _)| id.0);
    markers
}

fn apply(out: &mut String, anim: &mut Anim, rig: RigId, now: f64, step: &Step, ready: &Ready) {
    let mut rig = anim.rig(rig);
    match *ready {
        Ready::Number(param, value) => rig.set_param(param, value),
        Ready::Foot(param, foot) => rig.set_foot_param(param, foot),
        Ready::Play(layer, clip, looped) => rig.play(
            layer,
            clip,
            &Play {
                looped,
                ..Play::default()
            },
        ),
        Ready::Stop(layer) => rig.stop(layer, Play::default().blend),
    }
    let _ = match &step.action {
        Action::Set(name, value) => writeln!(out, "{now:8.3}  set {name} = {value}"),
        Action::Play { layer, clip, .. } => writeln!(out, "{now:8.3}  play {clip} on {layer}"),
        Action::Stop(layer) => writeln!(out, "{now:8.3}  stop {layer}"),
    };
}

/// FNV-1a over the bits of every evaluated pose.
struct Digest(u64);

impl Default for Digest {
    fn default() -> Self {
        Self(0xcbf2_9ce4_8422_2325)
    }
}

impl Digest {
    fn pose(&mut self, pose: &amper_anim::Pose) {
        let translations = pose.translations.iter().flat_map(|v| v.to_array());
        let rotations = pose.rotations.iter().flat_map(|q| q.to_array());
        for value in translations.chain(rotations) {
            for byte in value.to_bits().to_le_bytes() {
                self.0 = (self.0 ^ u64::from(byte)).wrapping_mul(0x0100_0000_01b3);
            }
        }
    }
}

fn number<T: std::str::FromStr>(value: &str, name: &str) -> Result<T, Error> {
    value
        .parse()
        .map_err(|_| format!("invalid {name} {value}").into())
}

#[cfg(test)]
mod tests {
    use amper_assets::{AnimSidecar, Bone, BoneTrack, Clip, ClipMarkers, Marker, Skin, Track, Trs};
    use amper_client_core::glam::{Quat, Vec3};

    use super::*;

    /// A body with one arm, an idle, a walk and a wave with a `release` marker.
    fn figure() -> Model {
        let bone = |name: &str, parent, translation| Bone {
            name: name.into(),
            parent,
            rest: Trs {
                translation,
                rotation: Quat::IDENTITY,
                scale: Vec3::ONE,
            },
        };
        let clip = |name: &str, bone, at| Clip {
            name: name.into(),
            fps: 10,
            duration: 1.0,
            sample_count: 11,
            tracks: vec![BoneTrack {
                bone,
                // The wave changes rotation alone so its digest exercises quaternion hashing.
                rotation: (name == "wave").then(|| Track::Constant(Quat::from_rotation_z(0.8))),
                translation: (name != "wave").then_some(Track::Constant(at)),
            }],
        };
        let bones = vec![bone("hips", None, Vec3::Y), bone("arm", Some(0), Vec3::X)];
        let mut sidecar = AnimSidecar {
            fps: 10,
            ..AnimSidecar::default()
        };
        sidecar.clips.insert(
            "wave".into(),
            ClipMarkers {
                frames: 10,
                events: vec![Marker {
                    name: "release".into(),
                    frame: 6.0,
                }],
                ..ClipMarkers::default()
            },
        );
        Model {
            skin: Some(Skin {
                joints: Skin::inverse_binds_from_bones(&bones),
                bones,
                sockets: Vec::new(),
            }),
            clips: vec![
                clip("idle", 0, Vec3::Y),
                clip("walk", 0, Vec3::new(0.0, 0.9, 0.1)),
                clip("wave", 1, Vec3::new(1.0, 0.5, 0.0)),
            ],
            sidecar,
            ..Model::default()
        }
    }

    const GRAPH: &str = r#"{
      "graph": "figure",
      "params": { "speed": "f32", "wave": "bool" },
      "masks": { "arm": { "root": "arm" } },
      "layers": [
        { "name": "base", "timeline": "world",
          "states": {
            "idle": { "clip": "{idle}", "loop": true },
            "move": { "loop": true, "blend1d": { "param": "speed", "points": [[0, "idle"], [2, "walk"]] } }
          },
          "transitions": [
            { "from": "idle", "to": "move", "when": "speed > 0.1", "blend": 0.2 },
            { "from": "move", "to": "idle", "when": "speed <= 0.1", "blend": 0.2 }
          ] },
        { "name": "upper", "timeline": "world", "mask": "arm",
          "states": {
            "none": { "empty": true },
            "wave": { "clip": "wave", "exits": [{ "marker": "MARKER", "to": "none" }] }
          },
          "transitions": [{ "from": "none", "to": "wave", "when": "wave", "blend": 0.1 }] }
      ]
    }"#;

    fn run(graph: &str, script: &str) -> Report {
        run_with(graph, script, &Options::default())
    }

    fn run_with(graph: &str, script: &str, options: &Options) -> Report {
        let path = DataPath::from_bytes("figure.json", graph.as_bytes().to_vec(), 0);
        let vars: GraphVars = [("idle".to_owned(), "idle".to_owned())]
            .into_iter()
            .collect();
        let script = Script::parse(script).expect("script");
        check(
            &path,
            graph.as_bytes(),
            &vars,
            &figure(),
            Some(&script),
            options,
        )
    }

    #[test]
    fn checker_names_duplicate_and_late_events() {
        let graph = GRAPH.replace("MARKER", "release");
        let path = DataPath::from_bytes("figure.json", graph.as_bytes().to_vec(), 0);
        for (frame, problem) in [(6.0, "duplicate event"), (10.5, "past clip end")] {
            let mut model = figure();
            let wave = model.sidecar.clips.get_mut("wave").unwrap();
            wave.frames = 11;
            wave.events.push(Marker {
                name: "release".into(),
                frame,
            });
            let report = check(
                &path,
                graph.as_bytes(),
                &GraphVars::new(),
                &model,
                None,
                &Options::default(),
            );
            let error = report.result.unwrap_err().to_string();
            for word in ["wave", "release", problem] {
                assert!(error.contains(word), "{error}");
            }
        }
    }

    #[test]
    fn a_graph_that_binds_is_described_and_stepped() {
        let graph = GRAPH.replace("MARKER", "release");
        let report = run(
            &graph,
            "0.5 speed=1\n1.0 wave=true\n1.1 wave=false\n2.0 speed=0\n",
        );
        assert!(report.result.is_ok(), "{}", report.text);
        let text = report.text;
        for line in [
            "graph: figure",
            "params: speed f32, wave bool",
            "layer base (world)",
            "  state idle (initial): clip \"idle\", loop true",
            "  idle -> move when speed > 0.1 blend 0.2",
            "layer upper (world, mask arm)",
            "  state none (initial): empty true",
            "binding: ok",
            "   0.500  set speed = 1",
            "   0.000  upper  none (off)",
            "   0.500  base   idle -> move [idle 0.50, walk 0.50]",
            "   1.000  upper  none -> wave",
            "   1.017  upper  wave (on)",
            "   1.617  upper  wave -> none",
            "   1.717  upper  none (off)",
            "   2.000  base   move -> idle",
        ] {
            assert!(
                text.lines().any(|l| l == line),
                "no line {line:?} in\n{text}"
            );
        }
        assert!(!text.contains("warning"), "{text}");
    }

    #[test]
    fn a_binding_error_fails_the_check_and_names_what_is_missing() {
        let graph = GRAPH
            .replace("MARKER", "release")
            .replace(r#""clip": "wave""#, r#""clip": "salute""#);
        let report = run(&graph, "");
        let error = report
            .result
            .expect_err("the graph does not bind")
            .to_string();
        assert!(
            !report.text.contains("implicit lean fallback: default"),
            "{}",
            report.text
        );
        // The engine's binding error, with the graph file's path in front.
        assert!(error.starts_with("figure.json: "), "{error}");
        assert!(error.contains(r#"no clip named "salute""#), "{error}");
        assert!(
            report.text.contains("layer upper (world, mask arm)"),
            "{}",
            report.text
        );
        assert!(!report.text.contains("binding: ok"));
    }

    #[test]
    fn an_exit_marker_the_clip_lacks_is_a_warning() {
        let report = run(&GRAPH.replace("MARKER", "relase"), "1.0 wave=true\n");
        assert!(report.result.is_ok(), "{}", report.text);
        assert!(
            report.text.contains(
                r#"warning: state upper.wave: exit marker "relase" is not in clip "wave"; the exit never fires"#
            ),
            "{}",
            report.text
        );
    }

    #[test]
    fn scripts_read_times_parameters_plays_and_stops() -> Result<(), Error> {
        let script = Script::parse(
            "# comment\n2.0 stop upper\n0.5 speed=1 wave=true # walk and wave\n1 play upper wave loop\n",
        )?;
        let step = |line, time, action| Step { line, time, action };
        assert_eq!(
            script.steps,
            [
                step(3, 0.5, Action::Set("speed".into(), "1".into())),
                step(3, 0.5, Action::Set("wave".into(), "true".into())),
                step(
                    4,
                    1.0,
                    Action::Play {
                        layer: "upper".into(),
                        clip: "wave".into(),
                        looped: true
                    }
                ),
                step(2, 2.0, Action::Stop("upper".into())),
            ]
        );
        let error = Script::parse("0.5 speed\n").unwrap_err().to_string();
        assert!(error.contains("line 1"), "{error}");
        for time in ["soon", "-1", "inf", "NaN", "3600.5", "1e15"] {
            let error = Script::parse(&format!("{time} speed=1\n"))
                .unwrap_err()
                .to_string();
            assert!(
                error.contains("line 1: expected a time from 0 to 3600 seconds"),
                "{error}"
            );
        }
        Ok(())
    }

    /// A base layer whose states each play some clips and leave on the `release` marker.
    const EXITS: &str = r#"{
      "graph": "figure",
      "params": { "speed": "f32" },
      "blends": {
        "gait": { "param": "speed", "points": [[0, "idle"], [1, "idle"]] },
        "other": { "param": "speed", "points": [[0, "walk"]] }
      },
      "layers": [
        { "name": "base", "timeline": "world",
          "states": {
            "idle": { "clip": "idle", "loop": true },
            "mixed": { "blend1d": { "param": "speed", "points": [
                [0, {"clip":null,"blend":"gait"}],
                [1, {"clip":"wave","cycle_offset":"bad","blend":"other"}],
                [2, {"clip":"wave","blend":"other"}]
            ] },
                       "exits": [{ "marker": "release", "to": "idle" }] },
            "start": { "clip": "salute", "fallback": "procedural_start",
                       "exits": [{ "marker": "release", "to": "idle" }] },
            "step": { "variants": { "foot_l": "walk", "foot_r": "wave" }, "pick": "planted_foot",
                      "exits": [{ "marker": "release", "to": "idle" }] },
            "waved": { "clip": ["salute", "wave"], "exits": [{ "marker": "release", "to": "idle" }] }
          },
          "transitions": [
            { "from": "idle", "to": "mixed", "when": "speed > 1", "blend": 0.2 },
            { "from": "idle", "to": "start", "when": "speed > 2", "blend": 0.2 },
            { "from": "idle", "to": "step", "when": "speed > 3", "blend": 0.2 },
            { "from": "idle", "to": "waved", "when": "speed > 4", "blend": 0.2 }
          ] }
      ]
    }"#;

    #[test]
    fn exit_markers_are_checked_against_each_states_own_clips() {
        let report = run(EXITS, "");
        assert!(report.result.is_ok(), "{}", report.text);
        let warnings: Vec<_> = report
            .text
            .lines()
            .filter(|line| line.starts_with("warning:"))
            .collect();
        assert_eq!(
            warnings,
            [
                r#"warning: state base.mixed: exit marker "release" is not in clip "idle"; the exit does not fire while that clip plays"#,
                r#"warning: state base.mixed: exit marker "release" is not in clip "walk"; the exit does not fire while that clip plays"#,
                r#"warning: state base.start: none of its clips is in the model, so it plays its "procedural_start" fallback, and the exit on marker "release" never fires"#,
                r#"warning: state base.step: exit marker "release" is not in clip "walk"; the exit does not fire while that clip plays"#,
            ],
            "{}",
            report.text
        );
    }

    #[test]
    fn script_lines_are_checked_before_the_run_and_named_by_line() {
        let graph = GRAPH.replace("MARKER", "release");
        for (script, expected) in [
            (
                "0.5 speed=1\n1.0 sped=2\n",
                r#"script line 2: the graph declares no parameter "sped""#,
            ),
            (
                "0.5 speed=fast\n",
                "script line 1: speed is a number, not fast",
            ),
            (
                "# a comment\n0.5 wave=maybe\n",
                "script line 2: wave is a bool: true or false, not maybe",
            ),
            (
                "0.5 play arms wave\n",
                r#"script line 1: the graph has no layer "arms""#,
            ),
            (
                "0.5 play upper salute\n",
                r#"script line 1: the model has no clip "salute""#,
            ),
            (
                "0.5 speed=1\n\n9.0 stop arms\n",
                r#"script line 3: the graph has no layer "arms""#,
            ),
        ] {
            let report = run(&graph, script);
            let error = report.result.expect_err(script).to_string();
            assert_eq!(error, expected, "{}", report.text);
            // Nothing ran: the error comes before the first update.
            assert!(!report.text.contains("steps:"), "{}", report.text);
        }
    }

    #[test]
    fn a_script_line_after_the_run_ends_is_a_warning() {
        let graph = GRAPH.replace("MARKER", "release");
        let options = Options {
            seconds: Some(2.0),
            ..Options::default()
        };
        let report = run_with(&graph, "0.5 speed=1\n# later\n5 speed=0\n", &options);
        assert!(report.result.is_ok(), "{}", report.text);
        assert!(
            report.text.lines().any(|line| line
                == "warning: script line 3: at 5.000s, after the run ends at 2.000s; it never applies"),
            "{}",
            report.text
        );
        assert!(!report.text.contains("set speed = 0"), "{}", report.text);
    }

    #[test]
    fn a_partial_frame_stops_before_later_markers() {
        let graph = GRAPH.replace("MARKER", "release").replace("{idle}", "wave");
        let report = run_with(
            &graph,
            "",
            &Options {
                seconds: Some(0.1),
                fps: 1.0,
                markers: true,
                ..Options::default()
            },
        );
        assert!(report.result.is_ok(), "{}", report.text);
        assert!(!report.text.contains("marker release"), "{}", report.text);
    }

    #[test]
    fn a_partial_frame_accepts_only_actions_through_the_requested_end() {
        let options = Options {
            seconds: Some(0.1),
            fps: 1.0,
            ..Options::default()
        };
        let report = run_with(
            &GRAPH.replace("MARKER", "release"),
            "0.1 speed=1\n0.9 wave=true",
            &options,
        );
        assert!(report.result.is_ok(), "{}", report.text);
        let text = report.text;
        assert!(!text.contains("set wave = true"), "{text}");
        assert!(
            text.contains(
                "warning: script line 2: at 0.900s, after the run ends at 0.100s; it never applies"
            ),
            "{text}"
        );
        assert!(
            text.contains("steps: 1 at 1 per second, to 0.100s"),
            "{text}"
        );
        assert!(text.contains("0.100  set speed = 1"), "{text}");
    }

    #[test]
    fn the_digest_is_the_same_for_the_same_run_and_changes_with_the_pose() {
        let graph = GRAPH.replace("MARKER", "release");
        let options = Options {
            digest: true,
            ..Options::default()
        };
        let digest = |script: &str| {
            let report = run_with(&graph, script, &options);
            assert!(report.result.is_ok(), "{}", report.text);
            let line = report.text.lines().last().expect("a line").to_owned();
            let hex = line.strip_prefix("digest: ").expect(&report.text);
            assert!(
                hex.len() == 16 && hex.chars().all(|c| c.is_ascii_hexdigit()),
                "{line}"
            );
            line
        };
        let walk = "0.5 speed=1\n1.5 speed=0\n";
        assert_eq!(digest(walk), digest(walk));
        assert_ne!(digest(walk), digest("0.5 speed=2\n1.5 speed=0\n"));
        assert_ne!(
            digest(walk),
            digest("0.5 speed=1\n1.0 wave=true\n1.5 speed=0\n")
        );
    }

    #[test]
    fn rig_presets_report_implicit_and_named_checks() {
        // `cape` runs from the arm back to the hips, which is not the arm's child; `Twitchy`
        // stops faster than the engine allows; `tail` is sound.
        let graph = GRAPH.replace("MARKER", "release").replacen(
            r#""layers""#,
            r#""springs": {
                "cape": { "chains": [{ "joints": ["arm", "hips"], "stiffness": 40, "damping": 6, "bend": 20 }] },
                "tail": { "chains": [{ "joints": ["hips", "arm"], "stiffness": 40, "damping": 6, "bend": 20 }] }
              },
              "lean": { "Twitchy": { "Bob": 0.1, "Sway": 0.1, "Chest": 10, "StopPitch": 10,
                                     "StopTime": 0.05, "StopReach": 0.1, "StartReach": 0.1 } },
              "layers""#,
            1,
        );
        let report = run(&graph, "");
        assert!(report.result.is_ok(), "{}", report.text);
        assert!(!report.text.contains("implicit lean fallback"));
        assert!(!report.text.contains("not checked"));
        let bad = graph.replace(r#""lean": { "Twitchy""#, r#""lean_fallback": { "default""#);
        let report = run(&bad, "");
        assert!(
            report
                .result
                .unwrap_err()
                .to_string()
                .contains(r#"lean_fallback preset "default": "StopTime""#)
        );
        assert!(
            report.text.contains("implicit lean fallback: default"),
            "{}",
            report.text
        );
        let absent = run(&bad.replace("default", "Other"), "");
        assert!(absent.result.is_ok());
        assert!(!absent.text.contains("implicit lean fallback: default"));
        let with = |lean: Option<&str>, springs: Option<&str>, feet: Option<&str>| Options {
            rig: RigConfig {
                lean: lean.map(str::to_owned),
                springs: springs.map(str::to_owned),
                foot_placement: feet.map(str::to_owned),
                ..RigConfig::default()
            },
            ..Options::default()
        };
        for (options, expected) in [
            (
                with(None, Some("cape"), None),
                r#"spring preset "cape": chains[0]: joint "hips" is not a child of "arm", the joint before it"#,
            ),
            (
                with(Some("Twitchy"), None, None),
                r#"lean preset "Twitchy": "StopTime" must be above 0.071 seconds"#,
            ),
            (
                with(Some("Brisk"), None, None),
                r#"lean preset "Brisk" is in neither "lean" nor "lean_fallback""#,
            ),
            // The figure has no pelvis, so the built-in Default leg names do not bind.
            (
                with(None, None, Some("ogre")),
                r#"foot placement preset "ogre": no bone named "pelvis""#,
            ),
        ] {
            let report = run_with(&graph, "", &options);
            let error = report.result.expect_err(expected).to_string();
            assert!(
                error.starts_with(r#"figure.json: graph "figure": "#),
                "{error}"
            );
            assert!(
                error.contains(expected),
                "{expected:?} is missing from: {error}"
            );
            assert!(!report.text.contains("binding: ok"), "{}", report.text);
        }
        let graph = graph.replace("Twitchy", "Steady").replace("0.05", "0.25");
        let report = run_with(&graph, "", &with(Some("Steady"), Some("tail"), None));
        assert!(!report.text.contains("implicit lean fallback"));
        assert!(report.result.is_ok(), "{}", report.text);
        assert!(
            report
                .text
                .lines()
                .any(|line| line == r#"rig presets: lean "Steady", springs "tail""#),
            "{}",
            report.text
        );
    }

    #[test]
    fn run_lengths_and_rates_out_of_range_are_refused() {
        let graph = GRAPH.replace("MARKER", "release");
        for (seconds, fps, expected) in [
            (
                Some(f64::INFINITY),
                60.0,
                "--seconds must be above 0 and at most 3600, not inf",
            ),
            (
                Some(1e15),
                60.0,
                "--seconds must be above 0 and at most 3600",
            ),
            (
                Some(-1.0),
                60.0,
                "--seconds must be above 0 and at most 3600, not -1",
            ),
            (Some(0.0), 60.0, "--seconds must be above 0"),
            (
                Some(f64::NAN),
                60.0,
                "--seconds must be above 0 and at most 3600, not NaN",
            ),
            (None, 0.0, "--fps must be from 1 to 1000, not 0"),
            (None, 1e9, "--fps must be from 1 to 1000"),
            (None, f64::NAN, "--fps must be from 1 to 1000"),
        ] {
            let options = Options {
                seconds,
                fps,
                ..Options::default()
            };
            let report = run_with(&graph, "0.5 speed=1\n", &options);
            let error = report.result.expect_err(expected).to_string();
            assert!(
                error.contains(expected),
                "{expected:?} is missing from: {error}"
            );
            assert!(report.text.is_empty(), "{}", report.text);
        }
    }
}
