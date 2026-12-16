//! Full-window asset previews shared by the editor and headless captures.
use super::*;
use amper_client::{
    settings::QualityPreset,
    vfx::{Anchor, VfxHandle},
};
use amper_ui::{DevOverlay, SafeArea, ScreenId, Ui};
use serde_json::Value;
use std::{fs, path::PathBuf};

const MINT: [f32; 4] = [0.24, 0.9, 0.77, 1.];
const TEXT: [f32; 4] = [0.84, 0.9, 1., 1.];
const MUTED: [f32; 4] = [0.49, 0.63, 0.8, 1.];
const WARN: [f32; 4] = [1., 0.59, 0.24, 1.];

#[derive(Clone, Copy, PartialEq)]
pub(super) enum Kind {
    Vfx,
    Ui,
}

fn recipes(json: &Value) -> &[Value] {
    json.get("recipes")
        .unwrap_or(json)
        .as_array()
        .map_or(std::slice::from_ref(json), Vec::as_slice)
}

fn discover(dir: &Path, kind: Kind, paths: &mut BTreeSet<PathBuf>) {
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        let Ok(ty) = entry.file_type() else { continue };
        if ty.is_dir() && !entry.file_name().to_string_lossy().starts_with('.') {
            discover(&path, kind, paths);
        } else if ty.is_file()
            && path
                .extension()
                .is_some_and(|e| e.eq_ignore_ascii_case("json"))
            && let Ok(bytes) = fs::read(&path)
            && let Ok(json) = serde_json::from_slice::<Value>(&bytes)
            && match kind {
                Kind::Vfx => recipes(&json)
                    .first()
                    .is_some_and(|r| r["recipe"].is_string()),
                Kind::Ui => json["root"].is_object(),
            }
        {
            paths.insert(path);
        }
    }
}

pub(super) struct Preview {
    kind: Kind,
    files: Vec<PathBuf>,
    index: usize,
    recipe: usize,
    total: usize,
    source: Vec<u8>,
    pub(super) error: Option<String>,
    poll: f32,
    screen: Option<ScreenId>,
    effect: Option<(String, f32)>,
    handle: Option<VfxHandle>,
    trail: bool,
    anchor: String,
    simulation: Option<(Box<amper_client::vfx::Vfx>, VfxHandle)>,
    pub(super) enlarged: Option<usize>,
    details: usize,
    yaw: f32,
    shown_age: f32,
    preset: amper_render::Preset,
    pending_ui: bool,
    identity: Option<amper_ui::NodeInfo>,
    playback: String,
    parent_key: bool,
    empty: bool,
    age: f32,
    speed: f32,
    looping: bool,
    paused: bool,
    bounds: bool,
    process: Value,
    layer: usize,
    sample: Option<u32>,
    show_live: bool,
    generated: Option<(Vec3, Vec3)>,
    origin: Vec3,
    distance: f32,
    gpu_slots: u32,
    gpu_layer: bool,
    gpu_cost: (u64, u32, u32),
    stats: (usize, Option<(Vec3, Vec3)>),
    vp: glam::Mat4,
    quality: Option<QualityPreset>,
    scroll: usize,
    pub(super) click: Option<Vec2>,
    selected: Option<(usize, amper_ui::NodeRef)>,
    capture_ui: bool,
}

fn page(lines: Vec<String>, cols: usize, limit: usize, offset: usize) -> Vec<String> {
    let mut wrapped = Vec::new();
    for line in lines {
        for chunk in line.chars().collect::<Vec<_>>().chunks(cols.max(1)) {
            wrapped.push(chunk.iter().collect::<String>());
        }
    }
    if wrapped.len() <= limit {
        return wrapped;
    }
    let total = wrapped.len();
    let start = offset.min(total - (limit - 1));
    let mut visible = wrapped
        .into_iter()
        .skip(start)
        .take(limit - 1)
        .collect::<Vec<_>>();
    visible.push(format!(
        "PgUp/Dn  {}-{} / {total}",
        start + 1,
        start + limit - 1
    ));
    visible
}

impl Preview {
    pub(super) fn new(project: &EditorProject, kind: Kind) -> Self {
        let mut files = BTreeSet::new();
        for dir in project
            .asset_roots
            .iter()
            .chain(&project.prefab_dirs)
            .chain(&project.scene_roots)
        {
            discover(dir, kind, &mut files);
        }
        let files: Vec<_> = files.into_iter().collect();

        Self {
            kind,
            files,
            index: 0,
            recipe: 0,
            total: 1,
            source: vec![],
            error: None,
            poll: 0.,
            screen: None,
            effect: None,
            handle: None,
            trail: false,
            anchor: String::new(),
            simulation: None,
            enlarged: None,
            details: 0,
            yaw: 0.,
            shown_age: 0.,
            preset: amper_render::Preset::High,
            pending_ui: false,
            identity: None,
            playback: String::new(),
            parent_key: false,
            empty: false,
            age: 0.,
            speed: 1.,
            looping: true,
            paused: false,
            bounds: true,
            process: Value::Null,
            layer: 0,
            sample: None,
            show_live: false,
            generated: None,
            origin: Vec3::ZERO,
            distance: 7.,
            gpu_slots: 0,
            gpu_layer: false,
            gpu_cost: Default::default(),
            stats: (0, None),
            vp: glam::Mat4::IDENTITY,
            quality: None,
            scroll: 0,
            click: None,
            selected: None,
            capture_ui: false,
        }
    }

    pub(super) fn capture_age(&mut self) {
        self.capture_ui = self.kind == Kind::Ui;
        if let Some((_, life)) = self.effect {
            self.age = life * 0.35;
            self.paused = true;
        }
    }

    pub(super) fn stop(&mut self, vfx: &mut amper_client::vfx::Vfx) {
        if let Some(h) = self.handle.take() {
            vfx.stop(h);
        }
    }

    pub(super) fn key(&mut self, code: KeyCode) {
        match code {
            ArrowLeft | ArrowRight if !self.files.is_empty() => {
                let n = self.files.len();
                self.index = (self.index + if code == ArrowRight { 1 } else { n - 1 }) % n;
                self.recipe = 0;
                self.scroll = 0;
                self.effect = None;
                self.selected = None;
                self.identity = None;
                self.details = 0;
                self.pending_ui = false;
                self.screen = None;
                self.source.clear();
                self.poll = 0.;
            }
            Tab => {
                self.recipe = (self.recipe + 1) % self.total;
                self.source.clear();
                self.poll = 0.;
            }
            KeyA => self.yaw -= 0.2,
            KeyD => self.yaw += 0.2,
            Home => {
                self.yaw = 0.;
                self.distance = 7.;
            }
            PageUp => self.details = self.details.saturating_sub(1),
            PageDown => self.details = self.details.saturating_add(1),
            Backspace => self.parent_key = true,
            KeyV if self.generated.is_some() && self.sample.is_none() => {
                self.show_live = !self.show_live
            }
            KeyG if self.effect.is_some() => {
                self.bounds = true;
                self.empty = false;
                self.simulation = None;
                self.sample = if self.sample.is_some() { None } else { Some(0) };
                self.show_live = false;
                self.generated = None;
            }
            KeyI => {
                self.details = 0;
                self.layer =
                    (self.layer + 1) % self.process.as_array().map_or(1, |a| a.len().max(1));
            }
            KeyR => {
                self.simulation = None;
                if self.sample.take().is_some() {
                    self.generated = None;
                }
                self.age = 0.;
                self.paused = false;
                self.poll = 0.;
            }
            Space => self.paused = !self.paused,
            KeyL => self.looping = !self.looping,
            KeyB => self.bounds = !self.bounds,
            Minus => self.speed = (self.speed / 2.).max(0.125),
            Equal => self.speed = (self.speed * 2.).min(4.),
            ArrowUp => {
                self.distance = (self.distance / 1.25).max(0.5);
                self.scroll = self.scroll.saturating_sub(1);
            }
            ArrowDown => {
                self.distance = (self.distance * 1.25).min(250.);
                self.scroll += 1;
            }
            Digit1 => self.quality = Some(QualityPreset::Low),
            Digit2 => self.quality = Some(QualityPreset::Medium),
            Digit3 => self.quality = Some(QualityPreset::High),
            _ => {}
        }
    }

    fn reload(&mut self, vfx: &mut amper_client::vfx::Vfx) -> Result<(), Error> {
        let file = self
            .files
            .get(self.index)
            .ok_or("No matching JSON assets in project roots")?;
        let bytes = fs::read(file)?;
        if bytes.is_empty() {
            return Err("File is empty".into());
        }
        if self.source == bytes && self.error.is_none() {
            return Ok(());
        }
        if self.kind == Kind::Vfx {
            let json: Value = serde_json::from_slice(&bytes)?;
            let list = recipes(&json);
            let entry = list
                .get(self.recipe)
                .or_else(|| list.first())
                .ok_or("Empty recipe list")?;
            let name = entry["recipe"].as_str().ok_or("Missing recipe name")?;
            let life = entry["life"].as_f64().ok_or("Missing life")? as f32;
            vfx.load_recipes(&DataPath::from_bytes(file, bytes.clone(), 0))?;
            self.stop(vfx);
            self.details = 0;
            self.empty = false;
            self.simulation = None;
            self.anchor = entry["anchor"].as_str().unwrap_or("point").to_owned();
            self.playback = format!(
                "Loop {}   Bound {}",
                entry["loop"].as_bool().unwrap_or(false),
                entry["state_bound"].as_bool().unwrap_or(false)
            );
            self.process = entry["layers"].clone();
            self.layer = 0;
            self.sample = None;
            self.generated = None;
            self.trail = entry["layers"]
                .as_array()
                .is_some_and(|layers| layers.iter().any(|layer| layer.get("trail").is_some()));
            self.total = list.len();
            if self.recipe >= self.total {
                self.recipe = 0;
            }
            self.effect = Some((name.into(), life));
            self.age = 0.;
        } else {
            self.pending_ui = true;
        }
        self.source = bytes;
        Ok(())
    }

    pub(super) fn present(&mut self, cx: &mut PresentCx<'_>) {
        self.poll -= cx.time.real_dt;
        if self.poll <= 0. {
            self.poll = 0.25;
            self.error = self.reload(cx.vfx).err().map(|e| e.to_string());
        }
        let view = rh::view::look_at_mat4(
            Vec3::new(self.yaw.sin(), 0.65, self.yaw.cos()).normalize() * self.distance,
            Vec3::ZERO,
            Vec3::Y,
        );
        let proj =
            rh::proj::directx::perspective(0.8, cx.size[0] as f32 / cx.size[1] as f32, 0.02, 5000.);
        cx.camera.set_matrices(view, proj);
        let vp = proj * view;
        if vp != self.vp && self.sample != Some(0) {
            self.sample = None;
            self.simulation = None;
            self.generated = None;
            self.empty = false;
        }
        self.vp = vp;
        let Some((name, life)) = &self.effect else {
            self.stop(cx.vfx);
            return;
        };
        let Some(id) = cx.vfx.recipe(name) else {
            return;
        };
        let life = *life;
        let preset = self.preset;
        if let Some(step) = self.sample {
            if step == 0 {
                let mut sim = Box::new(amper_client::vfx::Vfx::with_capacity(1));
                sim.preview_device_from(cx.vfx);
                let path = DataPath::from_bytes(&self.files[self.index], self.source.clone(), 0);
                if let Err(e) = sim.load_recipes(&path) {
                    self.error = Some(e.to_string());
                    self.sample = None;
                    return;
                }
                if let Some(recipe) = sim.recipe(name) {
                    let h = sim.spawn(recipe, self.placement(0.).0, &Default::default());
                    self.simulation = Some((sim, h));
                }
            }
            let (anchor, _) = self.placement((step as f32 / 96.).min(0.99999));
            if let Some((sim, h)) = &mut self.simulation {
                sim.preview_at(*h, life * (step as f32 / 96.).min(0.99999), anchor);
                if let Some((lo, hi)) = sim.preview_frame(*h, self.vp, preset).1 {
                    self.generated = Some(
                        self.generated
                            .map_or((lo, hi), |(a, b)| (a.min(lo), b.max(hi))),
                    );
                }
            }
            self.sample = (step < 96).then_some(step + 1);
            if self.sample.is_none() {
                self.simulation = None;
                self.empty = self.generated.is_none();
            }
        }
        if self.age >= life && self.looping {
            self.age %= life;
            self.stop(cx.vfx);
        }
        if self.age == 0. || self.age >= life {
            self.stop(cx.vfx);
        }
        if self.age >= life {
            self.age = life;
            self.shown_age = life;
            self.gpu_slots = 0;
            self.gpu_layer = false;
            self.gpu_cost = Default::default();
            self.stats = (0, None);
            return;
        }
        self.shown_age = self.age;
        let (at, origin) = self.placement(self.age / life);
        self.origin = origin;
        let h = *self
            .handle
            .get_or_insert_with(|| cx.vfx.spawn(id, at, &Default::default()));
        cx.vfx.preview_at(h, self.age, at);
        self.stats = cx.vfx.preview_frame(h, self.vp, preset);
        self.gpu_slots = cx.vfx.gpu_particle_slots();
        self.gpu_layer = cx.vfx.preview_gpu_layer(self.layer);
        let (pad, hits) = cx.vfx.gpu_particle_overhead();
        self.gpu_cost = (cx.vfx.gpu_particle_drops(), pad, hits);
        if !self.paused {
            self.age += cx.time.real_dt * self.speed;
        }
    }

    fn placement(&self, t: f32) -> (Anchor, Vec3) {
        let p = if self.trail {
            Vec3::new(4. * t - 2., (t * std::f32::consts::PI).sin(), 0.)
        } else {
            Vec3::ZERO
        };
        match self.anchor.as_str() {
            "segment" | "beam" => (
                Anchor::Segment {
                    from: p,
                    to: p + Vec3::X * 2.,
                },
                p,
            ),
            "ground" => (Anchor::Ground(Vec2::new(p.x, p.z)), p.with_y(0.)),
            "area" => (
                Anchor::Area {
                    center: p,
                    radius: 1.,
                },
                p,
            ),
            "velocity" => (
                Anchor::Velocity {
                    pos: p,
                    vel: Vec3::X,
                },
                p,
            ),
            _ => (Anchor::Point(p), p),
        }
    }

    fn load_ui(&self, ui: &mut Ui) -> Result<ScreenId, Error> {
        let file = &self.files[self.index];
        let json: Value = serde_json::from_slice(&self.source)?;
        if json.get("screen").is_some() {
            return ui.load_screen(&DataPath::new(file));
        }
        ui.screen_assets()
            .load_fragment("preview", &DataPath::new(file))?;
        ui.load_screen(&DataPath::from_bytes(
            file,
            br#"{"screen":"preview","layer":"hud","root":{"fragment":"preview"}}"#.as_slice(),
            0,
        ))
    }

    pub(super) fn draw(&mut self, cx: &mut UiCx<'_>) {
        if let Some(preset) = self.quality.take() {
            cx.settings.display.set_preset(preset);
            self.generated = None;
            self.sample = None;
            self.simulation = None;
            self.empty = false;
        }
        let display = &cx.settings.display;
        use amper_render::Preset;
        self.preset = if display.preset == QualityPreset::Mobile {
            Preset::Mobile
        } else if display.quality.hdr && display.quality.msaa == 4 {
            Preset::High
        } else {
            Preset::Medium
        };
        let [w, h] = cx.ui.viewport().map(|v| v as f32);
        let mut frame = DevOverlay::default();
        let f = &mut frame;
        f.panels
            .push(Rect::new(Vec2::splat(18.), Vec2::new(w - 36., 82.)));
        let title = if self.kind == Kind::Ui {
            "UI PREFAB"
        } else {
            "VFX"
        };
        let file = self
            .files
            .get(self.index)
            .and_then(|p| p.file_name())
            .unwrap_or_default()
            .to_string_lossy();
        f.labels.push((
            Vec2::new(36., 30.),
            format!(
                "{title}    /    {file}     {} of {}",
                (self.index + 1).min(self.files.len()),
                self.files.len()
            ),
            MINT,
        ));
        if self.error.is_none() {
            f.labels.push((
                Vec2::new(36., 61.),
                if self.kind == Kind::Ui {
                    "Left/Right File    B Guides    Backspace Parent    Esc Scene"
                } else {
                    "Left/Right File    A/D Orbit   Home Reset   Esc Scene"
                }
                .into(),
                MUTED,
            ));
        }
        f.labels.push((
            Vec2::new(w - 203., 31.),
            format!("1/2/3   {:?}", cx.settings.display.preset),
            TEXT,
        ));
        if self.kind == Kind::Ui {
            if self.pending_ui && self.error.is_none() && !self.source.is_empty() {
                self.pending_ui = false;
                match self.load_ui(cx.ui) {
                    Ok(id) => {
                        self.screen = Some(id);
                    }
                    Err(e) => self.error = Some(e.to_string()),
                }
            }
            if let Some(id) = self.screen {
                self.devices(cx.ui, id, f, w, h);
            }
        } else if let Some((name, life)) = &self.effect {
            f.panels.push(Rect::new(
                Vec2::new(18., h - 130.),
                Vec2::new(w - 36., 112.),
            ));
            let state = if self.sample.is_some() {
                "Sampling"
            } else if self.paused {
                "Paused"
            } else if self.shown_age >= *life {
                "Ended"
            } else {
                "Playing"
            };
            let looping = if self.looping { "Loop" } else { "One shot" };
            let backend = if self.gpu_slots > 0 && self.stats.0 > 0 {
                format!("{} GPU slots + {} CPU", self.gpu_slots, self.stats.0)
            } else if self.gpu_slots > 0 {
                format!("{} GPU slots", self.gpu_slots)
            } else {
                format!("{} CPU particles", self.stats.0)
            };
            let status = format!(
                "{name}     {:.2} / {life:.2} s      {}x      {state}      {looping}      {backend}",
                self.shown_age, self.speed
            );
            let status = if w < 1120. {
                format!(
                    "{}   {:.2}/{life:.2}s  {state}   {looping}  {backend}",
                    name.chars().take(15).collect::<String>(),
                    self.shown_age,
                )
            } else {
                status
            };
            f.labels.push((Vec2::new(38., h - 116.), status, TEXT));
            let controls = if w < 1120. {
                "Space Pause  R Reset  L Loop  G Bounds  B Guides  V Live  Tab Next"
            } else {
                "Space Pause   R Restart   L Loop   +/- Speed   B Guides   G Generate bounds   V Live / lifetime   Up/Down Zoom   Tab Recipe"
            };
            f.labels
                .push((Vec2::new(38., h - 82.), controls.into(), MUTED));
            self.guides(f, w, h);
        }
        if let Some(error) = &self.error {
            f.labels.push((
                Vec2::new(36., 61.),
                error.chars().take(((w - 80.) / 10.) as usize).collect(),
                WARN,
            ));
        }
        cx.ui.dev_overlay(frame);
    }

    fn guides(&self, f: &mut DevOverlay, w: f32, h: f32) {
        let Some(layers) = self.process.as_array() else {
            return;
        };
        let Some((kind, data)) = layers
            .get(self.layer)
            .and_then(Value::as_object)
            .and_then(|o| o.iter().next())
        else {
            return;
        };
        let mut rows = vec![format!(
            "Process / {kind}  {}/{}   I Next",
            self.layer + 1,
            layers.len()
        )];
        let mut fields = data.clone();
        if matches!(kind.as_str(), "burst" | "emitter") {
            let volume = kind == "emitter" && data["volume"].is_array();
            let count = if volume {
                64
            } else if kind == "burst" {
                1
            } else {
                6
            };
            let cap = if volume { 1024 } else { 64 };
            let fixed = data["count"].as_u64().unwrap_or(count);
            let lo = data["count"]
                .get(0)
                .and_then(Value::as_u64)
                .unwrap_or(fixed);
            let hi = data["count"]
                .get(1)
                .and_then(Value::as_u64)
                .unwrap_or(fixed);
            if let Some(gpu) = fields.as_object_mut().and_then(|o| o.remove("gpu"))
                && let Some(params) = gpu.as_object()
            {
                rows.push(if self.gpu_layer {
                    "GPU compute".into()
                } else {
                    "CPU fallback".into()
                });
                let (drops, pad, hits) = self.gpu_cost;
                if drops > 0 {
                    rows.push(format!("Frame drops   {drops}"));
                }
                if pad > 0 {
                    rows.push(format!("Frame padding   {pad}"));
                }
                if hits > 0 {
                    rows.push(format!("Frame collisions   {hits}"));
                }
                for (key, value) in params {
                    match key.as_str() {
                        "colors" => rows.push(format!(
                            "gradient   {} keys",
                            value.as_array().map_or(0, Vec::len)
                        )),
                        "death" => {
                            rows.push(format!("death   {} × {}s", value["count"], value["life"]))
                        }
                        "emission" if value["mesh"].is_array() => {
                            let n = value["mesh"].as_array().unwrap().len();
                            rows.push(format!("mesh   {n} triangles"));
                            if n > 128 {
                                rows.push("Guide   first 128".into());
                            }
                        }
                        "emission" if value.is_object() => {
                            if let Some((name, param)) =
                                value.as_object().and_then(|o| o.iter().next())
                            {
                                rows.push(format!("{name}   {param}"));
                            }
                        }
                        _ => rows.push(format!("{key}    {value}")),
                    }
                }
            }
            if hi > cap && !self.gpu_layer {
                rows.push(format!("Runtime count cap   {cap}"));
            }
            let mixed = !volume && lo <= 1 && hi > 1 && data["speed"].is_null();
            if mixed {
                rows.push("Speed 0 for count 0 or 1".into());
                rows.push("Speed [0.35,1.8] otherwise".into());
            }
            if volume {
                if fields["velocity"].is_null() {
                    fields["velocity"] = serde_json::json!([0, 0, 0]);
                }
                if fields["sway"].is_null() {
                    fields["sway"] = serde_json::json!([0, 0]);
                }
            } else if fields["life"].is_null()
                && let Some((_, life)) = self.effect
            {
                rows.push(format!("life    [{life},{life}]"));
            }
            let multi = lo > 1;
            for (key, value) in [
                ("count", serde_json::json!(count)),
                (
                    "speed",
                    serde_json::json!(if volume {
                        [1., 1.]
                    } else if multi {
                        [0.35, 1.8]
                    } else {
                        [0., 0.]
                    }),
                ),
                ("cone", serde_json::json!(360)),
                ("drag", serde_json::json!(0)),
                (
                    "gravity",
                    serde_json::json!(if data["motion"] == "drip" { -7 } else { 0 }),
                ),
            ] {
                if !(mixed && key == "speed")
                    && fields[key].is_null()
                    && (!volume || matches!(key, "count" | "speed"))
                {
                    fields[key] = value;
                }
            }
        }
        if let Some(fields) = fields.as_object() {
            for (key, value) in fields {
                rows.push(format!("{key}    {value}"));
            }
        }
        rows.push(format!(
            "Anchor   {}{}",
            self.anchor,
            if self.trail {
                "  (proxy trail)"
            } else if matches!(
                self.anchor.as_str(),
                "socket" | "rig" | "rig_body" | "above_rig"
            ) {
                " (point proxy)"
            } else {
                ""
            }
        ));
        rows.push(self.playback.clone());
        let rows = page(
            rows,
            ((w * 0.34).clamp(192., 344.) / 10. - 3.) as usize,
            ((h - 310.) / 24.).max(3.) as usize,
            self.details,
        );
        f.panels.push(Rect::new(
            Vec2::new(18., 116.),
            Vec2::new((w * 0.34).clamp(192., 344.), 48. + 24. * rows.len() as f32),
        ));
        for (i, row) in rows.iter().enumerate() {
            f.labels.push((
                Vec2::new(36., 130. + 24. * i as f32),
                row.clone(),
                if i == 0 { MINT } else { TEXT },
            ));
        }
        if !self.bounds {
            return;
        }
        let first_line = f.lines.len();
        let screen = |q: glam::Vec4| {
            (q.truncate().truncate() / q.w * Vec2::new(1., -1.) + Vec2::ONE) * Vec2::new(w, h) * 0.5
        };
        let mut line = |a: Vec3, b: Vec3, width, color| {
            let mut p = self.vp * a.extend(1.);
            let mut q = self.vp * b.extend(1.);
            // DirectX clip coordinates put the near plane at z = 0.
            if p.z < 0. && q.z < 0. {
                return;
            }
            if p.z < 0. {
                p = p.lerp(q, p.z / (p.z - q.z));
            }
            if q.z < 0. {
                q = q.lerp(p, q.z / (q.z - p.z));
            }
            if p.w > 0. && q.w > 0. {
                f.lines.push((screen(p), screen(q), width, color));
            }
        };
        let mut wire = |lo: Vec3, hi: Vec3, color| {
            let corner = |i: usize| {
                Vec3::new(
                    if i & 1 == 0 { lo.x } else { hi.x },
                    if i & 2 == 0 { lo.y } else { hi.y },
                    if i & 4 == 0 { lo.z } else { hi.z },
                )
            };
            for i in 0..8 {
                for bit in [1, 2, 4] {
                    if i & bit == 0 {
                        line(corner(i), corner(i | bit), 1.4, color);
                    }
                }
            }
        };
        let generated = self.generated.filter(|_| !self.show_live);
        let label = if let Some(step) = self.sample {
            format!("Sampling   {step} / 97")
        } else if generated.is_some() {
            "Lifetime AABB".into()
        } else {
            "Live AABB".into()
        };
        let mut readout = if self.empty {
            "No rendered quads in sweep".into()
        } else {
            label
        };
        if self.gpu_slots > 0 {
            readout.push_str("   /   conservative");
        }
        if let Some((lo, hi)) = generated.or(self.stats.1) {
            wire(lo, hi, [0.22, 0.85, 0.76, 0.72]);
            let d = hi - lo;
            readout.push_str(&format!("    {:.2} × {:.2} × {:.2} m     Min   {:.2}, {:.2}, {:.2}     Max   {:.2}, {:.2}, {:.2}",d.x,d.y,d.z,lo.x,lo.y,lo.z,hi.x,hi.y,hi.z));
        }
        if w < 1050.
            && let Some((head, _)) = readout.split_once("Min")
        {
            readout = head.into();
        }
        f.labels.push((Vec2::new(38., h - 50.), readout, MINT));
        let number = |key: &str, default: f64| data[key].as_f64().unwrap_or(default) as f32;
        let forward = if matches!(self.anchor.as_str(), "segment" | "beam" | "velocity") {
            Vec3::X
        } else {
            Vec3::NEG_Z
        };
        let right = forward.cross(Vec3::Y);
        let center = self.origin + forward * number("forward", 0.) + Vec3::Y * number("height", 0.);
        let shape = if kind == "emitter" && data["volume"].is_array() {
            let v = Vec3::from_array(
                serde_json::from_value(data["volume"].clone()).unwrap_or_default(),
            )
            .abs();
            let e = if forward == Vec3::NEG_Z {
                v
            } else {
                Vec3::new(v.z, v.y, v.x)
            };
            wire(center - e, center + e, WARN);
            "Emission   /   Box".to_owned()
        } else if self.gpu_layer
            && let Some((shape, value)) = data["gpu"]["emission"]
                .as_object()
                .and_then(|o| o.iter().next())
        {
            let circle =
                |radius: f32, axis: Vec3, line: &mut dyn FnMut(Vec3, Vec3, f32, [f32; 4])| {
                    let pt = |i: f32| {
                        let (s, c) = (i * std::f32::consts::TAU / 48.).sin_cos();
                        center + (right * s + axis * c) * radius
                    };
                    for i in 0..48 {
                        line(pt(i as f32), pt((i + 1) as f32), 1.5, WARN);
                    }
                };
            match shape.as_str() {
                "mesh" => {
                    for triangle in value.as_array().into_iter().flatten().take(128) {
                        if let Ok(points) =
                            serde_json::from_value::<[[f32; 3]; 3]>(triangle.clone())
                        {
                            let [a, b, c] = points
                                .map(|[x, y, z]| center + right * x + Vec3::Y * y - forward * z);
                            for (a, b) in [(a, b), (b, c), (c, a)] {
                                line(a, b, 1., WARN);
                            }
                        }
                    }
                }
                "sphere" => {
                    for axis in [forward, Vec3::Y] {
                        circle(value.as_f64().unwrap_or_default() as f32, axis, &mut line);
                    }
                }
                "ring" => {
                    for r in value.as_array().into_iter().flatten() {
                        circle(r.as_f64().unwrap_or_default() as f32, forward, &mut line);
                    }
                }
                "box" => {
                    let e =
                        Vec3::from_array(serde_json::from_value(value.clone()).unwrap_or_default());
                    wire(center - e, center + e, WARN);
                }
                _ => {}
            }
            format!("Emission   /   {shape}")
        } else if matches!(kind.as_str(), "burst" | "emitter") {
            let cone = number("cone", 360.);
            let radius = if self.anchor == "area" && kind == "emitter" {
                1.
            } else {
                0.65
            };
            let point = |i: f32, up: f32| {
                let angle = (i / 48. - 0.5) * cone.to_radians();
                center + (forward * angle.cos() + right * angle.sin() + up * Vec3::Y) * radius
            };
            for i in 0..48 {
                line(point(i as f32, 0.), point((i + 1) as f32, 0.), 1.7, WARN);
            }
            for i in [0., 24., 48.] {
                line(center, point(i, 0.), 1.7, WARN);
                line(center, point(i, 0.45), 1., [1., 0.6, 0.24, 0.65]);
            }
            format!(
                "{}   {cone}°",
                if radius == 1. {
                    "Area 1m"
                } else {
                    "Point spread"
                }
            )
        } else if kind == "beam" {
            let length = if matches!(self.anchor.as_str(), "segment" | "beam") {
                2.
            } else {
                number("length", number("reach", 2.) as f64)
            };
            line(center, center + forward * length, 2., WARN);
            "Segment".into()
        } else {
            "Origin".into()
        };
        let pivot = self.vp * center.extend(1.);
        if pivot.z >= 0. && pivot.w > 0. {
            for d in [Vec2::X, Vec2::Y] {
                f.lines
                    .push((screen(pivot) - d * 6., screen(pivot) + d * 6., 2., WARN));
            }
        }
        // Do not draw guides across the header or playback controls when zoomed in.
        let mut index = 0;
        f.lines.retain_mut(|(a, b, _, _)| {
            index += 1;
            if index <= first_line {
                return true;
            }
            let d = *b - *a;
            let (mut start, mut end) = (0.0_f32, 1.0_f32);
            for (i, min, max) in [(0, 0., w), (1, 102., h - 132.)] {
                if d[i].abs() < f32::EPSILON {
                    if a[i] < min || a[i] > max {
                        return false;
                    }
                } else {
                    let u = (min - a[i]) / d[i];
                    let v = (max - a[i]) / d[i];
                    start = start.max(u.min(v));
                    end = end.min(u.max(v));
                }
            }
            *b = *a + d * end;
            *a += d * start;
            start < end
        });
        f.labels
            .push((Vec2::new(36., 134. + 24. * rows.len() as f32), shape, WARN));
    }

    fn devices(&mut self, ui: &mut Ui, id: ScreenId, f: &mut DevOverlay, w: f32, h: f32) {
        let devices = [
            ("Phone", [390, 844], SafeArea::new(47., 0., 34., 0.)),
            ("Tablet", [820, 1180], SafeArea::new(24., 0., 20., 0.)),
            ("Desktop", [1920, 1080], SafeArea::ZERO),
            ("4K", [3840, 2160], SafeArea::ZERO),
        ];
        let columns = if w >= 1360. {
            [0., 0.155, 0.355, 0.6775, 1.]
        } else {
            [0., 0.25, 0.5, 0.75, 1.]
        };
        let device_at = |x: f32| {
            columns[1..]
                .iter()
                .position(|edge| x < 18. + edge * (w - 36.))
                .unwrap_or(3)
        };
        let height = (h * 0.55 - 40.).min(h - 368.).max(40.);
        let mut issues = vec![];
        let mut click = self.click.take();
        if let Some(p) = click
            && (112. ..173.).contains(&p.y)
        {
            self.enlarged = if self.enlarged.is_some() {
                None
            } else {
                Some(device_at(p.x))
            };
            click = None;
            self.selected = None;
            self.details = 0;
        }
        if click.is_some() {
            self.details = 0;
            self.selected = None;
        }
        let mut inspected = None;
        let first = click
            .map(|p| device_at(p.x))
            .or_else(|| self.selected.map(|(i, _)| i))
            .unwrap_or(0)
            .min(3);
        for offset in 0..4 {
            if self.enlarged.is_some() && offset != 0 {
                break;
            }
            let i = self.enlarged.unwrap_or((first + offset) % 4);
            let (name, size, safe) = devices[i];
            let x = if self.enlarged.is_some() {
                18.
            } else {
                18. + columns[i] * (w - 36.)
            };
            let col = if self.enlarged.is_some() {
                w - 36.
            } else {
                (columns[i + 1] - columns[i]) * (w - 36.)
            };
            let native = Vec2::new(size[0] as f32, size[1] as f32);
            let scale = (Vec2::new((col - 28.).max(1.), height) / native).min_element();
            let extent = native * scale;
            let tile = Rect::new(
                Vec2::new(x + col / 2., 182. + height / 2.) - extent / 2.,
                extent,
            );
            let (class, warnings) = ui.inspect_preview(id, size, safe, tile, |ui| {
                let at = click
                    .filter(|p| tile.contains(*p))
                    .map(|p| (p - tile.min) / scale)
                    .or_else(|| {
                        (self.capture_ui && i == self.enlarged.unwrap_or(0)).then_some(native * 0.5)
                    });
                if let Some(at) = at {
                    self.selected = ui.pick(at).map(|node| (i, node));
                }
                let Some((device, mut node)) = self.selected else {
                    return;
                };
                if at.is_none()
                    && let Some(identity) = &self.identity
                {
                    let Some(copy) = ui.preview_copy(id, identity) else {
                        return;
                    };
                    node = copy;
                    if device == i {
                        self.selected = Some((device, node));
                    }
                }
                if self.parent_key
                    && device == i
                    && let Some(id) = ui.node_info(node).and_then(|n| n.parents.first().copied())
                {
                    node = id;
                    self.selected = Some((device, id));
                    self.details = 0;
                }
                let Some((parent, anchor)) = ui.preview_parent(node) else {
                    return;
                };
                let Some(info) = ui.node_info(node) else {
                    return;
                };
                let r = info.rect;
                if device == i {
                    self.identity = Some(info.clone());
                    inspected = Some((name, info, parent, anchor));
                }
                if !self.bounds {
                    return;
                }
                let color = if device == i {
                    WARN
                } else {
                    [0.4, 0.73, 1., 1.]
                };
                let mut line = |parent, p, q, width| {
                    if let Some((a, b)) = ui.preview_line(node, parent, p, q) {
                        f.lines
                            .push((tile.min + a * scale, tile.min + b * scale, width, color));
                    }
                };
                let a = r.min;
                let b = r.max();
                for (p, q) in [
                    (a, Vec2::new(b.x, a.y)),
                    (Vec2::new(b.x, a.y), b),
                    (b, Vec2::new(a.x, b.y)),
                    (Vec2::new(a.x, b.y), a),
                ] {
                    line(false, p, q, 2.);
                }
                // Keep measurements along the container edges, clear of siblings.
                let lo = parent.min;
                let hi = parent.max();
                for (p, q) in [
                    (lo, Vec2::new(a.x, lo.y)),
                    (Vec2::new(b.x, lo.y), Vec2::new(hi.x, lo.y)),
                    (lo, Vec2::new(lo.x, a.y)),
                    (Vec2::new(lo.x, b.y), Vec2::new(lo.x, hi.y)),
                ] {
                    line(true, p, q, 1.5);
                }
                let mut pin = |at: Vec2| {
                    for d in [Vec2::X, Vec2::Y] {
                        line(true, at - d * 5. / scale, at + d * 5. / scale, 2.5);
                    }
                };
                if let Some(v) = anchor {
                    pin(lo + (hi - lo) * v);
                } else {
                    pin(lo);
                    pin(hi);
                }
            });
            f.labels.push((
                Vec2::new(x + 12., 120.),
                if col < 245. {
                    format!("{name} {}×{}", size[0], size[1])
                } else {
                    format!(
                        "{name}  {} × {}   {}",
                        size[0],
                        size[1],
                        if self.enlarged.is_some() {
                            "Compare all"
                        } else {
                            "Zoom"
                        }
                    )
                },
                TEXT,
            ));
            f.labels.push((
                Vec2::new(x + 12., 148.),
                if col < 245. {
                    format!("{class}  /  {}", warnings.len())
                } else {
                    match warnings.len() {
                        0 => format!("{class}    /    Clear"),
                        1 => format!("{class}    /    1 warning"),
                        n => format!("{class}    /    {n} warnings"),
                    }
                },
                if warnings.is_empty() { MINT } else { WARN },
            ));
            // Shade the system bars outside the usable rectangle.
            for (edge, inset, sign) in
                [(tile.min.y, safe.top, 1.), (tile.max().y, safe.bottom, -1.)]
            {
                let thickness = inset * scale;
                if thickness > 0. {
                    let y = edge + sign * thickness / 2.;
                    f.lines.push((
                        Vec2::new(tile.min.x + thickness / 2., y),
                        Vec2::new(tile.max().x - thickness / 2., y),
                        thickness,
                        [0.06, 0.1, 0.15, 1.],
                    ));
                }
            }
            let area = safe.rect(native);
            let a = tile.min + area.min * scale;
            let b = a + area.size * scale;
            for (p, q) in [
                (a, Vec2::new(b.x, a.y)),
                (Vec2::new(b.x, a.y), b),
                (b, Vec2::new(a.x, b.y)),
                (Vec2::new(a.x, b.y), a),
            ] {
                f.lines.push((p, q, 1.5, MINT));
            }
            issues.extend(warnings.into_iter().map(|s| format!("{name}     {s}")));
        }
        let y = height + 202.;
        f.panels.push(Rect::new(
            Vec2::new(18., y),
            Vec2::new(w - 36., h - y - 18.),
        ));
        self.capture_ui = false;
        self.parent_key = false;
        let split = w * 0.51;
        let mut lines = vec!["Inspector     /     Click a widget to compare its layout".to_owned()];
        if let Some((device, info, parent, anchor)) = inspected {
            let r = info.rect;
            let start = r.min - parent.min;
            let end = parent.max() - r.max();
            let mode = anchor.map_or_else(
                || "Container flow".to_owned(),
                |v| format!("Anchor   {}%   {}%", v.x * 100., v.y * 100.),
            );
            lines = vec![
                format!(
                    "Inspector / {device} / {}  {}  {}",
                    info.kind,
                    info.name,
                    info.size_class.as_deref().unwrap_or("base")
                ),
                format!("{mode}    {:.0} × {:.0} px", r.size.x, r.size.y),
                format!(
                    "Gaps px   L {:.0}   T {:.0}   R {:.0}   B {:.0}",
                    start.x, start.y, end.x, end.y
                ),
            ];
            if let Some(v) = anchor {
                let delta = start - (parent.size - r.size) * v;
                lines.push(format!("Offset   x {:+.1}   y {:+.1} px", delta.x, delta.y));
            }
            for (key, value) in info.style {
                lines.push(format!("{key}    {value}"));
            }
            lines.push(format!(
                "Layout   {:.0}, {:.0}   Turn {:.1}°",
                r.min.x, r.min.y, info.rotation
            ));
            lines.push(format!(
                "{}   {}",
                Path::new(&info.file)
                    .file_name()
                    .unwrap_or_default()
                    .to_string_lossy(),
                info.pointer
            ));
            if !info.via.is_empty() {
                lines.push(info.via);
            }
            if let Some(row) = info.row {
                lines.push(format!("Row  {row}"));
            }
        }
        let lines = page(
            lines,
            ((w - split - 34.) / 10.) as usize,
            ((h - y - 42.) / 22.).max(3.) as usize,
            self.details,
        );
        for (j, line) in lines.into_iter().enumerate() {
            f.labels.push((
                Vec2::new(split, y + 12. + j as f32 * 22.),
                line.chars()
                    .take(((w - split - 30.) / 10.) as usize)
                    .collect(),
                if j == 0 { WARN } else { TEXT },
            ));
        }
        let summary = format!("Warnings  {}   /   Up, Down", issues.len());
        f.labels.push((Vec2::new(36., y + 14.), summary, TEXT));
        let rows = ((h - y - 78.) / 24.) as usize;
        self.scroll = self.scroll.min(issues.len().saturating_sub(rows));
        for (i, warning) in issues.into_iter().skip(self.scroll).take(rows).enumerate() {
            f.labels.push((
                Vec2::new(36., y + 48. + 24. * i as f32),
                warning
                    .chars()
                    .take(((split - 48.) / 10.) as usize)
                    .collect(),
                WARN,
            ));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use amper_client::headless::{Gpu, Headless, HeadlessConfig};

    fn project() -> Result<EditorProject, Error> {
        Ok(EditorProject::load(
            &Path::new(env!("CARGO_MANIFEST_DIR")).join("../../examples/editor/project.json"),
        )?)
    }

    #[test]
    fn responsive_copies_survive_reload() -> Result<(), Error> {
        let mut ui = Ui::default();
        let path=DataPath::from_bytes("copies.json",br#"{"screen":"copies","layer":"hud",
          "size_classes":[{"name":"phone","max_width":600},{"name":"desktop"}],
          "root":{"box":{"children":[
          {"box":{"id":"action","style":{"size":[80,80]},"size_classes":{"phone":{"visible":false}}}},
          {"box":{"id":"action","style":{"size":[40,40]},"size_classes":{"desktop":{"visible":false}}}}
          ]}}}"#.as_slice(),0);
        let id = ui.load_screen(&path)?;
        let tile = Rect::new(Vec2::ZERO, Vec2::splat(300.));
        let mut selected = None;
        ui.inspect_preview(id, [390, 844], SafeArea::ZERO, tile, |ui| {
            selected = ui.node_info(ui.node(id, "action").unwrap());
        });
        let selected = selected.unwrap();
        for size in [[1920, 1080], [390, 844]] {
            let id = ui.load_screen(&path)?;
            ui.inspect_preview(id, size, SafeArea::ZERO, tile, |ui| {
                let copy = ui.preview_copy(id, &selected).unwrap();
                let info = ui.node_info(copy).unwrap();
                assert_eq!(info.pointer == selected.pointer, size[0] == 390);
            });
        }
        Ok(())
    }

    #[test]
    fn ranged_count_inspection() -> Result<(), Error> {
        let mut preview = Preview::new(&project()?, Kind::Vfx);
        preview.process = serde_json::json!([{"burst":{"count":[2,80]}}]);
        let mut overlay = DevOverlay::default();
        preview.guides(&mut overlay, 1600., 900.);
        assert!(
            overlay
                .labels
                .iter()
                .any(|(_, v, _)| v.contains("[0.35,1.8]"))
        );
        assert!(
            overlay
                .labels
                .iter()
                .any(|(_, v, _)| v.contains("cap   64"))
        );
        Ok(())
    }

    #[test]
    fn inspect_absolute_anchors_and_paint_order() -> Result<(), Error> {
        let mut ui = Ui::default();
        let screen=ui.load_screen(&DataPath::from_bytes("anchored.json",
            br#"{"screen":"anchors","layer":"hud","root":{"box":{"style":{"size":["100%","100%"]},"children":[
                {"box":{"id":"under","style":{"anchor":"bottom_right","size":[80,80]}}},
                {"box":{"id":"above","style":{"anchor":"bottom_right","size":[40,40]}}}
            ]}}}"#.as_slice(),0))?;
        let mut previous = None;
        for size in [[390, 844], [1920, 1080]] {
            let native = Vec2::new(size[0] as f32, size[1] as f32);
            ui.inspect_preview(
                screen,
                size,
                SafeArea::ZERO,
                Rect::new(Vec2::ZERO, native),
                |ui| {
                    let node = ui.pick(native - Vec2::ONE).unwrap();
                    let info = ui.node_info(node).unwrap();
                    assert_eq!(info.name, "above");
                    let (parent, anchor) = ui.preview_parent(node).unwrap();
                    assert_eq!(anchor, Some(Vec2::ONE));
                    assert_eq!(parent.max(), info.rect.max());
                    assert_eq!(previous.unwrap_or(node), node);
                    previous = Some(node);
                },
            );
        }
        Ok(())
    }

    #[cfg(unix)]
    #[test]
    fn preview_live_recipe_edit() -> Result<(), Error> {
        let tmp = tempfile::tempdir()?;
        let path = tmp.path().join("burst.json");
        let original = include_str!("../../../../examples/editor/sparks.json");
        fs::write(&path, original)?;
        let root = EditorProject {
            asset_roots: vec![tmp.path().into()],
            prefab_dirs: vec![],
            scene_roots: vec![],
        };
        let mut view = Preview::new(&root, Kind::Vfx);
        let mut vfx = amper_client::vfx::Vfx::default();
        view.reload(&mut vfx)?;
        let first = view.effect.clone();
        fs::write(&path, "{")?;
        assert!(view.reload(&mut vfx).is_err());
        assert_eq!(view.effect, first);
        fs::write(&path, original.replace("1.6", "2.4"))?;
        view.reload(&mut vfx)?;
        assert_eq!(view.effect.unwrap().1, 2.4);
        Ok(())
    }

    #[cfg(unix)]
    #[test]
    fn preview_fragment_clipping() -> Result<(), Error> {
        let tmp = tempfile::tempdir()?;
        fs::write(
            tmp.path().join("card.json"),
            r#"{"params":{"width":1200},"root":{"box":{"id":"wide","style":{"size":["{width}",260]}}}}"#,
        )?;
        let root = EditorProject {
            asset_roots: vec![tmp.path().into()],
            prefab_dirs: vec![],
            scene_roots: vec![],
        };
        let mut view = Preview::new(&root, Kind::Ui);
        view.reload(&mut amper_client::vfx::Vfx::default())?;
        let mut ui = Ui::default();
        let id = view.load_ui(&mut ui)?;
        let (_, warnings) = ui.preview_screen(
            id,
            [390, 844],
            SafeArea::ZERO,
            Rect::new(Vec2::ZERO, Vec2::splat(256.)),
        );
        assert!(
            warnings
                .iter()
                .any(|s| s.contains("Clipped") && s.contains("wide")),
            "{warnings:?}"
        );
        Ok(())
    }

    #[test]
    fn preview_device_diagnostics() -> Result<(), Error> {
        let mut ui = Ui::default();
        ui.load_font(&DataPath::from_bytes(
            "Inter-Regular.ttf",
            include_bytes!("../../../amper_client/examples/assets/Inter-Regular.ttf").as_slice(),
            0,
        ))?;
        let source = project()?.asset_roots[0].join("menu.json");
        let id = ui.load_screen(&DataPath::new(source.clone()))?;
        let tmp = tempfile::tempdir()?;
        let file = tmp.path().join("overflow.json");
        let mut data: serde_json::Value = serde_json::from_slice(&fs::read(source)?)?;
        data["screen"] = serde_json::json!("deliberate_overflow");
        data["root"]["box"]["children"][0]["box"]["children"][1]["text"]["size_classes"]["phone"]
            ["style"]["size"] = serde_json::json!([96, 20]);
        fs::write(&file, serde_json::to_vec(&data)?)?;
        let overflow = ui.load_screen(&DataPath::new(file))?;
        let tile = Rect::new(Vec2::ZERO, Vec2::splat(320.));
        for (size, class) in [
            ([390, 844], "phone"),
            ([820, 1180], "tablet"),
            ([1920, 1080], "desktop"),
            ([3840, 2160], "4k"),
        ] {
            let (selected, warnings) = ui.preview_screen(id, size, SafeArea::all(8.), tile);
            assert_eq!(selected, class);
            if class == "phone" {
                assert!(
                    !warnings
                        .iter()
                        .any(|w| w.contains("Text overflow") && w.contains("location")),
                    "{warnings:?}"
                );
                let (_, warnings) = ui.preview_screen(overflow, size, SafeArea::all(8.), tile);
                assert!(
                    warnings
                        .iter()
                        .any(|w| w.contains("Text overflow") && w.contains("location")),
                    "{warnings:?}"
                );
            }
            assert_eq!(ui.safe_area(), SafeArea::ZERO);
        }
        Ok(())
    }

    fn check_frames(host: &mut Headless<Desktop>) -> Result<(), Error> {
        host.wait_gpu()?;
        let before = host.gpu_memory(0);
        host.step(5);
        host.wait_gpu()?;
        let mut samples = host
            .traces()
            .rows()
            .iter()
            .rev()
            .take(5)
            .map(|r| r.phase_ms[6])
            .collect::<Vec<_>>();
        samples.sort_by(|a, b| a.total_cmp(b));
        assert!(samples[2] < 100., "preview CPU phase in ms {samples:?}");
        for (pass, ms) in host.render_timings()? {
            assert!((0.0..500.).contains(&ms), "{pass} took {ms} ms");
        }
        if let (Some(before), Some(after)) = (before, host.gpu_memory(0)) {
            assert!(after.allocated_bytes <= before.allocated_bytes + 16 * 1024 * 1024);
        }
        Ok(())
    }

    #[test]
    fn preview_headless_playback_and_layout() -> Result<(), Error> {
        let project = project()?;
        let scene = JsonScene::load_checked(project.scene(Path::new("studio.json"))?)?;
        let mut host = Headless::new(
            HeadlessConfig {
                size: [1280, 800],
                trace_capacity: 64,
                gpu: Gpu::Any,
                ..Default::default()
            },
            |cx| Desktop::new(cx, project, Box::new(scene), vec![]),
        )?;
        let press = |host: &mut Headless<Desktop>, key| host.key(&KeyStroke::text(key, "", true));
        press(&mut host, F6);
        host.step(4);
        let preview = host.game().preview.as_ref().unwrap();
        assert_eq!(preview.stats.0, 112, "{:?}", preview.error);
        assert!(preview.stats.1.is_some());
        let age = preview.age;
        press(&mut host, Space);
        host.step(2);
        assert_eq!(host.game().preview.as_ref().unwrap().age, age);
        press(&mut host, Minus);
        press(&mut host, KeyR);
        host.step(1);
        assert!(host.game().preview.as_ref().unwrap().age < age);
        check_frames(&mut host)?;
        let sparks = host.try_screenshot()?;
        press(&mut host, Space);
        let age = host.game().preview.as_ref().unwrap().age;
        press(&mut host, KeyG);
        host.step(1);
        let handle = host.game().preview.as_ref().unwrap().handle;
        let live = host.game().preview.as_ref().unwrap().stats;
        host.step(48);
        let midway = host.game().preview.as_ref().unwrap();
        assert_eq!(midway.handle, handle);
        assert_eq!(midway.stats, live);
        host.step(50);
        let preview = host.game().preview.as_ref().unwrap();
        assert_eq!(preview.age, age);
        assert!(preview.sample.is_none());
        let (lo, hi) = preview.generated.unwrap();
        assert!(hi.x - lo.x > 4.);
        press(&mut host, KeyA);
        host.step(1);
        assert!(host.game().preview.as_ref().unwrap().generated.is_none());
        press(&mut host, KeyG);
        host.step(2);
        press(&mut host, ArrowDown);
        host.step(1);
        let view = host.game().preview.as_ref().unwrap();
        assert!(view.sample.is_none() && view.generated.is_none() && view.simulation.is_none());
        press(&mut host, F7);
        host.step(3);
        let preview = host.game().preview.as_ref().unwrap();
        assert!(preview.screen.is_some(), "{:?}", preview.error);
        host.game().preview.as_mut().unwrap().click = Some(Vec2::new(173., 382.));
        host.step(2);
        assert_eq!(host.game().preview.as_ref().unwrap().selected.unwrap().0, 0);
        let screen = host.try_screenshot()?;
        assert_ne!(screen.rgba, sparks.rgba);
        for i in 0..4 {
            let colored = screen
                .rgba
                .as_chunks::<4>()
                .0
                .iter()
                .enumerate()
                .filter(|(n, p)| {
                    (220..530).contains(&(n / 1280))
                        && n % 1280 / 320 == i
                        && p[1] > 100
                        && p[1] > p[0].saturating_add(55)
                })
                .count();
            assert!(colored > 500, "tile {i} has {colored} colored pixels");
        }
        check_frames(&mut host)?;
        press(&mut host, Escape);
        host.step(1);
        assert!(host.game().preview.is_none());
        Ok(())
    }
}
