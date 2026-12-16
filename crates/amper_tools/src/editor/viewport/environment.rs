//! Scene and camera environment resources. Only an explicit Save writes the sidecar.
use super::*;
use amper_render::environment::{Environment as Resource, WorldEnvironment};
use amper_render::sky::{Sky, SkyAsset, Source};
use std::{fs, path::Path, sync::Arc};

fn reference(scene: &dyn SceneAdapter, id: &str, component: &str) -> Option<PathBuf> {
    let node = scene.inspect(id)?;
    let field = node.components.get(component)?.get("environment")?;
    let name = match &field.value {
        amper_edit::Value::Asset { path, .. } | amper_edit::Value::Text(path) => path,
        _ => return None,
    };
    let file = Path::new(name);
    (file.file_name() == Some(file.as_os_str()) && name.ends_with(".environment.json"))
        .then(|| scene.path().with_file_name(name))
}

type Draft = (
    Options,
    Option<Vec<u8>>,
    Option<WorldEnvironment>,
    Vec<String>,
);

#[derive(Default)]
pub(super) struct Environment {
    path: PathBuf,
    pub(super) display_path: Rc<std::cell::RefCell<PathBuf>>,
    roots: Vec<PathBuf>,
    files: Vec<String>,
    pub(super) saved: Option<WorldEnvironment>,
    world: PathBuf,
    revision: Option<u64>,
    current: Option<PathBuf>,
    selection: Option<String>,
    conflict: Option<String>,
    invalid_camera: bool,
    original: Option<Vec<u8>>,
    drafts: BTreeMap<PathBuf, Draft>,
    cache: Option<(Sky, Result<Source, String>)>,
    error: Option<String>,
}
impl Environment {
    pub fn open(scene: &dyn SceneAdapter, roots: &[PathBuf]) -> Self {
        let mut env = Self {
            roots: roots.to_vec(),
            ..Default::default()
        };
        env.resolve_scene(scene);
        env.path = env.world.clone();
        env.display_path.replace(env.path.clone());
        env.load(scene.path());
        env
    }
    /// Diagnostic for the current environment selection, prioritizing an invalid camera
    /// reference.
    pub fn warning(&self) -> Option<&str> {
        if self.invalid_camera {
            return Some(
                "Invalid camera environment. Use an .environment.json filename beside the scene.",
            );
        }
        self.conflict.as_deref().or(self.error.as_deref())
    }
    fn resolve_scene(&mut self, scene: &dyn SceneAdapter) {
        self.revision = scene.edit_revision();
        self.conflict = None;
        self.current = None;
        let mut world = None;
        for id in scene.ids() {
            let Some(node) = scene.inspect(&id) else {
                continue;
            };
            if node.components.contains_key("WorldEnvironment") {
                if world.is_some() {
                    self.conflict = Some("Only one WorldEnvironment is allowed".into());
                } else if let Some(path) = reference(scene, &id, "WorldEnvironment") {
                    world = Some(path);
                } else {
                    self.conflict =
                        Some("Use an .environment.json filename beside the scene".into());
                }
            }
            if let Some(camera) = node.components.get("Camera")
                && matches!(
                    camera.get("current").map(|f| &f.value),
                    Some(amper_edit::Value::Bool(true))
                )
            {
                if self.current.is_some() {
                    self.conflict = Some("Only one Camera can be current".into());
                }
                self.current = reference(scene, &id, "Camera");
                if self.current.is_none() {
                    self.conflict = Some("Invalid current camera environment filename".into());
                }
            }
        }
        self.world = world.unwrap_or_else(|| scene.path().with_extension("environment.json"));
    }
    fn reload(&mut self, scene: &Path) {
        self.load(scene);
        if self.path != self.world && self.saved.is_none() {
            let error = self.error.take();
            let camera = std::mem::replace(&mut self.path, self.world.clone());
            self.load(scene);
            self.path = camera;
            self.original = None;
            self.error = error.or(self.error.take());
        }
    }
    fn load(&mut self, scene: &Path) {
        self.original = None;
        self.saved = None;
        self.error = None;
        let legacy = scene.with_extension("sky.json");
        let old = self.path == scene.with_extension("environment.json")
            && !self.path.exists()
            && legacy.exists();
        let path = if old { &legacy } else { &self.path };
        let result = match fs::read(path) {
            Ok(bytes) if old => serde_json::from_slice(&bytes).map(|background| Resource {
                background,
                effects: Default::default(),
            }),
            Ok(bytes) => {
                self.original = Some(bytes);
                serde_json::from_slice(self.original.as_deref().unwrap())
            }
            Err(e) => {
                if e.kind() != std::io::ErrorKind::NotFound {
                    self.error = Some(e.to_string());
                }
                return;
            }
        };
        match result {
            Ok(resource) if resource.effects.validate().is_err() => {
                self.error = Some(format!(
                    "Invalid environment {}",
                    resource.effects.validate().unwrap_err()
                ));
            }
            Ok(resource) if resource.background.hour.is_none_or(|h| h < 24) => {
                self.saved = Some(WorldEnvironment {
                    environment: Arc::new(resource),
                })
            }
            Ok(_) => self.error = Some("Hour must be between 0 and 23".into()),
            Err(e) => self.error = Some(e.to_string()),
        }
    }
    /// Resolve scene and camera environments for the selected node and update viewport options
    /// without saving.
    pub fn select(&mut self, o: &mut Options, scene: &dyn SceneAdapter, selected: Option<&str>) {
        if self.revision.is_none() || scene.edit_revision() != self.revision {
            self.resolve_scene(scene);
        }
        if self.selection.as_deref() != selected {
            self.selection = selected.map(str::to_owned);
            o.force_world = false;
        }
        let selected_camera = selected.filter(|id| {
            scene
                .inspect(id)
                .is_some_and(|node| node.components.contains_key("Camera"))
        });
        let override_file = selected_camera.and_then(|id| reference(scene, id, "Camera"));
        self.invalid_camera = selected_camera.is_some() && override_file.is_none();
        let camera = override_file.or_else(|| self.current.clone());
        o.blocked = self.invalid_camera || self.conflict.is_some();
        o.has_camera = camera.is_some();
        o.camera = !o.force_world && camera.is_some();
        let path = if o.camera {
            camera.unwrap()
        } else {
            self.world.clone()
        };
        let reload = std::mem::take(&mut o.revert);
        if self.path != path || reload {
            if !reload && o.dirty && self.error.is_none() {
                self.drafts.insert(
                    self.path.clone(),
                    (
                        *o,
                        self.original.take(),
                        self.saved.take(),
                        std::mem::take(&mut self.files),
                    ),
                );
            }
            self.path = path;
            self.display_path.replace(self.path.clone());
            if !reload && let Some((draft, bytes, saved, files)) = self.drafts.remove(&self.path) {
                self.original = bytes;
                self.saved = saved;
                self.files = files;
                self.error = None;
                o.sky = draft.sky;
                o.a = draft.a;
                o.b = draft.b;
                o.hour = draft.hour;
                o.effects = draft.effects;
                o.file = draft.file;
                o.neutral = draft.neutral;
                o.saved = false;
                o.dirty = true;
                o.restore = false;
            } else {
                self.reload(scene.path());
                self.restore(o);
            }
        }
    }
    /// Discard preview adjustments and rebuild viewport settings from the saved environment or
    /// defaults.
    pub fn restore(&mut self, o: &mut Options) {
        o.dirty = false;
        o.neutral = false;
        o.saved = false;
        o.effects = Default::default();
        o.sky = 0;
        o.hour = None;
        o.b = 4.;
        if let Some(world) = &self.saved {
            let resource = world.resolve(None);
            o.effects = resource.effects;
            o.sky = match resource.background.sky {
                Sky::Physical { .. } => 3,
                Sky::Procedural { .. } => 2,
                Sky::Panorama { .. } => 4,
            };
            o.rescan = o.sky == 4;
            o.restore = true;
        }
    }
    fn scan(&mut self) {
        self.files.clear();
        for root in &self.roots {
            if let Ok(entries) = fs::read_dir(root) {
                for file in entries.flatten() {
                    let path = file.path();
                    if path
                        .extension()
                        .is_some_and(|e| e.eq_ignore_ascii_case("hdr"))
                        && path.is_file()
                    {
                        self.files
                            .push(file.file_name().to_string_lossy().into_owned());
                    }
                }
            }
        }
        self.files.sort();
        self.files.dedup();
    }
    fn read(&self, name: &str) -> Result<Vec<u8>, String> {
        for root in &self.roots {
            if let Ok(base) = root.canonicalize()
                && let Ok(path) = base.join(name).canonicalize()
                && path.starts_with(base)
            {
                return fs::read(path).map_err(|e| e.to_string());
            }
        }
        Err(format!("Missing HDR in asset roots: {name}"))
    }
    pub fn preview(&mut self, o: &mut Options) -> Result<Option<(&Source, Option<u8>)>, String> {
        if o.rescan {
            let selected = self.files.get(o.file % self.files.len().max(1)).cloned();
            self.scan();
            if let Some(path) = selected {
                o.file = self
                    .files
                    .iter()
                    .position(|f| f == &path)
                    .unwrap_or_else(|| {
                        self.files.push(path);
                        self.files.len() - 1
                    });
            }
            o.rescan = false;
            self.cache = None;
        }
        if std::mem::take(&mut o.restore)
            && let Some(saved) = self.saved.as_ref().map(|w| &w.environment.background)
        {
            match (&saved.sky, o.sky) {
                (Sky::Physical { rayleigh, mie }, 3) => {
                    o.a = rayleigh * 4.;
                    o.b = mie * 4.;
                    o.hour = saved.hour;
                }
                (Sky::Procedural { radius_degrees, .. }, 2) => {
                    o.a = radius_degrees * 2.;
                    o.hour = saved.hour;
                }
                (Sky::Panorama { path }, 4) => {
                    o.file = self
                        .files
                        .iter()
                        .position(|f| f == path)
                        .unwrap_or_else(|| {
                            self.files.push(path.clone());
                            self.files.len() - 1
                        });
                    o.hour = saved.hour;
                }
                _ => {}
            }
        }
        let asset = match o.sky {
            0 => {
                if let Some(e) = &self.error {
                    return Err(e.clone());
                }
                let Some(saved) = &self.saved else {
                    return Ok(None);
                };
                saved.environment.background.clone()
            }
            2..=4 => {
                let sky = match o.sky {
                    2 => {
                        let mut sky = match self.saved.as_ref().map(|w| &w.environment.background) {
                            Some(SkyAsset {
                                sky: sky @ Sky::Procedural { .. },
                                ..
                            }) => sky.clone(),
                            _ => Sky::gradient(),
                        };
                        if let Sky::Procedural {
                            ref mut radius_degrees,
                            ref mut zenith,
                            ..
                        } = sky
                        {
                            *radius_degrees = o.a * 0.5;
                            *zenith *= o.b * 0.25;
                        }
                        sky
                    }
                    3 => Sky::Physical {
                        rayleigh: o.a * 0.25,
                        mie: o.b * 0.25,
                    },
                    _ => {
                        let Some(name) = self.files.get(o.file % self.files.len().max(1)) else {
                            return Err("Add an HDR to an asset root and click HDR".into());
                        };
                        o.filename.fill(0);
                        for (dst, src) in o.filename.iter_mut().zip(name.bytes()) {
                            *dst = if src.is_ascii() { src } else { b'?' };
                        }
                        Sky::Panorama { path: name.clone() }
                    }
                };
                SkyAsset { sky, hour: o.hour }
            }
            _ => return Ok(None),
        };
        if self.cache.as_ref().is_none_or(|(sky, _)| sky != &asset.sky) {
            let source = asset.sky.clone().load(|name| self.read(name));
            self.cache = Some((asset.sky.clone(), source));
        }
        let source = self
            .cache
            .as_ref()
            .unwrap()
            .1
            .as_ref()
            .map_err(Clone::clone)?;
        if o.save {
            if let Some(error) = self.warning() {
                return Err(error.to_owned());
            }
            let current = match fs::read(&self.path) {
                Ok(bytes) => Some(bytes),
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => None,
                Err(e) => return Err(e.to_string()),
            };
            if current != self.original {
                return Err("Environment changed on disk. Click Reload.".into());
            }
            let resource = Resource {
                background: asset.clone(),
                effects: o.effects,
            };
            let mut bytes = serde_json::to_vec_pretty(&resource).map_err(|e| e.to_string())?;
            bytes.push(b'\n');
            let tmp = self.path.with_extension("json.tmp");
            use std::io::Write;
            let mut file = fs::File::create_new(&tmp).map_err(|e| e.to_string())?;
            let result = file.write_all(&bytes);
            drop(file);
            if let Err(e) = result.and_then(|_| fs::rename(&tmp, &self.path)) {
                let _ = fs::remove_file(&tmp);
                return Err(e.to_string());
            }
            self.original = Some(bytes);
            self.saved = Some(WorldEnvironment {
                environment: Arc::new(resource),
            });
            if o.sky == 2 {
                o.b = 4.;
            }
            o.dirty = false;
            o.saved = true;
        }
        Ok(Some((source, asset.hour)))
    }
}

pub(super) fn controls(cx: &mut PanelCx<'_>, b: Bounds, o: &mut Options, path: &Path) {
    use amper_render::{Ao, Tonemapper};
    let accent = [0.35, 0.85, 1., 1.];
    let ink = [0.82, 0.86, 0.92, 1.];
    let dim = [0.59, 0.67, 0.76, 1.];
    let pointer = cx
        .cursor
        .filter(|p| p.x >= b.x && p.x < b.x + b.width && p.y >= b.y && p.y < b.y + b.height);
    let click = pointer.filter(|_| cx.pressed);
    let camera = o.has_camera;
    cx.frame
        .panels
        .push(Rect::new(Vec2::new(b.x, b.y), Vec2::new(b.width, b.height)));
    let mut label = |x: f32, y: f32, text: &str, color| {
        cx.frame.labels.push((
            Vec2::new(b.x + x, b.y + y),
            text.chars().take(((b.width - x) / 9.) as usize).collect(),
            color,
        ));
    };
    label(
        12.,
        10.,
        if o.camera {
            "Camera override"
        } else {
            "WorldEnvironment"
        },
        accent,
    );
    label(b.width - 32., 10., "X", ink);
    if camera || o.camera {
        label(
            12.,
            40.,
            if o.camera {
                "Edit world"
            } else {
                "Edit camera"
            },
            accent,
        );
    }
    let top = if camera { 104. } else { 74. };
    {
        let file = path.file_name().unwrap_or_default().to_string_lossy();
        label(
            12.,
            top - 34.,
            &file
                .trim_end_matches('\0')
                .chars()
                .take(((b.width - if camera { 24. } else { 114. }) / 9.) as usize)
                .collect::<String>(),
            dim,
        );
    }
    let can_save = o.sky >= 2 && !o.blocked;
    label(
        b.width - 85.,
        40.,
        if o.blocked {
            "Invalid"
        } else if o.saved {
            "Saved"
        } else if o.dirty {
            "Save *"
        } else {
            "Save"
        },
        if can_save { accent } else { dim },
    );
    if let Some(p) = click {
        if p.y < b.y + 36. && p.x > b.x + b.width - 48. {
            o.panel = false;
        } else if p.y >= b.y + 36. && p.y < b.y + 69. {
            if p.x >= b.x + b.width - 96. {
                o.save = can_save;
            } else if camera || o.camera {
                o.force_world = o.camera;
            }
        }
    }
    if o.blocked {
        label(12., top, "Check environment references", accent);
        label(12., top + 30., "Preview is read-only", dim);
        return;
    }
    if pointer
        .is_some_and(|p| p.y >= b.y + top - 36. && p.y < b.y + top && p.x < b.x + b.width - 96.)
    {
        let width = ((b.width - 24.) / 10.).max(1.) as usize;
        let full = path.to_string_lossy().chars().collect::<Vec<_>>();
        for (n, line) in full.chunks(width).enumerate() {
            let y = top + 24. * n as f32;
            if y + 24. > b.height {
                break;
            }
            label(12., y, &line.iter().collect::<String>(), ink);
        }
        return;
    }
    let names = [
        "Background and Sky",
        "Ambient Light",
        "Reflected Light",
        "Tonemap",
        "SSR",
        "SSAO",
        "SSIL",
        "SDFGI",
        "GI",
        "Glow",
        "Fog",
        "Volumetric Fog",
        "Adjustments",
    ];
    let count = ((b.height - top) / 32.).max(1.) as usize;
    if pointer.is_some() && cx.wheel != 0. {
        o.scroll = o.scroll.saturating_add_signed(-cx.wheel.signum() as isize);
    }
    let extra = match o.section {
        0 if o.sky >= 2 => 3,
        3 => 3,
        0 | 4..=9 | 11 => 2,
        13 => 0,
        _ => 1,
    };
    o.scroll = o.scroll.min((names.len() + extra).saturating_sub(count));
    let mut index = 0;
    let mut row = |title: &str, value: &str, header: bool, active: bool| {
        let n = index;
        index += 1;
        if n < o.scroll || n >= o.scroll + count {
            return 0i8;
        }
        let y = top + (n - o.scroll) as f32 * 32.;
        let hover = pointer.is_some_and(|p| p.y >= b.y + y && p.y < b.y + y + 32.);
        if header || hover {
            cx.frame.lines.push((
                Vec2::new(b.x + 19., b.y + y + 15.),
                Vec2::new(b.x + b.width - 19., b.y + y + 15.),
                28.,
                if hover {
                    [0.14, 0.24, 0.32, 1.]
                } else if active {
                    [0.09, 0.19, 0.26, 1.]
                } else {
                    [0.09, 0.12, 0.16, 1.]
                },
            ));
        }
        if header {
            label(14., y + 4., if active { "v" } else { ">" }, dim);
            label(38., y + 4., title, if active { accent } else { ink });
            if b.width >= 290. {
                label(
                    b.width - 75.,
                    y + 4.,
                    value,
                    if value == "Off" { dim } else { accent },
                );
            }
        } else if value.is_empty() {
            label(20., y + 4., title, dim);
        } else {
            label(20., y + 4., title, ink);
            label(b.width - 142., y + 4., "-", accent);
            label(b.width - 116., y + 4., value, accent);
            label(b.width - 30., y + 4., "+", accent);
        }
        if hover && cx.pressed && (header || !value.is_empty()) {
            if !header
                && pointer.is_some_and(|p| {
                    p.x < b.x + b.width - 160.
                        || (p.x > b.x + b.width - 118. && p.x < b.x + b.width - 50.)
                })
            {
                return 0;
            }
            if pointer.unwrap().x < b.x + b.width - 118. {
                -1
            } else {
                1
            }
        } else {
            0
        }
    };
    let mut next = o.section;
    let initial = (o.effects, o.a, o.b, o.file, o.sky);
    for (i, name) in names.iter().enumerate() {
        let toggle = |v: bool| if v { "On" } else { "Off" };
        let e = o.effects;
        let status = match i {
            2 => toggle(e.reflected_light),
            4 => toggle(e.ssr),
            5 => match e.ao {
                Ao::Off => "Off",
                Ao::Ssao => "SSAO",
                Ao::Gtao => "GTAO",
            },
            6 => toggle(e.ssil),
            7 | 8 => "Hook",
            9 => toggle(e.glow > 0.),
            10 => e.fog_density.map_or("Scene", |d| toggle(d > 0.)),
            11 => toggle(e.volumetric_fog),
            _ => "",
        };
        if row(name, status, true, o.section == i) != 0 {
            next = if i == o.section { 13 } else { i };
        }
        if i != o.section {
            continue;
        }
        let e = &mut o.effects;

        match i {
            0 => {
                let change = row(
                    "Sky",
                    ["Scene", "Neutral", "Gradient", "Physical", "HDR"][o.sky],
                    false,
                    false,
                );
                if change != 0 {
                    o.sky = (o.sky as i8 + change - 2).rem_euclid(3) as usize + 2;
                    o.a = 4.;
                    o.b = 4.;
                    o.neutral = false;
                    o.rescan = o.sky == 4;
                    o.restore = true;
                }
                if matches!(o.sky, 2 | 3) {
                    let physical = o.sky == 3;
                    let a = row(
                        if physical { "Rayleigh x" } else { "Radius" },
                        &format!("{:.2}", o.a * if physical { 0.25 } else { 0.5 }),
                        false,
                        false,
                    );
                    let b = row(
                        if physical { "Mie x" } else { "Zenith" },
                        &format!("{:.2}", o.b * 0.25),
                        false,
                        false,
                    );
                    if a != 0 {
                        o.a = (o.a + f32::from(a)).clamp(
                            if physical { 0. } else { 0.02 },
                            if physical { 80. } else { 90. },
                        );
                    }
                    if b != 0 {
                        o.b = (o.b + f32::from(b)).clamp(0., 80.);
                    }
                } else if o.sky == 4 {
                    let file = String::from_utf8_lossy(&o.filename);
                    let step = row(
                        "Panorama",
                        &file
                            .trim_end_matches('\0')
                            .chars()
                            .take(8)
                            .collect::<String>(),
                        false,
                        false,
                    );
                    o.file = o.file.saturating_add_signed(step.into());
                    o.rescan |= row("Reload", "HDR", false, false) != 0;
                } else {
                    row("Pick a sky to edit", "", false, false);
                }
            }
            1 => {
                e.ambient_energy = (e.ambient_energy
                    + f32::from(row(
                        "Energy",
                        &format!("{:.1}", e.ambient_energy),
                        false,
                        false,
                    )) * 0.1)
                    .clamp(0., 4.)
            }
            2 => {
                e.reflected_light ^= row("Sky probe", toggle(e.reflected_light), false, false) != 0
            }
            3 => {
                let modes = [Tonemapper::Legacy, Tonemapper::Aces, Tonemapper::AgX];
                let step = row("Operator", &format!("{:?}", e.tonemapper), false, false);
                e.tonemapper = modes[(e.tonemapper as i8 + step).rem_euclid(3) as usize];
                e.exposure_ev = (e.exposure_ev
                    + f32::from(row(
                        "Exposure EV",
                        &format!("{:.2}", e.exposure_ev),
                        false,
                        false,
                    )) * 0.25)
                    .clamp(-12., 12.);
                e.auto_exposure ^= row("Auto (reload)", toggle(e.auto_exposure), false, false) != 0;
            }
            5 => {
                let step = row("Method", &format!("{:?}", e.ao), false, false);
                e.ao = [Ao::Off, Ao::Ssao, Ao::Gtao][(e.ao as i8 + step).rem_euclid(3) as usize];
                row("Save and reopen to apply", "", false, false);
            }
            9 => {
                e.glow = (e.glow
                    + f32::from(row("Bloom", &format!("{:.2}", e.glow), false, false)) * 0.05)
                    .clamp(0., 1.);
                row("Reopen to enable bloom", "", false, false);
            }
            10 => {
                let step = row(
                    "Density",
                    &e.fog_density.map_or("Scene".into(), |d| format!("{d:.3}")),
                    false,
                    false,
                );
                if step != 0 {
                    let d = e.fog_density.unwrap_or(-0.001) + f32::from(step) * 0.001;
                    e.fog_density = (d >= 0.).then_some(d.min(0.2));
                }
            }
            12 => {
                e.brightness = (e.brightness
                    + f32::from(row(
                        "Brightness",
                        &format!("{:.1}", e.brightness),
                        false,
                        false,
                    )) * 0.1)
                    .clamp(0., 4.)
            }
            _ => {
                let setting = match i {
                    4 => &mut e.ssr,
                    6 => &mut e.ssil,
                    7 => &mut e.sdfgi,
                    8 => &mut e.gi,
                    _ => &mut e.volumetric_fog,
                };
                *setting ^= row("Enabled", toggle(*setting), false, false) != 0;
                row(
                    match i {
                        7 | 8 => "Reserved for GI backend",
                        6 => "Needs GTAO and reload",
                        _ => "Save and reopen to apply",
                    },
                    "",
                    false,
                    false,
                );
            }
        }
    }
    o.section = next;
    if initial != (o.effects, o.a, o.b, o.file, o.sky) {
        o.saved = false;
        o.dirty = true;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn environment_save_and_camera_switch() -> Result<(), Box<dyn std::error::Error>> {
        let parent = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../.scratch");
        fs::create_dir_all(&parent)?;
        let temp = tempfile::tempdir_in(parent)?;
        let mut scene = JsonScene::new(temp.path().join("view.json"), Default::default());
        let mut entity = amper_edit::Entity::default();
        entity.components.insert(
            "Camera".into(),
            BTreeMap::from([(
                "environment".into(),
                amper_edit::Field {
                    kind: "String".into(),
                    range: None,
                    doc: None,
                    value: amper_edit::Value::Text("shot.environment.json".into()),
                },
            )]),
        );
        scene.spawn("shot", entity)?;
        let mut env = Environment::open(&scene, &[]);
        let mut options = Options {
            sky: 3,
            a: 4.123,
            b: 4.,
            hour: Some(16),
            save: true,
            ..Default::default()
        };
        env.preview(&mut options)?;
        let bytes = fs::read(&env.path)?;
        options.save = false;
        env.select(&mut options, &scene, Some("shot"));
        assert_eq!(env.preview(&mut options)?.unwrap().1, Some(16));
        options.save = true;
        options.sky = 3;
        options.a = 2.;
        options.hour = Some(12);
        env.preview(&mut options)?;
        options.camera = false;
        env.select(&mut options, &scene, None);
        assert_eq!(env.preview(&mut options)?.unwrap().1, Some(16));
        assert_eq!(fs::read(&env.path)?, bytes);
        options.dirty = true;
        options.hour = Some(15);
        options.save = false;
        env.select(&mut options, &scene, Some("shot"));
        assert_eq!(env.preview(&mut options)?.unwrap().1, Some(12));
        env.select(&mut options, &scene, None);
        assert_eq!(env.preview(&mut options)?.unwrap().1, Some(15));
        options.save = true;
        let mut invalid = scene.read("shot").unwrap();
        invalid
            .components
            .get_mut("Camera")
            .unwrap()
            .get_mut("environment")
            .unwrap()
            .value = amper_edit::Value::Text("../invalid.json".into());
        scene.spawn("bad", invalid)?;
        env.select(&mut options, &scene, Some("bad"));
        assert!(options.blocked && env.preview(&mut options).is_err());
        assert_eq!(fs::read(&env.path)?, bytes);
        env.select(&mut options, &scene, None);
        fs::write(&env.path, b"external edit")?;
        assert!(env.preview(&mut options).is_err());
        assert_eq!(fs::read(&env.path)?, b"external edit");
        Ok(())
    }
}
