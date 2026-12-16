//! Event-driven widget adapter for isolated packages. Keep at most one request in flight.
use super::*;
use amper_client::editor::{EditorWidget, Theme};
use amper_ui::{Quad, Ui};
use std::{
    collections::VecDeque,
    sync::{
        Arc,
        mpsc::{Receiver, TryRecvError},
    },
};
type Json = serde_json::Value;
type Response = std::io::Result<Json>;
pub(super) struct Remote {
    session: Arc<amper_plugin::Snapshot>,
    name: String,
    prev: Option<Json>,
    events: VecDeque<Json>,
    state: std::rc::Rc<std::cell::RefCell<Json>>,
    response: Option<Receiver<Response>>,
    labels: Vec<([f32; 2], String, [f32; 4])>,
    measured: Option<Vec2>,
    quads: Vec<Quad>,
    action: Option<amper_plugin::Tool>,
    gesture: Option<String>,
    selection: Vec<String>,
    revision: Option<u64>,
    pending: super::plugins::Pending,
}
impl Remote {
    pub(super) fn new(
        session: Arc<amper_plugin::Snapshot>,
        name: String,
        state: std::rc::Rc<std::cell::RefCell<Json>>,
        action: Option<amper_plugin::Tool>,
        pending: super::plugins::Pending,
    ) -> Self {
        Self {
            session,
            name,
            action,
            pending,
            prev: None,
            state,
            events: VecDeque::new(),
            response: None,
            labels: vec![],
            measured: None,
            quads: vec![],
            gesture: None,
            selection: vec![],
            revision: None,
        }
    }
}
impl EditorWidget for Remote {
    fn update(&mut self, cx: &mut PanelCx<'_>, b: Bounds, theme: Theme) {
        let size = Vec2::new(b.width, b.height);
        let cursor = cx.cursor.map(|p| (p - Vec2::new(b.x, b.y)).to_array());
        let revision = cx.scene.edit_revision();
        if self.revision != revision || !self.selection.iter().eq(cx.editor.selection()) {
            self.selection = cx.editor.selection().cloned().collect();
            self.revision = revision;
            self.events.clear();
            self.response = None;
            self.prev = None;
            self.quads.clear();
            self.labels.clear();
        }
        if let Some(rx) = &self.response {
            match rx.try_recv() {
                Err(TryRecvError::Empty) => {}
                reply => {
                    self.response = None;
                    match reply {
                        Ok(Ok(data)) => {
                            self.measured =
                                serde_json::from_value::<[f32; 2]>(data["measure"].clone())
                                    .ok()
                                    .map(Vec2::from);
                            self.labels =
                                serde_json::from_value(data["labels"].clone()).unwrap_or_default();
                            *self.state.borrow_mut() = data["state"].clone();
                            self.quads.clear();
                            if let Some(items) = data["quads"].as_array() {
                                for item in items.iter().take(4096) {
                                    if let Ok((pos, wh, color)) =
                                        serde_json::from_value::<([f32; 2], [f32; 2], [f32; 3])>(
                                            item.clone(),
                                        )
                                    {
                                        let at = Vec2::from(pos);
                                        let extent = Vec2::from(wh);
                                        if at.is_finite()
                                            && extent.is_finite()
                                            && color.iter().all(|v| v.is_finite())
                                        {
                                            self.quads.push(Quad {
                                                at,
                                                size: extent,
                                                color,
                                            });
                                        }
                                    }
                                }
                            }
                            if let Some(t) = data.get("transaction") {
                                let result = self
                                    .session
                                    .transaction(t.to_string().as_bytes())
                                    .and_then(|t| {
                                        let sample = t.operations.iter().find_map(|op| {
                                            if let amper_plugin::Operation::Sample(k) = op {
                                                Some(k.clone())
                                            } else {
                                                None
                                            }
                                        });
                                        t.apply(cx.scene, &mut cx.editor.history)?;
                                        self.gesture = sample;
                                        Ok(())
                                    });
                                if let Err(e) = result {
                                    cx.editor.property_error(&e.to_string())
                                }
                                self.revision = cx.scene.edit_revision();
                                self.prev = None;
                            } else if data["activate"] == true
                                && let Some(tool) = &self.action
                            {
                                super::plugins::run_with_actions(
                                    tool,
                                    cx.editor,
                                    cx.scene,
                                    &self.pending,
                                    data["actions"].clone(),
                                )
                            }
                        }
                        Ok(Err(e)) => cx.editor.property_error(&e.to_string()),
                        Err(_) => cx.editor.property_error("Widget worker stopped"),
                    }
                }
            }
        }
        for &(p, ref text, color) in self.labels.iter().take(128) {
            if p[0] >= 0.
                && p[0] < b.width
                && p[1] >= 0.
                && p[1] + 16. <= b.height
                && color.iter().all(|c| c.is_finite())
            {
                cx.frame.fitted_values.push((
                    Vec2::new(b.x + p[0], b.y + p[1]),
                    text.chars().take(512).collect(),
                    color,
                    b.width - p[0],
                ));
            }
        }
        if cx.pressed {
            *cx.focused = true
        }
        let event = serde_json::json!({"cursor":cursor,"pressed":cx.pressed,"held":cx.held,"released":cx.released,"wheel":cx.wheel,"size":size.to_array(),"keys":cx.keys.iter().map(|k|serde_json::json!({"code":match k.physical{PhysicalKey::Code(code)=>format!("{code:?}"),_=>String::new()},"text":k.text.as_deref(),"pressed":k.pressed,"repeat":k.repeat})).collect::<Vec<_>>()});
        if cx.wheel != 0. || !cx.keys.is_empty() || self.prev.as_ref() != Some(&event) {
            self.prev = Some(event.clone());
            let motion = |v: &Json| {
                v["pressed"] == false
                    && v["released"] == false
                    && v["wheel"].as_f64() == Some(0.)
                    && v["keys"].as_array().is_some_and(Vec::is_empty)
            };
            if motion(&event) && self.events.back().is_some_and(motion) {
                self.events.pop_back();
            }
            if self.events.len() >= 512 {
                self.events.clear();
                self.response = None;
                self.prev = None;
                if let Some(key) = self.gesture.take()
                    && let Err(e) = cx
                        .editor
                        .history
                        .finish_plugin_gesture(cx.scene, &key, true)
                {
                    cx.editor
                        .property_error(&format!("Widget overflow. Rollback failed: {e}"));
                    return;
                }
                cx.editor
                    .property_error("Widget input overflow. Interaction cancelled");
                return;
            }
            self.events.push_back(event);
        }
        if self.response.is_none() && !self.events.is_empty() {
            let selected = cx.editor.selected.as_ref().and_then(|id| cx.scene.read(id));
            let request = serde_json::json!({"event":"widget","widget":self.name,"id":cx.editor.selected,"selection":cx.editor.selection().collect::<Vec<_>>(),"selected":selected,"theme":{"ink":theme.ink,"accent":theme.accent,"axes":theme.axes,"scale":theme.scale},"events":self.events.drain(..).collect::<Vec<_>>(),"state":*self.state.borrow()});
            let session = self.session.clone();
            let (tx, rx) = std::sync::mpsc::channel();
            if std::thread::Builder::new()
                .spawn(move || {
                    let _ = tx.send(
                        session
                            .request(request)
                            .and_then(|bytes| Ok(serde_json::from_slice(&bytes)?)),
                    );
                })
                .is_ok()
            {
                self.response = Some(rx)
            }
        }
    }
    fn extent(&self) -> Option<Vec2> {
        self.measured
    }
    fn paint(&mut self, ui: &mut Ui, b: Bounds, theme: Theme) {
        let region = Vec2::new(b.width, b.height);
        let draw = ui.immediate();
        for quad in &self.quads {
            let min = quad.at.clamp(Vec2::ZERO, region);
            let size = (quad.at + quad.size).clamp(min, region) - min;
            if size.min_element() > 0. {
                draw.quads.push(Quad {
                    at: (Vec2::new(b.x, b.y) + min) * theme.scale,
                    size: size * theme.scale,
                    color: quad.color,
                });
            }
        }
    }
}

struct ScriptInput {
    drawings: Vec<String>,
    cursor: Option<Vec2>,
    pressed: bool,
    held: bool,
    released: bool,
    wheel: f32,
    size: Vec2,
    apply: bool,
    sample: bool,
    finish: bool,
    cancel: bool,
}
impl amper_script::Host for ScriptInput {
    fn actions(&self) -> Vec<String> {
        [
            "x", "y", "width", "height", "pressed", "held", "released", "wheel",
        ]
        .map(String::from)
        .into()
    }
    fn input(&self, key: &str) -> i64 {
        match key {
            "x" => self.cursor.map_or(-1, |p| p.x as i64),
            "y" => self.cursor.map_or(-1, |p| p.y as i64),
            "width" => self.size.x as i64,
            "height" => self.size.y as i64,
            "pressed" => self.pressed.into(),
            "held" => self.held.into(),
            "released" => self.released.into(),
            "wheel" => self.wheel as i64,
            _ => 0,
        }
    }
    fn effect(&mut self, _: &str, e: amper_script::Effect) {
        if let amper_script::Effect::Signal(name) = e {
            match name.as_str() {
                "apply" => self.apply = true,
                "sample" => self.sample = true,
                "finish" => self.finish = true,
                "cancel" => self.cancel = true,
                _ if self.drawings.len() < 256 => self.drawings.push(name),
                _ => {}
            }
        }
    }
}
#[derive(Clone)]
pub(super) struct SharedScript(std::rc::Rc<std::cell::RefCell<ScriptWidget>>);
impl SharedScript {
    pub(super) fn new(source: &str, key: String) -> Self {
        Self(std::rc::Rc::new(std::cell::RefCell::new(
            ScriptWidget::new(source.to_owned(), key),
        )))
    }
    pub(super) fn reload(&self, source: &str) {
        let mut widget = self.0.borrow_mut();
        if widget.source != source {
            let mut next = ScriptWidget::new(source.to_owned(), widget.key.clone());
            next.target = widget.target.take();
            next.fields = std::mem::take(&mut widget.fields);
            *widget = next;
        }
    }
}
impl EditorWidget for SharedScript {
    fn update(&mut self, cx: &mut PanelCx<'_>, b: Bounds, t: Theme) {
        self.0.borrow_mut().update(cx, b, t)
    }
    fn paint(&mut self, ui: &mut Ui, b: Bounds, t: Theme) {
        self.0.borrow_mut().paint(ui, b, t)
    }
}
struct ScriptWidget {
    key: String,
    runtime: amper_script::Runtime,
    fields: amper_edit::Component,
    source: String,

    quads: Vec<Quad>,
    target: Option<String>,
}
impl ScriptWidget {
    fn new(source: String, key: String) -> Self {
        let mut runtime = amper_script::Runtime::default();
        runtime.reload(&source).expect("validated widget program");
        Self {
            runtime,
            key,
            quads: vec![],
            source,
            fields: Default::default(),
            target: None,
        }
    }
}
impl EditorWidget for ScriptWidget {
    fn update(&mut self, cx: &mut PanelCx<'_>, b: Bounds, theme: Theme) {
        let id = cx.editor.selected.clone();
        if id != self.target {
            self.fields.clear();
            self.target = id.clone();
            self.runtime = Default::default();
            self.runtime
                .reload(&self.source)
                .expect("validated widget program");
        }
        let mut input = ScriptInput {
            drawings: vec![],
            cursor: cx.cursor.map(|p| p - Vec2::new(b.x, b.y)),
            pressed: cx.pressed,
            held: cx.held,
            released: cx.released,
            wheel: cx.wheel,
            size: Vec2::new(b.width, b.height),
            apply: false,
            sample: false,
            finish: false,
            cancel: false,
        };
        let prior = self.fields.clone();
        let replay = if cx.editor.selection().count() > 1
            && (cx.pressed || cx.held || cx.released || cx.wheel != 0.)
        {
            self.runtime.fork_widget().ok()
        } else {
            None
        };
        let original = id.as_deref().and_then(|id| cx.scene.read(id));
        let mut node = original.clone().unwrap_or_default();
        let resource = node.components.remove("ScriptResource");
        let old = node.components.insert("Script".into(), self.fields.clone());
        let mut scratch = JsonScene::new(Default::default(), [("target".into(), node)].into());
        self.quads.clear();
        if let Err(e) = self.runtime.tick(&mut scratch, &mut input) {
            cx.editor.property_error(&e.to_string());
            return;
        }
        for drawing in &input.drawings {
            let mut parts = drawing.split('|');
            let kind = parts.next().unwrap_or_default();
            let mut next = || {
                parts
                    .next()
                    .and_then(|s| s.parse::<i32>().ok())
                    .map(|v| v as f32)
            };
            let (Some(x), Some(y)) = (next(), next()) else {
                continue;
            };
            if x < 0. || y < 0. || x >= b.width || y >= b.height {
                continue;
            }
            let pos = Vec2::new(b.x + x, b.y + y);
            match kind {
                "rect" => {
                    let width = next().unwrap_or(8.).clamp(0., b.width - x);
                    let height = next().unwrap_or(8.).clamp(0., b.height - y);
                    let color =
                        std::array::from_fn(|_| next().unwrap_or(255.).clamp(0., 255.) / 255.);
                    self.quads.push(Quad {
                        at: pos * theme.scale,
                        size: Vec2::new(width, height) * theme.scale,
                        color,
                    });
                }
                "text" if y + 16. <= b.height => cx.frame.fitted_values.push((
                    pos,
                    parts.next().unwrap_or_default().to_owned(),
                    theme.accent,
                    b.width - x,
                )),
                _ => {}
            }
        }
        let Some(mut node) = scratch.read("target") else {
            return;
        };
        self.fields = node.components.remove("Script").unwrap_or_default();
        if let Some(r) = resource {
            node.components.insert("ScriptResource".into(), r);
        }
        if let Some(script) = old {
            node.components.insert("Script".into(), script);
        }
        if !(input.apply || input.sample || input.cancel || input.finish) {
            return;
        }
        let result = (|| -> std::io::Result<()> {
            if input.cancel {
                return cx
                    .editor
                    .history
                    .finish_plugin_gesture(cx.scene, &self.key, true);
            }
            if input.apply || input.sample {
                let mut changes = std::collections::BTreeMap::new();
                for target in cx.editor.selection() {
                    if Some(target) == id.as_ref() {
                        changes.insert(target.clone(), Some(node.clone()));
                        continue;
                    }
                    let mut other = cx
                        .scene
                        .read(target)
                        .ok_or_else(|| std::io::Error::other("Missing target"))?;
                    let resource = other.components.remove("ScriptResource");
                    let previous = other.components.insert("Script".into(), prior.clone());
                    let mut local =
                        JsonScene::new(Default::default(), [("target".into(), other)].into());
                    let mut host = ScriptInput {
                        drawings: vec![],
                        apply: false,
                        sample: false,
                        finish: false,
                        cancel: false,
                        ..input
                    };
                    replay
                        .as_ref()
                        .ok_or_else(|| {
                            std::io::Error::other("A selection edit requires a pointer gesture")
                        })?
                        .fork_widget()
                        .map_err(std::io::Error::other)?
                        .tick(&mut local, &mut host)
                        .map_err(std::io::Error::other)?;
                    if !host.apply && !host.sample {
                        continue;
                    }
                    let mut changed = local
                        .read("target")
                        .ok_or_else(|| std::io::Error::other("Missing widget target"))?;
                    if let Some(r) = resource {
                        changed.components.insert("ScriptResource".into(), r);
                    }
                    changed.components.remove("Script");
                    if let Some(old) = previous {
                        changed.components.insert("Script".into(), old);
                    }
                    changes.insert(target.clone(), Some(changed));
                }
                if input.sample {
                    cx.editor
                        .history
                        .plugin_sample(cx.scene, self.key.clone(), changes)?
                } else {
                    cx.editor.history.batch(cx.scene, changes, false)?
                }
            }
            if input.finish {
                cx.editor
                    .history
                    .finish_plugin_gesture(cx.scene, &self.key, false)?
            }
            Ok(())
        })();
        if let Err(e) = result {
            cx.editor.property_error(&e.to_string())
        }
    }
    fn paint(&mut self, ui: &mut Ui, _: Bounds, _: Theme) {
        ui.immediate().quads.extend_from_slice(&self.quads)
    }
}
