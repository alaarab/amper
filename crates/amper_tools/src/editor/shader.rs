//! Material graph workspace using the animation viewer's overlay and input path.
use super::*;
use amper_client::{
    headless::{Gpu, Headless, HeadlessConfig},
    render::Preset,
    ui::DevOverlay,
};
use amper_render::shader_graph::{Graph, Node, Op};
use std::path::PathBuf;
mod canvas;
mod library;
mod sphere;
type Ink = [f32; 4];
const WHITE: Ink = [0.88, 0.93, 1., 1.];
const MUTED: Ink = [0.48, 0.62, 0.78, 1.];
const GREEN: Ink = [0.19, 0.92, 0.73, 1.];
const GOLD: Ink = [1., 0.7, 0.32, 1.];
const BLUE: Ink = [0.42, 0.67, 1., 1.];
const W: f32 = 182.;
const SIDE: f32 = 1110.;
fn pos(n: &Node) -> Vec2 {
    Vec2::new(n.position[0] as f32, n.position[1] as f32)
}
fn port(i: usize) -> Vec2 {
    Vec2::new(0., 62. + 30. * i as f32)
}
fn output() -> Vec2 {
    Vec2::new(W, 24.)
}
fn height(n: &Node) -> f32 {
    54. + 30. * n.inputs.len().max(1) as f32
}
fn near(p: Vec2, q: Vec2) -> bool {
    p.distance_squared(q) < 225.
}
fn inside(p: Vec2, a: Vec2, w: f32, h: f32) -> bool {
    p.cmpge(a).all() && p.cmplt(a + Vec2::new(w, h)).all()
}

pub(super) fn run(path: PathBuf, capture: Option<(&str, &Path)>) -> Result<(), Error> {
    let graph: Graph = if path.try_exists()? {
        serde_json::from_slice(&std::fs::read(&path)?)?
    } else {
        Graph {
            version: 1,
            nodes: [(1, Node::new(Op::Pbr, [820, 260]))].into(),
        }
    };
    let scripted = capture.is_some();

    let preset = match std::env::var("AMPER_EDITOR_PRESET").as_deref() {
        Ok("low") => Preset::Mobile,
        Ok("high") => Preset::High,
        _ => Preset::Medium,
    };
    graph.validate_shaders(preset)?;
    let init = move |cx: &mut InitCx<'_>| -> Result<Workspace, Error> {
        cx.ui.load_font(&DataPath::from_bytes(
            "Inter-Regular.ttf",
            include_bytes!("../../../amper_client/examples/assets/Inter-Regular.ttf").as_slice(),
            0,
        ))?;
        cx.input.load_actions(&DataPath::from_bytes("actions.json",br#"{"contexts":{"menu":{"actions":{"context":{"kind":"button","bindings":[{"device":"keyboard_mouse","control":"MouseRight"}]},"box":{"kind":"button","bindings":[{"device":"keyboard_mouse","control":"MouseMiddle"}]},"pick":{"kind":"button","bindings":[{"device":"keyboard_mouse","control":"MouseLeft"}]}}}}}"#.as_slice(),0))?;
        cx.render.preset = preset;
        Ok(Workspace {
            context: cx.input.action("context"),
            box_key: cx.input.action("box"),
            pick: cx.input.action("pick"),
            selected: *graph.nodes.keys().next().unwrap(),
            saved: graph.clone(),
            closing: false,
            pending: false,
            rename: None,
            preview: None,
            scripted,
            preset,
            graph,
            path,
            history: vec![],
            redo: vec![],
            drag: None,
            search: None,
            status: "Drag an output to an input   /   Click an input to disconnect".into(),
            overlay: Default::default(),
            scale: 1.,
            dirty: true,
            time: 0.,
            last: 0.,
            size: match preset {
                Preset::Mobile => 96,
                Preset::Medium => 160,
                _ => 240,
            },
            scroll: 0,
            pan: Vec2::ZERO,
            zoom: 1.,
            canvas: Default::default(),
        })
    };
    if let Some((shot, file)) = capture {
        if !matches!(shot, "shader" | "shader-library" | "shader-nodes") {
            return Err("Use --screenshot shader PNG".into());
        }
        let mut host = Headless::new(
            HeadlessConfig {
                size: [1440, 900],
                gpu: Gpu::Any,
                ..Default::default()
            },
            init,
        )?;
        match shot {
            "shader-library" => host.game().library(None, None),
            "shader-nodes" => {
                host.game().canvas.tiles.extend([3, 5, 6]);
            }
            _ => (),
        }
        host.step(4);
        host.wait_gpu()?;
        let mut samples = Vec::new();
        let initial_memory = host
            .game()
            .preview
            .as_ref()
            .map_or(0, |preview| preview.memory);
        for i in 0..8 {
            let start = std::time::Instant::now();
            let w = host.game();
            if let Some(n) = w.graph.nodes.values_mut().find(|n| n.op == Op::Parameter) {
                n.value[0] = w
                    .saved
                    .nodes
                    .values()
                    .find(|n| n.op == Op::Parameter)
                    .unwrap()
                    .value[0]
                    + if i % 2 == 0 { 0.25 } else { 0. };
            }
            w.dirty = true;
            host.try_step()?;
            host.wait_gpu()?;
            samples.push(start.elapsed().as_secs_f64() * 1000.);
        }
        samples.sort_by(f64::total_cmp);
        let w = host.game();
        if w.preview.as_ref().is_none_or(|s| s.memory == 0) {
            return Err(format!("Preview failed: {}", w.status).into());
        }
        if w.preview.as_ref().unwrap().memory > initial_memory + 8 * 1024 * 1024 {
            return Err("Preview allocator grew more than 8 MiB during warm updates".into());
        }
        if samples[4] > 1000. {
            return Err("Preview median exceeded one second".into());
        }
        eprintln!(
            "Sphere GPU allocator bytes {}",
            w.preview.as_ref().unwrap().memory
        );
        host.wait_gpu()?;
        eprintln!(
            "Shader preview median {:.2} ms/frame, GPU allocator bytes {:?}",
            (samples[3] + samples[4]) * 0.5,
            host.gpu_memory(0).map(|m| m.allocated_bytes)
        );
        host.try_screenshot()?.save_png(file)?;
        return Ok(());
    }
    app::run(
        AppConfig {
            title: "Amper Editor | Visual shader",
            settings_key: "amper-shader",
            ..Default::default()
        },
        init,
    );
    Ok(())
}

#[derive(Clone, Copy)]
enum Drag {
    Wire(u32),
    Move(u32, Vec2),
    Channel(u32, usize, f32),
    Pan(Vec2),
    Box(Vec2, Vec2),
}
struct Workspace {
    saved: Graph,
    pending: bool,
    closing: bool,
    rename: Option<String>,
    preview: Option<sphere::Preview>,
    scripted: bool,
    preset: Preset,
    graph: Graph,
    path: PathBuf,
    pick: ActionId,
    selected: u32,
    history: Vec<Graph>,
    redo: Vec<Graph>,
    drag: Option<Drag>,
    search: Option<String>,
    status: String,
    overlay: DevOverlay,
    scale: f32,
    dirty: bool,
    time: f32,
    last: f32,
    size: u32,
    scroll: usize,
    pan: Vec2,
    zoom: f32,
    canvas: canvas::Canvas,
    context: ActionId,
    box_key: ActionId,
}
impl Workspace {
    fn visible(&self, a: Vec2, n: &Node) -> bool {
        a.y + height(n) * self.zoom > 112.
            && a.y < 850.
            && a.x + W * self.zoom > 0.
            && a.x < SIDE
            && (self.search.is_none() || a.x > 585.)
    }

    fn edit(&mut self) {
        if self.history.len() == 64 {
            self.history.remove(0);
        }
        self.closing = false;
        self.history.push(self.graph.clone());
        self.redo.clear();
        self.status = "Modified".into();
    }
    fn undo(&mut self, redo: bool) {
        self.canvas.hue = None;
        self.canvas.group.clear();
        self.canvas
            .tiles
            .retain(|id| self.graph.nodes.contains_key(id));
        self.drag = None;
        let (from, to) = if redo {
            (&mut self.redo, &mut self.history)
        } else {
            (&mut self.history, &mut self.redo)
        };
        if let Some(g) = from.pop() {
            to.push(std::mem::replace(&mut self.graph, g));
            self.canvas.tiles.retain(|id| {
                self.graph
                    .nodes
                    .get(id)
                    .is_some_and(|n| library::signal(n.op))
            });
            self.dirty = true;
            self.closing = false;
            if !self.graph.nodes.contains_key(&self.selected) {
                self.selected = *self.graph.nodes.keys().next().unwrap();
            }
            self.status = "Modified".into();
        }
    }
    fn save(&mut self) -> Result<(), Error> {
        self.graph.validate_shaders(self.preset)?;
        sphere::material(&self.graph, &self.path)?;
        if self.path.try_exists()?
            && serde_json::from_slice::<Graph>(&std::fs::read(&self.path)?)? != self.saved
        {
            return Err("File changed on disk. Move that file aside before saving.".into());
        }
        let mut tmp =
            tempfile::NamedTempFile::new_in(self.path.parent().unwrap_or(Path::new(".")))?;
        std::io::Write::write_all(&mut tmp, self.graph.json()?.as_bytes())?;
        tmp.persist(&self.path)?;
        self.saved = self.graph.clone();
        self.closing = false;
        Ok(())
    }
    fn add(&mut self, op: Op) {
        if self.graph.nodes.len() >= 256 {
            self.status = "Node limit reached".into();
            return;
        }
        let id = (1..=257)
            .find(|i| !self.graph.nodes.contains_key(i))
            .unwrap();
        let mut node = Node::new(op, [0; 2]);
        if op == Op::VectorParameter {
            node.value = [0.; 3];
        }
        let size = Vec2::new(W + 24., height(&node) + 12.);
        let point = (0..5)
            .rev()
            .flat_map(|j| {
                (0..5).map(move |i| Vec2::new(28. + 215. * i as f32, 119. + 144. * j as f32))
            })
            .find(|&p| {
                p.y + height(&node) < 850.
                    && self.graph.nodes.values().all(|n| {
                        let a = self.screen(pos(n));
                        a.x >= p.x + size.x
                            || a.x + W + 24. <= p.x
                            || a.y >= p.y + size.y
                            || a.y + height(n) + 12. <= p.y
                    })
            })
            .unwrap_or(Vec2::new(540., 580.));
        node.position = self
            .canvas
            .spawn
            .take()
            .unwrap_or_else(|| self.world(point))
            .round()
            .as_ivec2()
            .to_array();
        if let Some(src) = self.canvas.source.take()
            && !node.inputs.is_empty()
        {
            let index = self.canvas.socket % node.inputs.len();
            node.inputs[index] = Some(src);
        }
        if matches!(op, Op::Comment | Op::Frame) {
            node.name = format!("{op:?}")
        }
        if op.is_parameter() || matches!(op, Op::Varying | Op::FragmentVarying) {
            node.name = format!("{op:?} {id}");
            while self.graph.nodes.values().any(|n| n.name == node.name) {
                node.name.push('+')
            }
        }
        let point = self.screen(pos(&node));
        let upper = Vec2::new(SIDE - W * self.zoom - 18., 846. - height(&node) * self.zoom);
        node.position = self
            .world(point.clamp(Vec2::new(16., 116.), upper))
            .round()
            .as_ivec2()
            .to_array();
        if self.canvas.snap {
            node.position = node
                .position
                .map(|v| ((v as f32 / 16.).round() * 16.) as i32);
        }
        let mut candidate = self.graph.clone();
        candidate.nodes.insert(id, node);
        if let Err(e) = candidate.wgsl() {
            self.status = e;
            self.search = None;
            return;
        }
        self.edit();
        self.graph = candidate;
        self.select(id);
        self.dirty = true;
        self.search = None;
    }
    fn remove(&mut self) {
        let ids: Vec<_> = self
            .graph
            .nodes
            .iter()
            .filter(|(id, n)| {
                self.active(**id)
                    && n.op != Op::Pbr
                    && (self.graph.nodes[&self.selected].op != Op::Frame || self.selected == **id)
            })
            .map(|(&id, _)| id)
            .collect();
        if ids.is_empty() {
            return;
        }
        self.edit();
        self.drag = None;
        for id in &ids {
            self.graph.nodes.remove(id);
            self.canvas.tiles.remove(id);
        }
        self.select(*self.graph.nodes.keys().next().unwrap());
        for n in self.graph.nodes.values_mut() {
            for input in &mut n.inputs {
                if input.is_some_and(|id| ids.contains(&id)) {
                    *input = None
                }
            }
        }
        self.dirty = true;
    }
    fn options(&self) -> Vec<Op> {
        let q = self
            .search
            .as_deref()
            .unwrap_or_default()
            .to_lowercase()
            .replace(' ', "");
        let mut list: Vec<_> = Op::ALL
            .iter()
            .copied()
            .filter(|op| {
                *op != Op::Pbr
                    && (!op.is_output() || !self.graph.nodes.values().any(|n| n.op == *op))
                    && self.permitted(*op)
                    && format!("{op:?} {} {}", library::info(*op).0, library::info(*op).1)
                        .to_lowercase()
                        .replace(' ', "")
                        .contains(&q)
            })
            .collect();
        list.sort_by_key(|op| library::info(*op).0);
        list
    }
    fn connect(&mut self, id: u32, i: usize, source: Option<u32>) {
        if self.graph.nodes[&id].inputs[i] == source {
            return;
        }
        let mut candidate = self.graph.clone();
        candidate.nodes.get_mut(&id).unwrap().inputs[i] = source;
        if let Err(e) = candidate.wgsl() {
            self.status = e;
            return;
        }
        self.edit();
        self.graph = candidate;
        self.dirty = true;
    }
    fn parameters(&self) -> Vec<u32> {
        self.graph
            .nodes
            .iter()
            .filter(|(id, n)| n.op.is_parameter() || (n.op == Op::Color && **id == self.selected))
            .map(|(&id, _)| id)
            .collect()
    }
    fn press(&mut self, p: Vec2) {
        self.rename = None;
        self.closing = false;
        if self.search.is_some() {
            self.choose(p);
            return;
        }
        if p.y < 64. {
            match p.x as i32 {
                254..=410 => self.library(None, None),
                434..=520 => self.undo(false),
                535..=620 => self.undo(true),
                640..=760 => self.remove(),
                965..=1090 => {
                    self.status = self
                        .save()
                        .map_or_else(|e| e.to_string(), |_| "Saved".into())
                }
                _ => self.search = None,
            }
            return;
        }
        if p.x >= SIDE {
            self.inspect_press(p);
            return;
        }
        if p.y < 112. {
            match p.x as i32 {
                0..=49 => self.magnify(Vec2::new(550., 450.), 0.8),
                50..=112 => self.magnify(Vec2::new(550., 450.), 1. / self.zoom),
                113..=161 => self.magnify(Vec2::new(550., 450.), 1.25),
                162..=250 => self.fit(false),
                251..=385 => self.fit(true),
                386..=473 => self.canvas.snap = !self.canvas.snap,
                570..=1109 => self.stage_focus(((p.x - 570.) / 105.) as usize),
                474..=560 => self.canvas.grid_hidden = !self.canvas.grid_hidden,
                _ => (),
            }
            return;
        }
        if inside(p, Vec2::new(915., 732.), 170., 110.) {
            let (off, k) = self.map_transform();
            self.pan = Vec2::new(550., 450.) - (p - off) / k * self.zoom;
            return;
        }
        let q = self.world(p);
        for (&id, n) in self.graph.nodes.iter().rev() {
            if !self.visible(self.screen(pos(n)), n) {
                continue;
            }
            let d = q - pos(n);
            if self.zoom >= 0.4
                && library::signal(n.op)
                && inside(d, Vec2::new(W - 50., 6.), 31., 32.)
            {
                if !self.canvas.tiles.remove(&id) {
                    self.canvas.tiles.insert(id);
                }
                self.dirty = true;
                return;
            }
            if self.zoom >= 0.4 && library::signal(n.op) && near(d, output()) {
                self.drag = Some(Drag::Wire(id));
                return;
            }
            for i in 0..n.inputs.len() {
                if self.zoom >= 0.4 && near(d, port(i)) {
                    self.connect(id, i, None);
                    return;
                }
            }
            if inside(d, Vec2::ZERO, W, height(n)) {
                if n.op == Op::Frame {
                    let origin = pos(n);
                    self.select(id);
                    self.canvas.hue = None;
                    self.canvas.group = self
                        .graph
                        .nodes
                        .iter()
                        .filter(|(_, node)| inside(pos(node), origin, 500., 310.))
                        .map(|(&key, _)| key)
                        .collect();
                } else if !self.active(id) {
                    self.select(id)
                } else {
                    self.selected = id;
                    self.canvas.hue = None;
                }
                self.pending = true;
                self.drag = Some(Drag::Move(id, d));
                return;
            }
        }
        self.canvas.empty = true;
        self.canvas.group.clear();
        self.drag = Some(Drag::Pan(p - self.pan));
    }
    fn motion(&mut self, p: Vec2, held: bool) {
        match self.drag {
            Some(Drag::Wire(src)) if !held => {
                for (&id, n) in self.graph.nodes.iter().rev() {
                    if !self.visible(self.screen(pos(n)), n) {
                        continue;
                    }
                    for i in 0..n.inputs.len() {
                        if near(self.world(p), pos(n) + port(i)) {
                            self.connect(id, i, Some(src));
                            self.drag = None;
                            return;
                        }
                    }
                }
                if p.x < SIDE && p.y > 112. {
                    self.library(Some(p), Some(src));
                }
            }
            Some(Drag::Box(start, _)) => {
                self.drag = Some(Drag::Box(start, p));
                self.canvas.hue = None;
                self.canvas.group = self
                    .graph
                    .nodes
                    .iter()
                    .filter(|(_, n)| {
                        let a = self.screen(pos(n));
                        a.cmple(start.max(p)).all()
                            && (a + Vec2::new(W, height(n)) * self.zoom)
                                .cmpge(start.min(p))
                                .all()
                    })
                    .map(|(&id, _)| id)
                    .collect();
                self.canvas.empty = self.canvas.group.is_empty();
                if let Some(id) = self.canvas.group.first() {
                    self.selected = *id
                }
            }
            Some(Drag::Move(id, d)) => {
                let step = if self.canvas.snap { 16. } else { 1. };
                let next = (((self.world(p) - d) / step).round() * step)
                    .as_ivec2()
                    .to_array();
                if self.pending && self.graph.nodes[&id].position != next {
                    self.edit();
                    self.pending = false
                }
                let old = self.graph.nodes[&id].position;
                for (&other, n) in &mut self.graph.nodes {
                    if other == id || self.canvas.group.contains(&other) {
                        for i in 0..2 {
                            n.position[i] =
                                n.position[i].saturating_add(next[i].saturating_sub(old[i]))
                        }
                    }
                }
            }
            Some(Drag::Pan(q)) => self.pan = p - q,
            Some(Drag::Channel(id, i, x)) => {
                self.pick_color(id, i, x, p);
            }
            _ => {}
        }
        if !held {
            self.drag = None
        }
    }
}

impl Game for Workspace {
    fn allow_close(&mut self) -> bool {
        if self.graph == self.saved || self.closing {
            return true;
        }
        self.closing = true;
        self.status = "Unsaved edits. Press S to save or close again to discard.".into();
        false
    }
    fn simulate(&mut self, _: &mut SimCx<'_>) {}
    fn dev_key(&mut self, key: &KeyStroke) -> bool {
        if !key.pressed {
            return false;
        }
        if key.repeat && self.search.is_none() && self.rename.is_none() {
            return true;
        }
        if let Some(text) = &mut self.rename {
            match key.physical {
                PhysicalKey::Code(Escape) => self.rename = None,
                PhysicalKey::Code(Backspace) => {
                    text.pop();
                }
                PhysicalKey::Code(Enter) => {
                    let name = text.trim().to_owned();
                    let mut next = self.graph.clone();
                    let node = next.nodes.get_mut(&self.selected).unwrap();
                    if self.canvas.numeric {
                        match library::parse_value(&name) {
                            Some(v) => {
                                node.value = v;
                                self.canvas.hue = None;
                            }
                            None => {
                                self.status =
                                    "Enter a number, three comma-separated channels or #RRGGBB"
                                        .into();
                                self.rename = None;
                                return true;
                            }
                        }
                    } else {
                        node.name = name;
                    }
                    match next.wgsl() {
                        Err(e) => self.status = e,
                        Ok(_) => {
                            self.rename = None;
                            if next != self.graph {
                                self.edit();
                                self.graph = next;
                                self.dirty = true;
                            }
                        }
                    }
                }
                _ => {
                    if let Some(s) = &key.text
                        && text.len() < 128
                    {
                        text.push_str(s)
                    }
                }
            }
            return true;
        }
        if self.search.is_some() {
            match key.physical {
                PhysicalKey::Code(Tab) if self.canvas.source.is_some() => {
                    self.canvas.socket = self.canvas.socket.wrapping_add(1);
                }
                PhysicalKey::Code(ArrowDown) => self.move_choice(1),
                PhysicalKey::Code(ArrowUp) => self.move_choice(-1),
                PhysicalKey::Code(Escape) => self.search = None,
                PhysicalKey::Code(Enter) => self.choose_index(self.canvas.choice),
                PhysicalKey::Code(Backspace) => {
                    self.canvas.choice = 0;
                    self.search.as_mut().unwrap().pop();
                }
                _ => {
                    if let Some(s) = &key.text {
                        let q = self.search.as_mut().unwrap();
                        if q.len() < 40 {
                            self.canvas.choice = 0;
                            q.push_str(s)
                        }
                    }
                }
            }
        } else {
            match key.physical {
                PhysicalKey::Code(F3) => {
                    let n = &self.graph.nodes[&self.selected];
                    if n.op.is_parameter() || n.op == Op::Color {
                        self.canvas.numeric = true;
                        self.rename = Some(String::new());
                    }
                }
                PhysicalKey::Code(F2) => {
                    self.canvas.numeric = false;
                    if let Some(n) = self.graph.nodes.get(&self.selected)
                        && (n.op.is_parameter()
                            || matches!(
                                n.op,
                                Op::Texture
                                    | Op::Comment
                                    | Op::Frame
                                    | Op::Varying
                                    | Op::FragmentVarying
                            ))
                    {
                        self.rename = Some(n.name.clone())
                    }
                }
                PhysicalKey::Code(Home) => self.fit(false),
                PhysicalKey::Code(KeyF) => self.fit(true),
                PhysicalKey::Code(KeyC) => self.copy_nodes(),
                PhysicalKey::Code(KeyV) => self.paste(),
                PhysicalKey::Code(KeyD) => {
                    self.copy_nodes();
                    self.paste()
                }
                PhysicalKey::Code(Escape) => self.drag = None,
                PhysicalKey::Code(KeyA | Space) => self.library(None, None),
                PhysicalKey::Code(KeyZ) => self.undo(false),
                PhysicalKey::Code(KeyY) => self.undo(true),
                PhysicalKey::Code(Delete) => self.remove(),
                PhysicalKey::Code(KeyS) => {
                    self.status = self
                        .save()
                        .map_or_else(|e| e.to_string(), |_| "Saved".into())
                }
                _ => return false,
            }
        }
        true
    }
    fn present(&mut self, cx: &mut PresentCx<'_>) {
        let [w, h] = cx.size.map(|v| v as f32);
        self.scale = (w / 1440.).min(h / 900.).max(0.1);
        let p = cx.input.cursor_pixels().unwrap_or(Vec2::splat(-1000.)) / self.scale;
        let input = cx.input.state().get(self.pick);
        let box_input = cx.input.state().get(self.box_key);
        if cx.input.state().get(self.context).edges.pressed > 0 && p.x < SIDE {
            self.library(Some(p), None);
        }
        if box_input.edges.pressed > 0
            && self.search.is_none()
            && self.rename.is_none()
            && p.x < SIDE
        {
            self.drag = Some(Drag::Box(p, p))
        }
        if input.edges.pressed > 0 {
            self.press(p)
        }
        let wheel = cx.input.wheel_pixels();
        if self.search.is_some() && wheel != 0. {
            self.move_choice(if wheel > 0. { -1 } else { 1 })
        }
        if self.search.is_none() && p.x < SIDE && wheel != 0. {
            self.magnify(p, if wheel > 0. { 1.125 } else { 1. / 1.125 })
        }
        if p.x >= SIDE {
            let wheel = cx.input.wheel_pixels();
            if wheel != 0. {
                self.scroll = self
                    .scroll
                    .saturating_add_signed(if wheel < 0. { 1 } else { -1 })
            }
        }
        self.scroll = self.scroll.min(self.parameters().len().saturating_sub(3));
        if p.x >= 0. {
            self.motion(p, input.held || box_input.held)
        } else if !input.held {
            self.drag = None
        }
        self.time += cx.time.real_dt;
        if self.time >= self.canvas.next_check {
            self.canvas.next_check = self.time + 1.;
            let stamps: Vec<_> = self
                .graph
                .nodes
                .values()
                .filter(|n| n.op == Op::Texture && !n.name.is_empty())
                .map(|n| {
                    self.path
                        .parent()
                        .unwrap_or(Path::new("."))
                        .join(&n.name)
                        .metadata()
                        .ok()
                        .and_then(|m| m.modified().ok())
                })
                .collect();
            if stamps != self.canvas.stamps {
                self.canvas.stamps = stamps;
                self.preview = None;
                self.dirty = true;
            }
        }
        self.overlay = self.draw(p);
    }
    fn ui(&mut self, cx: &mut UiCx<'_>) {
        self.picker_image(cx);
        let tiles: Vec<_> = self.canvas.tiles.iter().copied().collect();
        let preview = self
            .preview
            .get_or_insert_with(|| sphere::Preview::new(self.path.clone(), self.size, self.preset));
        if !preview.busy
            && (self.dirty
                || (self.time - self.last > 0.06
                    && self.graph.nodes.values().any(|n| n.op == Op::Time)))
        {
            if preview
                .request_nodes(&self.graph, &tiles, self.time)
                .is_err()
            {
                *preview = sphere::Preview::new(self.path.clone(), self.size, self.preset);
                if let Err(e) = preview.request_nodes(&self.graph, &tiles, self.time) {
                    self.status = e;
                }
            }
            self.dirty = false;
            self.last = self.time;
        }
        if let Some(result) = preview.take(self.scripted) {
            for (id, image) in preview.take_nodes() {
                match image {
                    Ok(pixels) => {
                        let registered = cx.ui.register_image(
                            &format!("shader/node/{id}"),
                            [self.size; 2],
                            &pixels,
                        );
                        if let Err(e) = registered {
                            self.canvas.tiles.remove(&id);
                            self.status = e.to_string()
                        }
                    }
                    Err(e) => {
                        self.canvas.tiles.remove(&id);
                        self.status = e
                    }
                }
            }
            match result.and_then(|pixels| {
                cx.ui
                    .register_image("shader/sphere", [self.size; 2], &pixels)
                    .map_err(|e| e.to_string())
            }) {
                Ok(()) => {
                    if self.status.starts_with("Preview error") {
                        self.status = "Preview ready".into()
                    }
                }
                Err(e) => {
                    preview.memory = 0;
                    self.status = format!("Preview error  {e}");
                }
            }
        }
        if preview.memory == 0 {
            self.overlay
                .images
                .retain(|(_, name)| name != "shader/sphere");
            self.overlay.labels.push((
                Vec2::new(1174., 170.),
                if preview.busy {
                    "Compiling material"
                } else {
                    "Preview unavailable"
                }
                .into(),
                MUTED,
            ));
        }
        cx.ui
            .dev_overlay_scaled(std::mem::take(&mut self.overlay), self.scale)
    }
}
fn wire(lines: &mut Vec<(Vec2, Vec2, f32, Ink)>, a: Vec2, b: Vec2, ink: Ink) {
    let mut last = a;
    let offset = Vec2::X * ((b.x - a.x).abs() * 0.5).max(40.);
    for i in 1..=24 {
        let t = i as f32 / 24.;
        let u = 1. - t;
        let p = a * (u * u * u)
            + (a + offset) * (3. * u * u * t)
            + (b - offset) * (3. * t * t * u)
            + b * (t * t * t);
        lines.push((last, p, 2.5, ink));
        last = p;
    }
}
impl Workspace {
    fn draw(&self, p: Vec2) -> DevOverlay {
        let mut f = DevOverlay {
            scene_window: Some(Rect::new(Vec2::ZERO, Vec2::ZERO)),
            ..Default::default()
        };
        let mut label = |at, s: String, c| f.labels.push((at, s, c));
        let mut panel = |x, y, w, h| f.panels.push(Rect::new(Vec2::new(x, y), Vec2::new(w, h)));
        if !self.canvas.grid_hidden {
            let mut spacing = if self.canvas.snap { 16. } else { 32. } * self.zoom;
            for _ in 0..6 {
                if spacing >= 16. {
                    break;
                }
                spacing *= 2.;
            }
            for x in 1..(SIDE / spacing) as usize {
                for y in 1..(850. / spacing) as usize {
                    let a = Vec2::new(x as f32, y as f32) * spacing + self.pan % spacing;
                    if a.y > 112. {
                        f.lines.push((a, a, 2., [0.12, 0.16, 0.22, 1.]));
                    }
                }
            }
        }
        for n in self.graph.nodes.values() {
            let a = self.screen(pos(n));
            if self.search.is_some() && !self.visible(a, n) {
                continue;
            }
            for (i, src) in n.inputs.iter().enumerate() {
                if let Some(src) = src {
                    let start = &self.graph.nodes[src];
                    if self.search.is_some() && !self.visible(self.screen(pos(start)), start) {
                        continue;
                    }
                    let from = self.screen(pos(start) + output());
                    wire(&mut f.lines, from, a + port(i) * self.zoom, GREEN)
                }
            }
        }
        if let Some(Drag::Wire(id)) = self.drag {
            wire(
                &mut f.lines,
                self.screen(pos(&self.graph.nodes[&id]) + output()),
                p,
                GOLD,
            )
        }
        for (&id, n) in &self.graph.nodes {
            let a = self.screen(pos(n));
            if !self.visible(a, n) {
                continue;
            }
            let active = self.active(id);
            let z = self.zoom;
            let tint = if active {
                GOLD
            } else if n.op.is_output() {
                GREEN
            } else {
                BLUE
            };
            if n.op == Op::Frame {
                let end = (a + Vec2::new(500., 310.) * z).min(Vec2::new(SIDE - 8., 850.));
                let c = if active { GOLD } else { MUTED };
                for (p, q) in [
                    (a, Vec2::new(end.x, a.y)),
                    (a, Vec2::new(a.x, end.y)),
                    (Vec2::new(end.x, a.y), end),
                    (Vec2::new(a.x, end.y), end),
                ] {
                    f.lines.push((p, q, 2., c));
                }
            }
            panel(a.x, a.y, W * z, height(n) * z);
            f.lines.push((
                a + Vec2::new(4., 0.),
                a + Vec2::new(W * z - 4., 0.),
                if active { 5. } else { 3. },
                tint,
            ));
            if z < 0.4 {
                continue;
            }
            let title: String = if matches!(n.op, Op::Frame | Op::Comment)
                || (matches!(n.op, Op::Varying | Op::FragmentVarying) && !n.name.is_empty())
            {
                n.name.clone()
            } else if n.op == Op::Pbr {
                "PBR Output".into()
            } else {
                format!("{:?}", n.op)
            };
            f.fitted_values.push((
                a + Vec2::new(12., 10.) * z,
                format!("{title}  #{id}"),
                tint,
                (W - 62.) * z,
            ));
            if library::signal(n.op) {
                let open = self.canvas.tiles.contains(&id);
                label(
                    a + Vec2::new(W - 43., 10.) * z,
                    if open { "-" } else { "+" }.into(),
                    GREEN,
                );
                if open {
                    let side = 120. * z;
                    let below = a + Vec2::new(28., height(n) + 3.) * z;
                    let tile = if below.y + side < 850. {
                        below
                    } else {
                        Vec2::new(below.x, a.y - side - 3.)
                    };
                    f.images.push((
                        Rect::new(tile, Vec2::splat(side)),
                        format!("shader/node/{id}"),
                    ));
                }
                let q = a + output() * z;
                f.lines.push((
                    q,
                    q,
                    if near(p, q) { 25. } else { 18. },
                    library::port_color(n.op),
                ))
            }
            for (i, s) in n.op.ports().iter().take(n.inputs.len()).enumerate() {
                let q = a + port(i) * self.zoom;
                f.lines.push((
                    q,
                    q,
                    if near(p, q) { 25. } else { 18. },
                    n.inputs[i].map_or(MUTED, |src| library::port_color(self.graph.nodes[&src].op)),
                ));
                if z >= 0.78 {
                    label(q + Vec2::new(16., -12.), s.to_string(), WHITE)
                }
            }
            if n.inputs.is_empty() && z >= 0.78 {
                let s = if n.op.is_parameter() {
                    n.name.chars().take(15).collect()
                } else {
                    match n.op {
                        Op::Fresnel => "Facing".into(),
                        Op::Time => "Seconds".into(),
                        Op::Uv => "Mesh UV".into(),
                        _ => String::new(),
                    }
                };
                label(a + Vec2::new(14., 48.) * z, s, MUTED);
                if matches!(n.op, Op::Color | Op::Parameter) {
                    let [r, g, b] = n.value;
                    let q = a + Vec2::new(W * z - 24., 59. * z);
                    f.lines
                        .push((q + Vec2::X * 24., q + Vec2::X * 24., 18., [r, g, b, 1.]));
                }
            }
        }
        canvas::clip(&mut f);
        let mut label = |at, s: String, c| f.labels.push((at, s, c));
        let mut panel = |x, y, w, h| f.panels.push(Rect::new(Vec2::new(x, y), Vec2::new(w, h)));
        panel(0., 0., 1100., 62.);
        for (x, s, c) in [
            (22., "VISUAL SHADER", GREEN),
            (265., "+  Add node", WHITE),
            (445., "Undo", MUTED),
            (545., "Redo", MUTED),
            (650., "Delete", MUTED),
            (986., "Save", GREEN),
        ] {
            label(Vec2::new(x, 18.), s.into(), c)
        }
        panel(SIDE, 0., 330., 388.);
        label(Vec2::new(1136., 20.), "MATERIAL PREVIEW".into(), WHITE);
        f.images.push((
            Rect::new(Vec2::new(1148., 72.), Vec2::splat(254.)),
            "shader/sphere".into(),
        ));
        label(
            Vec2::new(1136., 350.),
            self.path
                .file_name()
                .unwrap_or_default()
                .to_string_lossy()
                .chars()
                .take(27)
                .collect(),
            MUTED,
        );
        label(Vec2::new(1136., 402.), "INSPECTOR".into(), GREEN);
        panel(0., 858., 1100., 38.);
        let status = if let Some(text) = &self.rename {
            if self.canvas.numeric {
                format!("Value   X or X,Y,Z or #RRGGBB    {text}|")
            } else {
                format!("Name / map path    {text}|")
            }
        } else if matches!(self.drag, Some(Drag::Wire(_))) {
            "Drop on an input to connect. Drop on empty space to choose a compatible node.".into()
        } else {
            self.status.clone()
        };
        f.fitted_values.push((
            Vec2::new(20., 864.),
            status.lines().next().unwrap_or_default().to_owned(),
            MUTED,
            842.,
        ));
        if self.graph != self.saved {
            label(Vec2::new(800., 18.), "Unsaved".into(), GOLD);
        }
        if let Some(n) = self.graph.nodes.get(&self.selected)
            && (n.op.is_parameter()
                || matches!(
                    n.op,
                    Op::Texture
                        | Op::Color
                        | Op::Comment
                        | Op::Frame
                        | Op::Varying
                        | Op::FragmentVarying
                ))
        {
            label(
                Vec2::new(1136., 862.),
                if n.op == Op::Texture {
                    format!("F2  Map  {}", n.name.chars().take(20).collect::<String>())
                } else {
                    if n.op == Op::Color {
                        "F3  Value"
                    } else if n.op.is_parameter() {
                        "F2  Rename    F3  Value"
                    } else {
                        "F2  Edit label"
                    }
                    .into()
                },
                MUTED,
            );
        }
        label(
            Vec2::new(900., 864.),
            format!("{} nodes", self.graph.nodes.len()),
            GREEN,
        );
        self.navigation(&mut f);
        self.inspector(&mut f);
        self.draw_library(&mut f, p);
        f
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn shader_graph_interaction() {
        let graph: Graph =
            serde_json::from_str(include_str!("../../../../examples/editor/opal.shader.json"))
                .unwrap();
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("test.shader.json");
        let scripted = false;
        let preset = Preset::Medium;
        let mut w = Workspace {
            context: ActionId(1),
            box_key: ActionId(2),
            pick: ActionId(0),
            selected: 1,
            saved: graph.clone(),
            closing: false,
            pending: false,
            rename: None,
            preview: None,
            scripted,
            preset,
            graph,
            path,
            history: vec![],
            redo: vec![],
            drag: None,
            search: None,
            status: String::new(),
            overlay: Default::default(),
            scale: 1.,
            dirty: true,
            time: 0.,
            last: 0.,
            size: 64,
            scroll: 0,
            pan: Vec2::ZERO,
            zoom: 1.,
            canvas: Default::default(),
        };
        let anchor = Vec2::new(310., 200.);
        let world = w.world(anchor);
        w.magnify(anchor, 1.25);
        assert!(w.world(anchor).distance(world) < 0.001);
        w.magnify(anchor, 0.8);
        w.drag = Some(Drag::Box(Vec2::new(30., 120.), Vec2::ZERO));
        w.motion(Vec2::new(515., 400.), false);
        assert_eq!(w.canvas.group.len(), 3);
        w.copy_nodes();
        w.paste();
        assert_eq!(w.graph.nodes[&10].inputs[..2], [Some(8), Some(9)]);
        w.undo(false);
        w.drag = Some(Drag::Wire(1));
        w.motion(Vec2::new(610., 620.), false);
        assert!(w.options().iter().all(|op| !op.ports().is_empty()));
        w.add(Op::Multiply);
        assert_eq!(w.graph.nodes[&8].inputs[0], Some(1));
        w.undo(false);
        w.select(1);
        w.drag = Some(Drag::Box(Vec2::new(740., 600.), Vec2::ZERO));
        w.motion(Vec2::new(760., 640.), false);
        w.remove();
        assert_eq!(w.graph.nodes.len(), 7);
        w.add(Op::FragmentVarying);
        w.graph.nodes.get_mut(&8).unwrap().name = "Mask:float".into();
        w.copy_nodes();
        w.paste();
        assert!(w.graph.nodes[&9].name.ends_with(":float"));
        w.undo(false);
        w.undo(false);
        w.select(1);
        w.add(Op::Frame);
        w.canvas.group.insert(2);
        w.remove();
        assert!(w.graph.nodes.contains_key(&2));
        w.undo(false);
        w.undo(false);
        w.select(1);
        let original = w.graph.payload(&[]).unwrap();
        w.press(Vec2::new(1340., 485.));
        w.motion(Vec2::new(1340., 485.), false);
        assert_ne!(w.graph.payload(&[]).unwrap(), original);
        w.undo(false);
        w.press(Vec2::new(238., 170.));
        w.motion(Vec2::new(830., 322.), false);
        assert_eq!(w.graph.nodes[&7].inputs[0], Some(1));
        w.undo(false);
        assert_eq!(w.graph.nodes[&7].inputs[0], Some(6));
        w.press(Vec2::new(100., 180.));
        w.motion(Vec2::new(100., 180.), false);
        w.undo(true);
        assert_eq!(w.graph.nodes[&7].inputs[0], Some(1));
        w.undo(false);
        w.connect(4, 0, Some(6));
        assert!(w.status.contains("cycle"));
        w.search = Some("mul".into());
        assert_eq!(w.options(), [Op::Multiply]);
        w.add(Op::Multiply);
        assert!(!w.allow_close());
        w.save().unwrap();
        assert!(w.allow_close());
        w.pan = Vec2::new(-100., 0.);
        w.press(Vec2::new(138., 170.));
        assert!(matches!(w.drag, Some(Drag::Wire(1))));
        assert_eq!(
            std::fs::read_to_string(&w.path).unwrap(),
            w.graph.json().unwrap()
        );
    }
}
