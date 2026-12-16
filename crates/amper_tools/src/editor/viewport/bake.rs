//! Incremental scene baking. Publish only a complete, current generation.
use super::*;
use amper_assets::occlusion::Occluders;

use std::fs;

pub(super) fn flag(e: &amper_edit::Entity, key: &str) -> bool {
    matches!(
        e.components
            .get("Occlusion")
            .and_then(|c| c.get(key))
            .map(|f| &f.value),
        Some(amper_edit::Value::Bool(true))
    )
}

use amper_assets::occlusion::BakeSources;
use std::sync::{
    Arc,
    atomic::{AtomicBool, AtomicUsize, Ordering},
    mpsc,
};

struct Source {
    id: String,
    entity: amper_edit::Entity,
    model: Option<Arc<amper_assets::Model>>,
    cube: bool,
    proxy: bool,
}

struct Product {
    sources: BakeSources,
    walls: Occluders,
    bytes: Option<Vec<u8>>,
}
struct Job {
    done: Arc<AtomicUsize>,
    total: usize,
    stop: Arc<AtomicBool>,
    deadline: std::time::Instant,
    result: Option<mpsc::Receiver<Result<Product, &'static str>>>,
}
impl Drop for Job {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed)
    }
}
impl Default for Job {
    fn default() -> Self {
        Self {
            done: Default::default(),
            total: 0,
            stop: Default::default(),
            deadline: std::time::Instant::now() + std::time::Duration::from_secs(120),
            result: None,
        }
    }
}
impl Job {
    fn launch(&mut self, inputs: Vec<Source>, scene: Vec<u8>, path: PathBuf, write: bool) {
        let (tx, rx) = mpsc::channel();
        self.result = Some(rx);
        self.total = inputs.len();
        let done = self.done.clone();
        let stop = self.stop.clone();
        let deadline = self.deadline;
        rayon::spawn(move || {
            let run = || {
                let check = || {
                    if stop.load(Ordering::Relaxed) || std::time::Instant::now() >= deadline {
                        Err("Bake timed out")
                    } else {
                        Ok(())
                    }
                };
                check()?;
                if !write {
                    let models: BTreeMap<_, _> = inputs
                        .iter()
                        .filter_map(|s| Some((s.id.as_str(), s.model.as_deref()?)))
                        .collect();
                    let bytes = fs::read(path).map_err(|_| "Missing bake")?;
                    let (sources, walls) =
                        BakeSources::load(&scene, &bytes, |id| models.get(id).copied())
                            .map_err(|_| "Rebake needed")?;
                    return Ok(Product {
                        sources,
                        walls,
                        bytes: None,
                    });
                }
                let mut sources = BakeSources::new(&scene);
                let mut walls = Occluders::default();
                for Source {
                    id,
                    entity,
                    model,
                    cube,
                    proxy,
                } in inputs
                {
                    check()?;
                    let t = entity.transform.affine().into();
                    let first = walls.faces().len();
                    if let Some(m) = model {
                        sources.record(id.clone(), &m);
                        check()?;
                        walls.bake_while(&m, t, || check().is_ok());
                        check()?;
                    } else if cube {
                        walls.authored(t, Vec3::Y * 0.5, Vec3::ONE, true)
                    }
                    if proxy {
                        let bytes = serde_json::to_vec(&BTreeMap::from([(&id, &entity)]))
                            .map_err(|_| "Invalid proxy")?;
                        walls.append(
                            &Occluders::from_scene_json(&bytes, |_| true)
                                .map_err(|_| "Invalid proxy")?,
                        );
                    }
                    if flag(&entity, "occluder_only") {
                        if first == walls.faces().len() {
                            return Err("No opaque geometry");
                        }
                        sources.only.insert(id.clone());
                    }
                    if flag(&entity, "ignore_occlusion") {
                        sources.ignore.insert(id);
                    }
                    done.fetch_add(1, Ordering::Relaxed);
                }
                check()?;
                if walls.faces().is_empty() && sources.ignore.is_empty() {
                    return Err("No opaque sources");
                }
                let bytes = sources.encode(&walls).map_err(|_| "Invalid bake")?;
                check()?;
                Ok(Product {
                    sources,
                    walls,
                    bytes: Some(bytes),
                })
            };
            let _ = tx.send(run());
        });
    }
}

#[derive(Default)]
pub(super) struct Bake {
    path: PathBuf,
    setting: PathBuf,
    automatic: bool,
    saves: u64,
    current: Option<Product>,
    stale: bool,
    menu: bool,
    start: bool,
    job: Option<Job>,
    message: String,
    checked: Option<u64>,
    hidden: BTreeSet<String>,
    watched: Vec<(PathBuf, ModelId, u64)>,
    verify: bool,
    missing: Option<PathBuf>,
}

fn publish(path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    let mut file = tempfile::NamedTempFile::new_in(path.parent().unwrap_or(Path::new(".")))?;
    std::io::Write::write_all(&mut file, bytes)?;
    file.persist(path)?;
    Ok(())
}

impl Bake {
    // Return true when a new write should start preparing next frame.
    fn schedule(
        &mut self,
        saved: bool,
        changed: bool,
        available: bool,
        revision: Option<u64>,
        hidden: &BTreeSet<String>,
    ) -> bool {
        if self.automatic && saved && (changed || self.stale || self.current.is_none()) {
            self.start = true;
        }
        // Keep a write (and its original deadline) alive while its asset loads.
        // A completed read-only verification may instead need a new check.
        if available && !changed && self.job.is_some() {
            self.missing = None;
        } else if changed || available {
            self.missing = None;
            self.checked = revision;
            self.hidden.clone_from(hidden);
            self.watched.clear();
            self.stale = self.current.is_some() || self.path.exists();
            self.message.clear();
            self.job = None;
        }
        if std::mem::take(&mut self.start) {
            self.missing = None;
            self.message.clear();
            self.job = Some(Job::default());
            self.verify = false;
            return true;
        }
        if self.job.is_none() && self.stale && (changed || self.message.is_empty()) {
            self.job = Some(Job::default());
            self.verify = true;
        }
        false
    }

    pub(super) fn toolbar(&mut self, cx: &mut PanelCx<'_>, b: Bounds) {
        let mut x = b.x + 6.;
        let y = b.y + 36.;
        let compact = b.width < 420.;
        let mut button = |label: &str, active: bool| {
            let width = label.len() as f32 * 8.5 + 19.;
            if x + width > b.x + b.width {
                return false;
            }
            let hover = cx
                .cursor
                .is_some_and(|p| p.y >= y && p.y < y + 30. && p.x >= x && p.x < x + width);
            let edge = if hover || active {
                [0.21, 0.68, 0.85, 1.]
            } else {
                [0.32, 0.4, 0.5, 1.]
            };
            let a = Vec2::new(x, y + 1.);
            let z = Vec2::new(x + width - 6., y + 28.);
            let corners = [a, Vec2::new(z.x, a.y), z, Vec2::new(a.x, z.y)];
            for i in 0..4 {
                cx.frame
                    .lines
                    .push((corners[i], corners[(i + 1) % 4], 1., edge));
            }
            cx.frame.labels.push((
                Vec2::new(x + 5., y + 5.),
                label.into(),
                if hover {
                    [1.; 4]
                } else if active {
                    [0.35, 0.85, 1., 1.]
                } else {
                    [0.74, 0.78, 0.85, 1.]
                },
            ));
            x += width;
            hover && cx.pressed
        };
        let selected = cx
            .editor
            .selected
            .as_ref()
            .and_then(|id| cx.scene.inspect(id))
            .is_some_and(|e| {
                ["Occlusion", "OccluderBox", "OccluderQuad"]
                    .iter()
                    .any(|k| e.components.contains_key(*k))
            });
        if (self.job.is_none() || !compact)
            && button(if self.menu { "Scene -" } else { "Scene +" }, self.menu)
        {
            self.menu = !self.menu
        }
        if let Some(job) = &self.job {
            if button("Cancel", true) {
                self.job = None;
                self.missing = None;
                self.message = "Cancelled".into();
                return;
            }
            self.message = if self.missing.is_some() {
                "Waiting for mesh".into()
            } else if self.verify {
                "Checking bake".into()
            } else if job.result.is_none() {
                "Preparing".into()
            } else {
                format!("Baking {}/{}", job.done.load(Ordering::Relaxed), job.total)
            };
        } else {
            if (selected || self.menu)
                && button(if compact { "Bake" } else { "Bake Occluders" }, true)
            {
                self.start = true;
                self.menu = false;
            }
            if self.menu
                && button(
                    if self.automatic {
                        "On save: On"
                    } else {
                        "On save: Off"
                    },
                    self.automatic,
                )
            {
                match publish(
                    &self.setting,
                    if self.automatic {
                        b"false\n"
                    } else {
                        b"true\n"
                    },
                ) {
                    Ok(()) => self.automatic = !self.automatic,
                    Err(_) => self.message = "Setting failed".into(),
                }
            }
        }
        let status = if self.stale && self.job.is_none() {
            format!("Stale  {}", self.message)
        } else {
            self.message.clone()
        };
        let status = if x + status.len() as f32 * 8. > b.x + b.width && self.stale {
            "Stale".into()
        } else {
            status
        };
        if x + status.len() as f32 * 8. >= b.x + b.width && !status.is_empty() {
            let origin = Vec2::new(b.x + 6., b.y - 82.);
            cx.frame
                .panels
                .push(Rect::new(origin, Vec2::new(b.width - 12., 30.)));
            cx.frame.labels.push((
                origin + Vec2::splat(5.),
                status
                    .chars()
                    .take(((b.width - 22.) / 9.) as usize)
                    .collect(),
                [1., 0.72, 0.28, 1.],
            ));
        } else {
            cx.frame.labels.push((
                Vec2::new(x, y + 5.),
                status,
                if self.stale {
                    [1., 0.72, 0.28, 1.]
                } else {
                    [0.5, 0.89, 0.73, 1.]
                },
            ));
        }
    }

    pub(super) fn update(
        &mut self,
        desktop: &Desktop,
        cx: &mut PresentCx<'_>,
        descriptions: &BTreeMap<String, RenderDescription>,
    ) {
        let scene = &desktop.scene;
        let path = scene.path().with_added_extension("occ");
        if self.path != path {
            if !self.path.as_os_str().is_empty() {
                self.start = false;
                self.menu = false;
            }
            self.checked = None;
            self.stale = false;
            self.path = path;
            self.setting = desktop
                .editor
                .project
                .as_ref()
                .unwrap()
                .scene_roots
                .first()
                .map(PathBuf::as_path)
                .unwrap_or_else(|| scene.path().parent().unwrap_or(Path::new(".")))
                .join("occlusion-on-save.txt");
            self.automatic = fs::read_to_string(&self.setting).is_ok_and(|s| s.trim() == "true");
            self.current = None;
            self.missing = None;
            self.stale = self.path.exists();
            self.saves = desktop.editor.scene_saves;
            self.job = None;
            self.message.clear();
        }
        let saved = self.saves != desktop.editor.scene_saves;
        self.saves = desktop.editor.scene_saves;
        let available = self.missing.as_ref().is_some_and(|name| {
            desktop
                .viewport
                .aliases
                .get(name)
                .and_then(|file| desktop.viewport.assets.get(file))
                .is_some_and(|a| cx.assets.model(a.id).is_some())
        });
        let changed = self.checked != scene.edit_revision()
            || self.hidden != desktop.editor.hidden
            || self.watched.iter().any(|(file, id, rev)| {
                desktop
                    .viewport
                    .assets
                    .get(file)
                    .is_none_or(|a| a.id != *id)
                    || cx.assets.revision(*id) != Some(*rev)
                    || cx.assets.model(*id).is_none()
            });
        if self.schedule(
            saved,
            changed,
            available,
            scene.edit_revision(),
            &desktop.editor.hidden,
        ) {
            return;
        }
        let Some(job) = &mut self.job else { return };
        if std::time::Instant::now() >= job.deadline {
            self.job = None;
            self.message = "Bake timed out".into();
            return;
        }
        if self.missing.is_some() {
            return;
        }
        if let Some(rx) = &job.result {
            let result = match rx.try_recv() {
                Ok(v) => v,
                Err(mpsc::TryRecvError::Empty) => return,
                Err(_) => Err("Bake interrupted"),
            };
            self.job = None;
            match result {
                Ok(mut product) => {
                    if let Some(bytes) = product.bytes.take()
                        && publish(&self.path, &bytes).is_err()
                    {
                        self.message = "Write failed".into();
                        return;
                    }
                    self.message = format!("{} faces", product.walls.faces().len());
                    self.current = Some(product);
                    self.stale = false;
                }
                Err(msg) => self.message = msg.into(),
            }
            return;
        }
        let Ok(bytes) = scene.encode() else {
            self.fail("Invalid scene");
            return;
        };
        if fs::read(scene.path()).as_deref().ok() != Some(bytes.as_slice()) {
            self.fail("Save scene first");
            return;
        }
        if !self.hidden.is_empty() {
            self.fail("Unhide session nodes");
            return;
        }
        self.watched.clear();
        let mut inputs = Vec::new();
        for id in scene.ids() {
            let Some(e) = scene.world_entity(&id) else {
                continue;
            };
            let only = flag(&e, "occluder_only");
            let mesh = flag(&e, "static_mesh") || only;
            let proxy = e.components.contains_key("OccluderBox")
                || e.components.contains_key("OccluderQuad");
            if !(mesh || proxy || flag(&e, "ignore_occlusion")) || !desktop.editor.visible(&id) {
                continue;
            }
            let d = descriptions.get(&id);
            if d.and_then(|d| d.tint).is_some_and(|t| t[3] < 1.) {
                if only {
                    self.fail("Transparent source");
                    return;
                }
                if !flag(&e, "ignore_occlusion") {
                    continue;
                }
                inputs.push(Source {
                    id,
                    entity: e,
                    model: None,
                    cube: false,
                    proxy: false,
                });
                continue;
            }
            let mut model = None;
            let mut cube = false;
            if mesh {
                if let Some(name) = d.and_then(|d| d.model.as_ref()) {
                    let Some((file, asset, rev, m)) =
                        desktop.viewport.aliases.get(name).and_then(|file| {
                            let a = desktop.viewport.assets.get(file)?;
                            Some((
                                file,
                                a,
                                cx.assets.revision(a.id)?,
                                cx.assets.model_snapshot(a.id)?,
                            ))
                        })
                    else {
                        self.missing = Some(name.clone());
                        if self.verify {
                            self.fail("Mesh unavailable");
                        }
                        return;
                    };
                    self.watched.push((file.clone(), asset.id, rev));
                    model = Some(m);
                } else {
                    cube = !surface_only(&e)
                        && !d.is_some_and(|d| d.light.is_some() && d.tint.is_none());
                }
            }
            inputs.push(Source {
                id,
                entity: e,
                model,
                cube,
                proxy,
            });
        }
        let Ok(resolved) = amper_edit::occlusion_inputs(scene.as_ref()) else {
            self.fail("Invalid scene");
            return;
        };
        job.launch(inputs, resolved, self.path.clone(), !self.verify);
    }

    fn fail(&mut self, message: &str) {
        self.job = None;
        self.message = message.into();
    }

    pub(super) fn pending(&self, saves: u64) -> bool {
        self.start || self.job.is_some() || (self.automatic && self.saves != saves)
    }

    pub(super) fn closing_result(&self) -> Result<(), String> {
        if self.valid().is_some() {
            Ok(())
        } else {
            Err(format!("Occlusion: {}", self.message))
        }
    }

    pub(super) fn only(&self, id: &str) -> bool {
        !self.stale
            && self
                .current
                .as_ref()
                .is_some_and(|p| p.sources.only.contains(id))
    }
    pub(super) fn valid(&self) -> Option<&Occluders> {
        self.current
            .as_ref()
            .filter(|_| !self.stale)
            .map(|p| &p.walls)
    }
}

#[cfg(test)]
#[test]
fn occlusion_bake_invalidates_and_recovers_on_save() -> Result<(), Error> {
    use amper_client::headless::{Gpu, Headless, HeadlessConfig};
    let base = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../.scratch");
    fs::create_dir_all(&base)?;
    let root = tempfile::tempdir_in(base)?;
    let path = root.path().join("scene.json");
    let mut scene = JsonScene::new(path.clone(), Default::default());
    let mut entity = amper_edit::Entity::default();
    entity.components.insert(
        "Occlusion".into(),
        Occlusion {
            static_mesh: true,
            ignore_occlusion: true,
            occluder_only: false,
        }
        .fields(),
    );
    scene
        .entities
        .entry("room".into())
        .or_default()
        .transform
        .translation
        .x = 10.;
    entity.local = true;
    scene.spawn("room/wall", entity.clone())?;
    scene.save()?;
    let project = EditorProject {
        scene_roots: vec![root.path().into()],
        asset_roots: vec![],
        prefab_dirs: vec![],
    };
    let mut host = Headless::new(
        HeadlessConfig {
            gpu: Gpu::None,
            ..Default::default()
        },
        |cx| Desktop::new(cx, project, Box::new(scene), vec![]),
    )?;
    let bake = host.game().viewport.bake.clone();
    bake.borrow_mut().start = true;
    for _ in 0..500 {
        host.try_step()?;
        if bake.borrow().job.is_none() {
            break;
        }
        // wall-clock: bound the asynchronous bake test.
        std::thread::sleep(std::time::Duration::from_millis(2));
    }
    assert_eq!(bake.borrow().valid().unwrap().faces().len(), 6);
    let output = path.with_added_extension("occ");
    let original = fs::read(&output)?;
    let runtime = amper_render::occlusion::SceneBake::load(
        &amper_edit::occlusion_inputs(host.game().scene.as_ref())?,
        &original,
        |_| None,
    )?;
    assert_eq!(
        runtime.mode("room/wall"),
        amper_render::OcclusionMode::Ignore
    );
    let mut frame = amper_render::Scene::default();
    runtime.apply(&mut frame);
    assert_eq!(frame.occluders.faces().len(), 6);
    assert!(
        frame
            .occluders
            .faces()
            .iter()
            .flat_map(|f| f.vertices())
            .all(|v| v.x > 9.)
    );
    entity.transform.translation.x += 1.;
    host.game().scene.apply("room/wall", entity)?;
    host.step(1);
    assert!(bake.borrow().stale && bake.borrow().valid().is_none());
    bake.borrow_mut().start = true;
    host.step(1);
    assert!(bake.borrow_mut().job.take().is_some());
    host.step(1);
    assert_eq!(fs::read(&output)?, original);
    bake.borrow_mut().automatic = true;
    host.game().finish_close(true)?;
    assert!(host.game().closing_bake);
    assert!(!host.game().quit);
    assert!(
        amper_render::occlusion::SceneBake::load(
            &amper_edit::occlusion_inputs(host.game().scene.as_ref())?,
            &original,
            |_| None
        )
        .is_err()
    );

    for _ in 0..500 {
        host.try_step()?;
        if bake.borrow().job.is_none() {
            break;
        }
        // wall-clock: bound the asynchronous bake test.
        std::thread::sleep(std::time::Duration::from_millis(2));
    }
    assert!(host.game().quit);
    assert!(!bake.borrow().stale);
    assert_ne!(fs::read(output)?, original);
    Ok(())
}

#[test]
fn occlusion_write_survives_delayed_model_availability() {
    let mut bake = Bake {
        automatic: true,
        ..Default::default()
    };
    let hidden = BTreeSet::new();
    assert!(bake.schedule(true, true, false, Some(1), &hidden));
    let job = bake.job.as_ref().unwrap();
    let cancelled = job.stop.clone();
    let deadline = job.deadline;
    bake.missing = Some("wall.glb".into());
    for _ in 0..4 {
        assert!(!bake.schedule(false, false, false, Some(1), &hidden));
        assert!(bake.missing.is_some());
    }
    assert!(!bake.schedule(false, false, true, Some(1), &hidden));
    assert!(bake.missing.is_none());
    assert_eq!(bake.job.as_ref().unwrap().deadline, deadline);
    assert!(!cancelled.load(Ordering::Relaxed));
    assert!(!bake.verify);
    assert!(!bake.schedule(false, true, false, Some(2), &hidden));
    assert!(cancelled.load(Ordering::Relaxed));
    assert!(bake.schedule(true, false, false, Some(2), &hidden));
    assert!(bake.job.is_some() && !bake.verify);
}
