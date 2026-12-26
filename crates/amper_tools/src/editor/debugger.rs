//! Native debugger dock. Only game replies update the displayed scene.
mod charts;
mod remote;
mod wire;
use super::{
    Bounds, Dock, EditorPanel,
    KeyCode::{Backspace, Delete, Enter, Escape, NumpadEnter},
    PanelCx, Path, PhysicalKey, Rect, Vec2,
};
use serde_json::{Value, json};
use std::{path::PathBuf, sync::mpsc};
use wire::{Capture, DebugSession};
type Color = [f32; 4];
const TEXT: Color = [0.83, 0.89, 0.96, 1.];
const DIM: Color = [0.52, 0.63, 0.76, 1.];
const BLUE: Color = [0.28, 0.76, 1., 1.];
const GREEN: Color = [0.32, 0.91, 0.68, 1.];
const GOLD: Color = [1., 0.68, 0.28, 1.];
const RED: Color = [1., 0.42, 0.38, 1.];
const GRID: Color = [0.23, 0.31, 0.4, 1.];

struct Ui<'a, 'b> {
    cx: &'a mut PanelCx<'b>,
    origin: Vec2,
    w: f32,
}
impl Ui<'_, '_> {
    fn label(&mut self, x: f32, y: f32, s: impl ToString, color: Color) {
        self.cx
            .frame
            .labels
            .push((self.origin + Vec2::new(x, y), s.to_string(), color));
    }
    fn line(&mut self, a: (f32, f32), b: (f32, f32), width: f32, color: Color) {
        self.cx.frame.lines.push((
            self.origin + Vec2::from(a),
            self.origin + Vec2::from(b),
            width,
            color,
        ));
    }
    fn hit(&self, x: f32, y: f32, w: f32, h: f32) -> bool {
        self.cx.cursor.is_some_and(|p| {
            let d = p - self.origin - Vec2::new(x, y);
            d.x >= 0. && d.x < w && d.y >= 0. && d.y < h
        })
    }
    fn button(&mut self, x: f32, y: f32, w: f32, name: &str, on: bool) -> bool {
        let hover = self.hit(x, y, w, 26.);
        if on || hover {
            self.line(
                (x, y + 24.),
                (x + w - 6., y + 24.),
                2.,
                if on { BLUE } else { DIM },
            );
        }
        self.label(
            x + 4.,
            y + 2.,
            name,
            if on {
                BLUE
            } else if hover {
                GREEN
            } else {
                TEXT
            },
        );
        hover && self.cx.pressed
    }
    fn scroll(&self, offset: &mut usize, len: usize, rows: usize) {
        if self.cx.wheel != 0. {
            *offset = offset.saturating_add_signed(-self.cx.wheel.signum() as isize * 3)
        }
        *offset = (*offset).min(len.saturating_sub(rows));
    }
}
fn fit(s: &str, w: f32) -> String {
    let n = (w / 9.) as usize;
    if s.chars().nth(n).is_some() {
        format!(
            "{}…",
            s.chars().take(n.saturating_sub(1)).collect::<String>()
        )
    } else {
        s.to_owned()
    }
}
#[derive(Clone, PartialEq, Eq, Ord, PartialOrd)]
enum Field {
    Path,
    Search,
    Property(String, String),
}
pub struct Debugger {
    open: bool,
    remote: bool,
    tab: usize,
    dir: PathBuf,
    scene: PathBuf,
    path: String,
    live: Option<DebugSession>,
    loading: Option<mpsc::Receiver<std::io::Result<Capture>>>,
    capture: Capture,
    selected: Option<u64>,
    node: String,
    field: Option<Field>,
    drafts: std::collections::BTreeMap<Field, String>,
    draft: String,
    query: String,
    replace: bool,
    pan: Option<(f32, usize)>,
    error_detail: Option<String>,
    pub(super) script: super::script::Toggle,
    sent: Value,
    refresh_stack: bool,
    last_rules: Option<std::time::Instant>,
    anchor: Option<u64>,
    choice_offset: usize,
    zoom: u32,
    stack_index: usize,
    sort: usize,
    reverse: bool,
    offset: usize,
    prop_pass: usize,
    tree_offset: usize,
    folded: std::collections::BTreeSet<(String, String)>,
    picker: Option<(String, [f32; 3], f32, usize)>,
    choices: Option<String>,
    prop_offset: usize,
    enabled: [bool; 5],
    errors_only: bool,
    status: String,
}
impl Debugger {
    pub fn new(dir: &Path, scene: &Path) -> Self {
        Self {
            open: false,
            remote: false,
            tab: 0,
            dir: dir.into(),
            scene: scene.into(),
            path: std::env::var("AMPER_GAME").unwrap_or_default(),
            live: None,
            loading: None,
            capture: Capture::default(),
            selected: None,
            node: String::new(),
            field: None,
            drafts: Default::default(),
            draft: String::new(),
            query: String::new(),
            replace: false,
            pan: None,
            error_detail: None,
            script: Default::default(),
            sent: Default::default(),
            refresh_stack: false,
            last_rules: None,
            anchor: None,
            choice_offset: 0,
            zoom: 0,
            stack_index: 0,
            sort: 3,
            reverse: false,
            offset: 0,
            prop_pass: 0,
            tree_offset: 0,
            folded: Default::default(),
            picker: None,
            choices: None,
            prop_offset: 0,
            enabled: [true; 5],
            errors_only: false,
            status: "Enter a game path to Run or an NDJSON path to Open".into(),
        }
    }
    pub fn sample(shot: &str) -> Self {
        let mut d = Self::new(Path::new("."), Path::new("studio.json"));
        d.open = true;
        d.remote = true;
        d.node = "block".into();
        d.selected = Some(84);
        d.tab = match shot {
            "stack" => 4,
            "vram" => 5,
            "debug-errors" => 3,
            "passes" => 1,
            "monitors" => 2,
            _ => 0,
        };
        d.path = "studio.ndjson".into();
        d.status = "Recording".into();
        for i in 1..=140 {
            let ms = 7.
                + (i as f64 * 0.17).sin() * 2.
                + (i % 4) as f64 * 0.4
                + if i % 42 == 0 { 12. } else { 0. };
            let scopes=["Frame","Simulation","Physics","Animation","Render","Geometry","Lighting"].iter().enumerate().map(|(k,n)|json!({"thread":1,"depth":([0,1,2,2,1,2,2][k]),"name":n,"start_ns":(ms*[0.,0.,0.,0.4,0.6,0.6,0.9][k]*1e6) as u64,"ns":(ms*[1.,0.6,0.4,0.2,0.4,0.3,0.1][k]*1e6) as u64})).collect::<Vec<_>>();
            let mut passes=["Shadows","Geometry","Lighting","Bloom","Tone map"].iter().enumerate().map(|(k,n)|json!({"frame":i,"name":n,"source":"gpu","ms":([1.37,3.82,2.14,0.82,0.36][k])})).collect::<Vec<_>>();
            passes.push(json!({"frame":i,"name":"Geometry","source":"cpu","ms":0.8+0.25*(i as f64*0.12).sin()}));
            d.capture.apply(serde_json::from_value(json!({"v":1,"type":"frame","tree":[{"id":"stage","name":"Stage","components":{}},{"id":"block","parent":"stage","name":"Block","components":{"Appearance":{"copies":3,"visible":true,"color":[0.24,0.74,1.,1.],"mode":"Solid","$choices":{"mode":["Solid","Wireframe"]}},"Light":{"power":0.8},"Position":[0,1,0]}},{"id":"rig","name":"Rig","components":{}},{"id":"key","parent":"rig","name":"Key","components":{}}],"data":{"frame":i,"ns":(ms*1e6) as u64,"interval_ns":16666667,"dropped":0,"scopes":scopes,"passes":passes,"monitors":{"live_bytes":1000000+i*4096,"draws":100+i%12,"entities":75+i/8,"sent":i*54,"received":i*122}}})).unwrap());
        }
        d.capture
            .log(true, "project.json:3   Missing mesh on Block".into());
        d.capture.diagnostics = json!({"stack":[{"name":"update","source":"scene:18","locals":{"delta":0.016,"visible":true}},{"name":"tick","source":"world:42","locals":{"frame":84}}],"memory":{"allocated_bytes":67108864,"reserved_bytes":134217728,"largest_allocations":[{"name":"Shadow atlas","size":16777216},{"name":"Scene color","size":8388608}]}});
        d.capture.stopped = true;
        d
    }
    fn error(&mut self, e: impl ToString) {
        self.status = e.to_string();
        self.capture.log(true, self.status.clone())
    }
    fn reset(&mut self) {
        self.sent = Value::Null;
        self.last_rules = None;
        self.script.rules.take();
        self.drafts.clear();
        self.selected = None;
        self.node.clear();
        self.remote = true;
        self.offset = 0;
        self.prop_pass = 0;
        self.pan = None;
        self.error_detail = None;
        self.refresh_stack = false;
        self.anchor = None;
        self.zoom = 0;
        self.tree_offset = 0;
        self.picker = None;
        self.choices = None;
        self.folded.clear();
        self.prop_offset = 0;
        self.query.clear();
        self.field = None;
    }
    fn run(&mut self) {
        match DebugSession::launch(&self.path, &self.dir, &self.scene) {
            Ok(l) => {
                self.reset();
                self.live = Some(l);
                self.capture = Capture::default();
                self.status = "Connecting…".into()
            }
            Err(e) => self.error(e),
        }
    }
    fn load(&mut self) {
        let path = self.path.clone();
        let (tx, rx) = mpsc::channel();
        std::thread::spawn(move || {
            let _ = tx.send(
                std::fs::File::open(path).and_then(|f| Capture::load(std::io::BufReader::new(f))),
            );
        });
        self.loading = Some(rx);
        self.status = "Loading…".into();
    }
    fn poll(&mut self) {
        if let Some(rx) = &self.loading
            && let Ok(result) = rx.try_recv()
        {
            self.loading = None;
            match result {
                Ok(c) => {
                    self.reset();
                    self.capture = c;
                    self.status = "Recording".into()
                }
                Err(e) => self.error(e),
            }
        }
        if let Some(l) = &mut self.live {
            match l.poll(&mut self.capture) {
                Ok(true)
                    if l.status(false) == "Connecting…"
                        && self.status.starts_with("?amper_debug=") => {}
                Ok(true) => self.status = l.status(self.capture.paused).into(),
                Ok(false) => {
                    self.live = None;
                    self.status = "Exited".into()
                }
                Err(e) => self.error(e),
            }
        }
    }
    fn inspect_rules(&mut self) {
        let connected = self.live.as_ref().is_some_and(DebugSession::connected);
        self.script.held.set(connected && self.capture.paused);
        let trouble = self.live.as_ref().and_then(|live| live.trouble.clone());
        if !connected || trouble.is_some() {
            self.script.rules.take();
        }
        self.script.trouble.replace(trouble.filter(|_| connected));
        if !connected {
            return;
        }
        if let Some(rules) = self
            .capture
            .diagnostics
            .as_object_mut()
            .and_then(|d| d.remove("rules"))
        {
            self.script
                .rules
                .replace(serde_json::from_value(rules).ok());
        }
        if self.script.get()
            // Ask once without the page too, so that it can open for a game without local files.
            && (self.script.inspecting_rules.get() || self.last_rules.is_none())
            && let Some(live) = self.live.as_mut().filter(|live| live.ready())
            && self.capture.diagnostics["script"] != true
            && self
                .last_rules
                .is_none_or(|t| t.elapsed() >= std::time::Duration::from_millis(250))
        {
            self.last_rules = Some(std::time::Instant::now());
            // Keep the visible stack and memory data until the new reply arrives.
            if let Err(e) = live.inspect_rules() {
                self.error(e);
            }
        }
    }
    fn command(&mut self, v: Value) {
        if v["op"] == "diagnostics" {
            self.capture.diagnostics = Value::Null;
            self.capture.rejection = None;
        }
        if let Some(l) = &mut self.live
            && let Err(e) = l.command(v)
        {
            self.error(e)
        }
    }
    fn focus(&mut self, f: Field, text: String) {
        self.draft = self.drafts.get(&f).cloned().unwrap_or(text);
        self.field = Some(f);
        self.replace = true
    }
    fn keys(&mut self, focused: bool, keys: &[super::KeyStroke]) {
        if !focused {
            self.field = None
        }
        for k in keys.iter().filter(|k| k.pressed) {
            if self.field.is_none() {
                break;
            }
            match k.physical {
                PhysicalKey::Code(Escape) => {
                    if let Some(field) = self.field.take() {
                        self.drafts.remove(&field);
                    }
                    break;
                }
                PhysicalKey::Code(Enter | NumpadEnter) => {
                    if self.field == Some(Field::Search)
                        && self.tab == 4
                        && self.capture.diagnostics["script"] == true
                        && let Some(expr) = self.draft.strip_prefix('=')
                    {
                        self.command(
                            json!({"op":"evaluate","expression":expr,"frame":self.stack_index}),
                        );
                        self.prop_pass = 0;
                        self.query.clear();
                    }
                    if let Some(Field::Property(id, path)) = &self.field {
                        let result = serde_json::from_str::<Value>(&self.draft)
                            .map_err(|e| format!("Invalid JSON: {e}"))
                            .and_then(|value| {
                                let old = self
                                    .capture
                                    .nodes
                                    .iter()
                                    .find(|node| &node.id == id)
                                    .and_then(|node| node.components.pointer(path))
                                    .ok_or("Property is no longer present")?;
                                if !same_type(old, &value) {
                                    return Err("Expected the same property type".into());
                                }
                                let live =
                                    self.live.as_mut().ok_or("Game ended. Edit was not sent.")?;
                                if !live.ready() {
                                    return Err("Edit not sent. Retry when connected.".into());
                                }
                                live.command(json!({"op":"edit","id":id,"path":path,"value":value}))
                                    .map_err(|e| e.to_string())
                            });
                        if let Err(e) = result {
                            self.capture.rejection = Some(e.clone());
                            self.error(e);
                            break;
                        }
                    }
                    if let Some(field) = self.field.take() {
                        self.drafts.remove(&field);
                    }
                    break;
                }
                PhysicalKey::Code(Backspace | Delete) => {
                    if self.replace {
                        self.draft.clear();
                    } else {
                        self.draft.pop();
                    }
                }
                _ => {
                    let Some(t) = &k.text else { continue };
                    if self.replace {
                        self.draft.clear()
                    }
                    self.draft.extend(t.chars().filter(|c| !c.is_control()))
                }
            }
            self.replace = false;
            match &self.field {
                Some(field @ Field::Property(..)) => {
                    self.drafts.insert(field.clone(), self.draft.clone());
                }
                Some(Field::Path) => self.path.clone_from(&self.draft),
                Some(Field::Search) => {
                    self.query.clone_from(&self.draft);
                    self.offset = 0
                }
                _ => {}
            }
        }
    }
}
impl EditorPanel<PanelCx<'_>> for Debugger {
    fn open_tool(&mut self, name: &str) -> bool {
        let Some(index) = ["Profiler", "Visual profiler", "Monitors", "Errors & log"]
            .iter()
            .position(|s| *s == name)
        else {
            return false;
        };
        self.tab = index;
        self.open = true;
        self.offset = 0;
        self.prop_pass = 0;
        self.query.clear();
        true
    }
    fn scene_switched(&mut self, path: &Path) {
        self.scene = path.to_owned();
    }
    fn dock(&self) -> Dock {
        Dock::Bottom
    }
    fn extent(&self) -> f32 {
        if self.open { 408. } else { 34. }
    }
    fn debugger_remote(&self) -> Option<bool> {
        self.open.then_some(self.remote)
    }
    fn inspects_resource(&self) -> bool {
        self.open && self.remote
    }
    fn show(&mut self, cx: &mut PanelCx<'_>, b: Bounds) {
        self.poll();
        if self.live.as_ref().is_some_and(DebugSession::native_ready) {
            let points = self.script.points.borrow();
            let message = json!({"op":"breakpoints","points":*points,"conditions":*self.script.remote_conditions.borrow()});
            if message != self.sent && !(self.sent.is_null() && points.is_empty()) {
                match self.live.as_mut().unwrap().command(message.clone()) {
                    Ok(()) => self.sent = message,
                    Err(e) => self.status = e.to_string(),
                }
            }
        }
        if self.refresh_stack && self.live.as_ref().is_some_and(DebugSession::ready) {
            self.refresh_stack = false;
            self.command(json!({"op":"diagnostics"}));
        }
        self.inspect_rules();
        self.keys(*cx.focused && !cx.pressed, cx.keys);
        let w = b.width;
        // Panel rectangles are composited over strokes. Paint the chart background first.
        let rows = (b.height / 10.).ceil().max(1.);
        for i in 0..rows as usize {
            let y = b.y + (i as f32 + 0.5) * b.height / rows;
            cx.frame.lines.push((
                Vec2::new(b.x + 5., y),
                Vec2::new(b.x + w - 5., y),
                b.height / rows + 1.,
                [0.063, 0.078, 0.105, 1.],
            ));
        }
        let mut u = Ui {
            cx,
            origin: Vec2::new(b.x, b.y),
            w,
        };
        let toggle = u.button(
            10.,
            4.,
            100.,
            if self.open { "– Close" } else { "Debugger" },
            false,
        );
        if !self.open {
            u.label(126., 6., fit(&self.status, w - 138.), DIM);
            self.open = toggle;
            return;
        }
        for (i, name) in [
            "Profiler",
            "Visual profiler",
            "Monitors",
            "Errors & log",
            "Stack trace",
            "Video RAM",
        ]
        .iter()
        .enumerate()
        {
            if u.button(
                108. + i as f32 * ((w - 108.) / 6.),
                4.,
                (w - 108.) / 6. - 2.,
                name,
                self.tab == i,
            ) {
                if i == 2 {
                    self.zoom = 0;
                    self.anchor = None;
                    self.pan = None;
                }
                self.tab = i;
                self.stack_index = 0;
                self.refresh_stack = i >= 4 && self.live.is_some();
                self.offset = 0;
                self.prop_pass = 0;
                self.query.clear()
            }
        }
        let busy = self.live.is_some() || self.loading.is_some();
        if u.button(
            10.,
            36.,
            64.,
            if self.live.is_some() { "End" } else { "Run" },
            false,
        ) && self.loading.is_none()
        {
            if self.live.take().is_some() {
                self.status = "Stopped".into()
            } else {
                self.run()
            }
        }
        if self.live.is_some() {
            for (i, op) in ["pause", "step", "resume"].iter().enumerate() {
                if !self.live.as_ref().is_some_and(DebugSession::ready) {
                    u.label(
                        84. + i as f32 * 80.,
                        38.,
                        ["Pause", "Step", "Resume"][i],
                        DIM,
                    );
                } else if u.button(
                    80. + i as f32 * 80.,
                    36.,
                    78.,
                    ["Pause", "Step", "Resume"][i],
                    self.capture.paused && i == 0,
                ) {
                    self.capture.diagnostics = Value::Null;
                    self.refresh_stack = *op != "resume" && self.tab >= 4;
                    self.command(json!({"op":op}))
                }
            }
            if u.button(
                326.,
                36.,
                132.,
                if self.capture.stopped {
                    "Record"
                } else {
                    "Stop recording"
                },
                !self.capture.stopped,
            ) {
                self.capture.stopped = !self.capture.stopped;
            }
        } else {
            if u.button(80., 36., 66., "Open", false) && !busy {
                self.load()
            }
            if u.button(150., 36., 60., "Web", false) && !busy {
                match DebugSession::browser() {
                    Ok((l, port)) => {
                        self.reset();
                        self.capture = Capture::default();
                        self.live = Some(l);
                        self.status = format!("?amper_debug={port}");
                    }
                    Err(e) => self.error(e),
                }
            }
            let active = self.field == Some(Field::Path);
            let path = if self.path.is_empty() {
                "Game or recording path"
            } else {
                &self.path
            };
            if u.button(214., 36., w - 228., &fit(path, w - 246.), active) && !busy {
                self.focus(Field::Path, self.path.clone())
            }
        }
        u.line((12., 68.), (w - 12., 68.), 1., GRID);
        // "Disconnect" takes this place while a reply is overdue.
        if self
            .live
            .as_ref()
            .is_some_and(|live| live.ready() && !live.overdue())
            && u.button(470., 36., 90., "Refresh", false)
        {
            self.command(json!({"op":"inspect"}))
        }
        if let Some(live) = &mut self.live
            && live.overdue()
            && u.button(465., 36., 132., "Disconnect", false)
        {
            live.disconnect();
            self.capture.log(
                true,
                "Reply lost. Disconnected without retrying the command.".into(),
            );
        }
        let c = &self.capture;
        let info = format!(
            "{}    {} frames    {} older    {} lost    {} error{}",
            fit(&self.status, w - 410.),
            c.frames.len(),
            c.evicted,
            c.lost,
            c.errors,
            if c.errors == 1 { "" } else { "s" }
        );
        u.label(
            14.,
            376.,
            info,
            if c.errors + c.lost as usize > 0 {
                GOLD
            } else {
                DIM
            },
        );
        self.charts(&mut u);
        self.hierarchy(&mut u, b);
        *u.cx.focused = self.field.is_some();
        if toggle {
            self.open = false;
            self.field = None;
            *u.cx.focused = false
        }
    }
}

#[test]
fn refresh_keeps_unsent_edit_until_cancel_or_new_session() {
    use winit::keyboard::Key;
    let key = |code, text: &str| super::KeyStroke {
        physical: PhysicalKey::Code(code),
        logical: Key::Character(text.into()),
        text: Some(text.into()),
        pressed: true,
        repeat: false,
    };
    let mut d = Debugger::new(Path::new("."), Path::new("scene"));
    d.scene_switched(Path::new("second.json"));
    assert_eq!(d.scene, Path::new("second.json"));
    let field = Field::Property("item".into(), "/count".into());
    d.focus(field.clone(), "1".into());
    let type_value = key(super::KeyCode::Digit2, "2");
    d.keys(true, &[type_value.clone(), key(Enter, "")]);
    assert!(d.capture.rejection.is_some());
    d.keys(false, &[]);
    d.focus(Field::Search, String::new());
    d.focus(field.clone(), "3".into());
    assert_eq!(d.draft, "2");
    d.keys(true, &[key(Escape, "")]);
    d.focus(field.clone(), "3".into());
    assert_eq!(d.draft, "3");
    d.keys(true, &[type_value]);
    d.reset();
    d.focus(field, "4".into());
    assert_eq!(d.draft, "4");
}

fn same_type(old: &Value, new: &Value) -> bool {
    // JSON has one number type. An integral sample can still represent a float axis.
    std::mem::discriminant(old) == std::mem::discriminant(new)
}
#[test]
fn numeric_editor_rejects_other_json_types() {
    assert!(same_type(&json!(0), &json!(0.5)));
    assert!(same_type(&json!(1.5), &json!(2)));
    for v in [json!("2"), Value::Null, json!({}), json!(false)] {
        assert!(!same_type(&json!(0), &v))
    }
}
