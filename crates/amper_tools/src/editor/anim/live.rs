//! A private clock lets the graph pause without pausing the editor.
use super::*;
use amper_anim::{Anim, Foot, GraphId, ParamId};
use amper_client_core::{FrameTime, PaletteArena, Timelines};
use serde_json::Value;

pub(super) struct Input {
    pub name: String,
    pub kind: String,
    pub value: f32,
    pub range: f32,
    id: ParamId,
}
pub(super) struct Live {
    pub route: Vec<usize>,
    pub delay: f32,
    pub model: amper_assets::Model,
    anim: Anim,
    graph: GraphId,
    rig: RigId,
    timelines: Timelines,
    palettes: PaletteArena,
    time: FrameTime,
    path: std::path::PathBuf,
    source: String,
    pub doc: Value,
    pub inputs: Vec<Input>,
    pub page: usize,
    pub edge: usize,
    pub weights: String,
    pub scrub: bool,
    pub dirty: bool,
}
impl Live {
    /// Bind the model to a graph for isolated playback and collect its editable layers.
    ///
    /// # Errors
    ///
    /// Reports graph file, parsing, model registration and rig binding errors, including a missing
    /// model skin.
    pub fn new(
        model: &amper_assets::Model,
        path: &DataPath,
    ) -> Result<(Self, Vec<GraphLayer>), Error> {
        let mut anim = Anim::with_capacity(1);
        anim.register_model(MODEL, model)?;
        let source = String::from_utf8(path.read()?.into_owned())?;
        let doc: Value = serde_json::from_str(&source)?;
        let graph = anim.load_graph(
            &DataPath::from_bytes(path.as_path(), source.clone().into_bytes(), 0),
            &Default::default(),
        )?;
        let layers = anim.graph_layers(MODEL, graph)?;
        let rig = anim.add_rig(MODEL, graph, &RigConfig::default());
        if rig.0 == u32::MAX {
            return Err("Graph binding failed".into());
        }
        let inputs = doc["params"]
            .as_object()
            .into_iter()
            .flatten()
            .map(|(name, kind)| Input {
                name: name.clone(),
                kind: kind.as_str().unwrap_or_default().into(),
                value: 0.,
                range: 1.,
                id: anim.param(graph, name),
            })
            .collect();
        Ok((
            Self {
                route: vec![],
                delay: 0.,
                model: amper_assets::Model {
                    skin: model.skin.clone(),
                    clips: model.clips.clone(),
                    sidecar: model.sidecar.clone(),
                    ..Default::default()
                },
                anim,
                graph,
                rig,
                doc,
                source,
                path: path.as_path().canonicalize()?,
                inputs,
                page: 0,
                edge: 0,
                weights: String::new(),
                scrub: true,
                dirty: true,
                timelines: Timelines::new(1),
                palettes: PaletteArena::new(1, model.skin.as_ref().unwrap().joints.len()),
                time: FrameTime {
                    index: 0,
                    now: 0.,
                    dt: 0.,
                    real_dt: 0.,
                    fixed: true,
                },
            },
            layers,
        ))
    }
    /// Current evaluated pose when the preview rig has one.
    pub fn pose(&self) -> Option<&Pose> {
        self.anim.pose(self.rig)
    }
    /// Validate and persist a transition expression at zero-based layer and transition indices
    /// before replacing the preview rig.
    ///
    /// # Errors
    ///
    /// Rejects invalid graphs, concurrent file changes and file access failures.
    ///
    /// # Panics
    ///
    /// Panics for missing transition fields or out-of-range indices.
    pub fn condition(&mut self, layer: usize, index: usize, text: &str) -> Result<(), Error> {
        use serde_json::value::RawValue;
        use std::collections::BTreeMap;
        use std::io::Write;
        type Obj<'a> = BTreeMap<String, &'a RawValue>;
        let root: Obj = serde_json::from_str(&self.source)?;
        let layers: Vec<Obj> = serde_json::from_str(root["layers"].get())?;
        let edges: Vec<Obj> = serde_json::from_str(layers[layer]["transitions"].get())?;
        let token = edges[index]["when"].get();
        let start = token.as_ptr() as usize - self.source.as_ptr() as usize;
        let mut next = self.source.clone();
        next.replace_range(start..start + token.len(), &serde_json::to_string(text)?);
        let path = DataPath::from_bytes(&self.path, next.clone().into_bytes(), 0);
        // Stage an independent binding. Dropping the previous Anim also frees its graph cache.
        let mut anim = Anim::with_capacity(1);
        anim.register_model(MODEL, &self.model)?;
        let graph = anim.load_graph(&path, &Default::default())?;
        anim.validate_graph(MODEL, graph)?;
        let rig = anim.add_rig(MODEL, graph, &RigConfig::default());
        if rig.0 == u32::MAX {
            return Err("Could not bind edited graph".into());
        }
        let mut tmp = tempfile::NamedTempFile::new_in(self.path.parent().ok_or("No directory")?)?;
        tmp.write_all(next.as_bytes())?;
        tmp.as_file()
            .set_permissions(std::fs::metadata(&self.path)?.permissions())?;
        if std::fs::read_to_string(&self.path)? != self.source {
            return Err("Graph changed on disk. Reopen before editing.".into());
        }
        tmp.persist(&self.path)?;
        self.route.clear();
        self.anim = anim;
        self.graph = graph;
        self.rig = rig;
        self.doc["layers"][layer]["transitions"][index]["when"] = Value::String(text.into());
        self.source = next;
        self.dirty = true;
        Ok(())
    }
}
impl Animation {
    /// Advance the preview by elapsed seconds or refresh a dirty paused pose. Text editing
    /// pauses playback.
    pub fn tick(&mut self, dt: f32) {
        if self.field.is_some() {
            self.playing = false;
            return;
        }
        if !self.playing && !self.live.dirty {
            return;
        }
        let layer = &self.layers[self.layer];
        let l = &mut self.live;
        let Some(id) = l.anim.layer(l.graph, &layer.name) else {
            return;
        };
        let mut rig = l.anim.rig(l.rig);
        for p in &l.inputs {
            if p.kind == "foot" {
                rig.set_foot_param(
                    p.id,
                    if p.value > 0. {
                        Foot::Right
                    } else {
                        Foot::Left
                    },
                );
            } else {
                rig.set_param(p.id, p.value);
            }
        }
        if let Some(&next) = l.route.last() {
            l.delay += dt * self.speed;
            if l.delay > 30. {
                self.status = "Travel timed out".into();
                self.playing = false;
                l.route.clear();
                return;
            }
            rig.preview_edge(id, next);
        }
        if l.scrub {
            rig.set_time(self.seconds);
        }
        let step = if self.playing && !l.scrub {
            dt * self.speed
        } else if l.dirty && l.time.index > 0 {
            // The runtime only evaluates transitions on positive steps. Preserve the
            // paused playhead while evaluating an input change.
            if !l.scrub {
                rig.set_time(self.seconds);
            }
            0.000001
        } else {
            0.
        };
        l.time.index += 1;
        l.time.now += f64::from(step);
        l.time.dt = step;
        l.time.real_dt = step;
        l.timelines.begin(l.time);

        l.anim.update(l.time, &l.timelines, &mut l.palettes);
        l.timelines.end_frame();
        l.dirty = false;
        let Some(view) = l.anim.layer_view(l.rig, id) else {
            return;
        };
        let Some(state) = layer
            .states
            .iter()
            .position(|s| Some(s.name.as_str()) == view.state_name())
        else {
            return;
        };
        let weights = view.blend();
        let mut totals = std::collections::BTreeMap::new();
        for &(clip, w) in weights {
            if let Some(name) = l.anim.clip_name(MODEL, clip) {
                *totals.entry(name).or_insert(0.) += w;
            }
        }
        l.weights = totals
            .into_iter()
            .map(|(name, w)| format!("{name} {:.0}%", w * 100.))
            .collect::<Vec<_>>()
            .join("   ");
        let take = weights
            .iter()
            .rev()
            .max_by(|a, b| a.1.total_cmp(&b.1))
            .and_then(|(id, _)| layer.states[state].clips.iter().position(|c| c == id))
            .unwrap_or(0);
        let phase = view.phase();
        let settled = view.settled();
        let changed = state != self.state || take != self.take;
        let seek = l.scrub;
        l.scrub = false;
        if changed {
            let playing = self.playing;
            self.state = state;
            self.take = take;
            let drag = self.drag.take();
            self.reset();
            if matches!(drag, Some(Drag::Slider(..) | Drag::Pad)) {
                self.drag = drag;
            }
            self.playing = playing;
            self.scroll = state.saturating_sub(1);
        }
        if settled && self.live.route.last() == Some(&state) {
            self.live.route.pop();
            self.live.delay = 0.;
            if self.live.route.is_empty() {
                self.playing = false;
                self.status = format!("Arrived at {}", self.layers[self.layer].states[state].name);
            }
        }
        if !self.live.route.is_empty() {
            self.playing = true;
        }
        if self.playing
            && !seek
            && self.live.route.is_empty()
            && !changed
            && !self.looping
            && (phase >= 1. || phase * self.clip().duration + 0.0001 < self.seconds)
        {
            self.seconds = self.clip().duration;
            self.playing = false;
            self.live.scrub = true;
        } else if self.live.route.is_empty()
            && self.playing
            && self.looping
            && phase >= 1.
            && !changed
        {
            self.seconds = 0.;
            self.live.scrub = true;
        } else if !seek || changed {
            self.seconds = phase * self.clip().duration;
        }
    }
}

impl Animation {
    /// Clear marker selections and undo or redo a track edit, reporting the result in the status
    /// line.
    pub fn history(&mut self, redo: bool) {
        self.selected = None;
        self.span = None;
        self.status = match self.events.history(redo) {
            Ok(()) => if redo {
                "Redid track edit"
            } else {
                "Undid track edit"
            }
            .into(),
            Err(e) => e.to_string(),
        };
    }
    /// Switch between playback and pause, rewinding first if the clip has ended.
    pub fn toggle_play(&mut self) {
        if self.seconds >= self.clip().duration {
            self.seconds = 0.;
            self.live.scrub = true;
        }
        self.playing = !self.playing;
    }
    /// Handle an animation editor keystroke and indicate whether the editor consumed it.
    pub fn key(&mut self, key: &KeyStroke) -> bool {
        if matches!(key.physical, PhysicalKey::Code(ControlLeft | ControlRight)) {
            self.ctrl = key.pressed;
            return false;
        }
        if !key.pressed {
            return false;
        }
        let PhysicalKey::Code(code) = key.physical else {
            return false;
        };
        let Some((field, mut text)) = self.field.take() else {
            if self.drag.is_some() {
                if code == Escape {
                    let fps = f32::from(self.events.data.fps);
                    if let Some(i) = self.selected {
                        self.seconds =
                            self.events.data.clips[&self.clip().name].events[i].frame / fps;
                    } else if let Some((i, k)) = self.span {
                        self.seconds = self.spans()[i][k] / fps;
                    }
                    self.drag = None;
                    self.status = "Cancelled drag".into();
                }
                return true;
            }
            match code {
                KeyZ | KeyY if self.ctrl => self.history(code == KeyY),
                Space => self.toggle_play(),
                Delete => self.delete(),
                ArrowLeft | ArrowRight => {
                    let fps = f32::from(self.events.data.fps);
                    self.seconds = ((self.seconds * fps).round()
                        + if code == ArrowLeft { -1. } else { 1. })
                    .clamp(0., self.clip().duration * fps)
                        / fps;
                    self.playing = false;
                    self.live.scrub = true;
                }
                _ => return false,
            }
            return true;
        };
        match code {
            Escape => return true,
            Backspace => {
                text.pop();
            }
            Enter | NumpadEnter if !text.trim().is_empty() => {
                let name = self.clip().name.clone();
                let duration = self.clip().duration;
                let result = match field {
                    Field::Condition(layer, i) => self.live.condition(layer, i, &text),
                    Field::Event(Some(i)) => {
                        self.events.edit_event(&name, duration, i, Some(&text))
                    }
                    Field::Event(None) => {
                        self.save(None, text);
                        return true;
                    }
                    Field::Contact => {
                        self.contact = text;
                        self.span = None;
                        self.add_span();
                        return true;
                    }
                    Field::Frame => match text.parse::<f32>() {
                        Ok(v)
                            if (0. ..=duration * f32::from(self.events.data.fps)).contains(&v) =>
                        {
                            self.move_to(v);
                            return true;
                        }
                        _ => Err("Frame outside the clip".into()),
                    },
                    Field::Number(i) => match text.parse::<f32>() {
                        Ok(v) if v.is_finite() => {
                            let p = &mut self.live.inputs[i];
                            p.value = v;
                            p.range = p.range.max(v.abs());
                            self.live.dirty = true;
                            Ok(())
                        }
                        _ => Err("Expected a finite number".into()),
                    },
                };
                match result {
                    Ok(()) => {
                        self.status = "Applied".into();
                        return true;
                    }
                    Err(e) => self.status = e.to_string(),
                }
            }
            _ => {
                if let Some(t) = &key.text {
                    text.extend(t.chars().filter(|c| !c.is_control()));
                }
            }
        }
        self.field = Some((field, text));
        true
    }
    /// Start and end frame pairs for the selected contact track, empty when absent.
    pub fn spans(&self) -> Vec<[f32; 2]> {
        self.events
            .data
            .clips
            .get(&self.clip().name)
            .and_then(|m| m.contacts.get(&self.contact))
            .cloned()
            .unwrap_or_default()
    }
    /// Publish contact frame pairs and select the requested interval and endpoint on success.
    /// Failures appear in the status line.
    pub fn save_spans(&mut self, spans: Vec<[f32; 2]>, selection: Option<(usize, usize)>) {
        let id = self.clip().name.clone();
        self.status = match self
            .events
            .contacts(&id, self.clip().duration, &self.contact, spans)
        {
            Ok(()) => {
                self.selected = None;
                self.span = selection;
                "Saved contact".into()
            }
            Err(e) => e.to_string(),
        };
    }
    /// Pause and scrub to a frame position, moving any selected marker or contact endpoint with
    /// the playhead.
    ///
    /// # Panics
    ///
    /// Panics if a stored selection no longer indexes the active track.
    pub fn move_to(&mut self, value: f32) {
        let fps = f32::from(self.events.data.fps);
        self.seconds = value / fps;
        self.seconds = self.frame() / fps;
        self.playing = false;
        self.live.scrub = true;
        if let Some(i) = self.selected {
            self.save(
                Some(i),
                self.events.data.clips[&self.clip().name].events[i]
                    .name
                    .clone(),
            );
        } else if let Some((i, k)) = self.span {
            let mut spans = self.spans();
            spans[i][k] = if k == 0 {
                self.frame().min(spans[i][1])
            } else {
                self.frame().max(spans[i][0])
            };
            self.seconds = spans[i][k] / fps;
            self.save_spans(spans, Some((i, k)));
        }
    }
    /// Try to insert a contact interval of up to three frames near the playhead and select its
    /// start.
    pub fn add_span(&mut self) {
        self.selected = None;
        self.span = None;
        let mut spans = self.spans();
        let fps = f32::from(self.events.data.fps);
        let end = self
            .events
            .data
            .clips
            .get(&self.clip().name)
            .map_or(f32::MAX, |c| c.frames as f32)
            .min(self.clip().duration * fps);
        let at = self.frame().min(end);
        let start = at.min((end - 1.).max(0.));
        spans.push([start, (start + 3.).min(end)]);
        let index = spans.len() - 1;
        self.save_spans(spans, Some((index, 0)));
    }
    /// Playhead position in sidecar frames, rounded and capped at clip duration when snapping is
    /// enabled.
    pub fn frame(&self) -> f32 {
        let fps = f32::from(self.events.data.fps);
        let frame = self.seconds * fps;
        if self.snap {
            frame.round().min(self.clip().duration * fps)
        } else {
            frame
        }
    }
    /// Remove the selected contact interval or event and show the outcome in the status line.
    pub fn delete(&mut self) {
        if let Some((i, _)) = self.span.take() {
            let id = self.clip().name.clone();
            self.status = match self
                .events
                .remove_span(&id, self.clip().duration, &self.contact, i)
            {
                Ok(()) => "Removed interval".into(),
                Err(e) => e.to_string(),
            };
        } else if let Some(i) = self.selected.take() {
            let id = self.clip().name.clone();
            self.status = match self.events.edit_event(&id, self.clip().duration, i, None) {
                Ok(()) => "Removed key".into(),
                Err(e) => e.to_string(),
            };
        }
    }
}

#[test]
fn condition_edits_are_validated_before_publication() -> Result<(), Error> {
    let dir = tempfile::tempdir()?;
    let file = dir.path().join("graph.json");
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    let original = std::fs::read_to_string(root.join("examples/editor/bobbin.graph.json"))?;
    std::fs::write(&file, &original)?;
    let model = amper_assets::read_model(
        &DataPath::new(root.join("tests/art/bobbin/export/bobbin.glb")),
        None,
    )?;
    let (mut live, _) = Live::new(&model, &DataPath::new(&file))?;
    assert!(live.condition(0, 0, "missing_param").is_err());
    assert_eq!(std::fs::read_to_string(&file)?, original);
    live.condition(0, 0, "true")?;
    assert_eq!(
        std::fs::read_to_string(&file)?,
        original.replace(r#""when":"alert""#, r#""when":"true""#)
    );
    std::fs::write(&file, &original)?;
    assert!(live.condition(0, 0, "false").is_err());
    assert_eq!(std::fs::read_to_string(&file)?, original);
    Ok(())
}

#[test]
fn travel_waits_for_both_empty_layer_fades() -> Result<(), Error> {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    let model = amper_assets::read_model(
        &DataPath::new(root.join("tests/art/bobbin/export/bobbin.glb")),
        None,
    )?;
    let dir = tempfile::tempdir()?;
    let graph = dir.path().join("graph.json");
    std::fs::write(
        &graph,
        r#"{"graph":"Fade","params":{"enabled":"bool"},"layers":[
      {"name":"base","timeline":"world","states":{"idle":{"clip":"idle","loop":true}}},
      {"name":"upper","timeline":"world","initial":"none","states":{"none":{"empty":true},"move":{"clip":"idle","loop":true}},
      "transitions":[{"from":"none","to":"move","when":"enabled","blend":0.3},{"from":"move","to":"none","when":"!enabled","blend":0.3}]}]}"#,
    )?;
    let events = Events::load(dir.path().join("model.anim.json"))?;
    let mut host = Headless::new(
        HeadlessConfig {
            gpu: Gpu::None,
            ..Default::default()
        },
        |cx| Viewer::new(cx, model, DataPath::new(graph), events, Preset::Mobile),
    )?;
    let p = &mut host.game().panel;
    p.choose(1, p.layers[1].initial);
    p.tick(0.);
    let layer = p.live.anim.layer(p.live.graph, "upper").unwrap();
    for (name, weight) in [("move", 1.), ("none", 0.)] {
        let dest = p.layers[1]
            .states
            .iter()
            .position(|s| s.name == name)
            .unwrap();
        p.live.route.push(dest);
        p.playing = true;
        for _ in 0..6 {
            p.tick(0.016);
        }
        assert_eq!(p.state, dest);
        assert!(p.playing);
        for _ in 0..60 {
            p.tick(0.016);
        }
        assert!(!p.playing);
        assert_eq!(
            p.live.anim.layer_view(p.live.rig, layer).unwrap().weight(),
            weight
        );
    }
    Ok(())
}
