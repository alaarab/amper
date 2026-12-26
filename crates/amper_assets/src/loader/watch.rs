use std::{
    collections::BTreeSet,
    path::{Path, PathBuf},
    sync::mpsc,
};

use amper_client_core::Error;
use notify::{Event, RecommendedWatcher, RecursiveMode, Watcher};

use super::{AssetEvent, Assets, ModelId, Slot};
use crate::io::{default_sidecar, is_pack};

pub(super) struct FileWatcher {
    #[cfg(debug_assertions)]
    live: Option<Live>,
    #[cfg(debug_assertions)]
    extra: Option<RecommendedWatcher>,
    #[cfg(debug_assertions)]
    sender: mpsc::Sender<notify::Result<Event>>,
    watcher: RecommendedWatcher,
    events: mpsc::Receiver<notify::Result<Event>>,
}

#[cfg(debug_assertions)]
#[derive(Default)]
struct Live {
    writes: std::collections::BTreeMap<PathBuf, Vec<u8>>,
    pending: std::collections::BTreeMap<PathBuf, std::time::Instant>,
    data: BTreeSet<PathBuf>,
    dependents: std::collections::BTreeMap<PathBuf, BTreeSet<PathBuf>>,
}

#[cfg(debug_assertions)]
impl Live {
    // A batch can contain both a resource and its input, and references can cycle.
    fn affected(&self, paths: &BTreeSet<PathBuf>) -> Vec<PathBuf> {
        // Reverse postorder delivers inputs before consumers in a DAG. A cycle
        // still visits each subscriber once. Keep deep graphs off the call stack.
        let mut visited = BTreeSet::new();
        let mut stack: Vec<_> = paths.iter().map(|path| (path, false)).collect();
        let mut ordered = Vec::new();
        while let Some((path, done)) = stack.pop() {
            if done {
                if self.data.contains(path) {
                    ordered.push(path.clone());
                }
            } else if visited.insert(path) {
                stack.push((path, true));
                if let Some(parents) = self.dependents.get(path) {
                    stack.extend(parents.iter().map(|parent| (parent, false)));
                }
            }
        }
        ordered.reverse();
        ordered
    }

    fn echo(&mut self, path: &Path, bytes: Option<&[u8]>) -> bool {
        if let Some(saved) = self.writes.get(path) {
            if Some(saved.as_slice()) == bytes {
                return true;
            }
            self.writes.remove(path);
        }
        false
    }
}

impl Assets {
    /// Ignore repeated notifications for these exact bytes until an external edit.
    #[cfg(debug_assertions)]
    pub fn note_data_write(&mut self, path: &Path, bytes: Vec<u8>) -> std::io::Result<()> {
        if let Some(live) = self.watcher.as_mut().and_then(|w| w.live.as_mut()) {
            let path = std::path::absolute(path)?;
            if live.data.contains(&path) {
                live.writes.insert(path, bytes);
            }
        }
        Ok(())
    }

    /// Off by default. Wait for 100 ms of quiet per path, or 25 ms for WGSL.
    /// Enables debounced model and data reloads on the shared recursive watcher.
    #[cfg(debug_assertions)]
    pub fn watch_assets(&mut self, root: impl AsRef<Path>) -> Result<(), Error> {
        self.watch(root)?;
        self.watcher
            .as_mut()
            .unwrap()
            .live
            .get_or_insert_with(Live::default);
        Ok(())
    }

    /// Call [Self::watch_assets] first. Paths resolve against the working directory.
    /// Repeated subscriptions to the same absolute path share one entry. Load the
    /// initial value separately.
    /// Subscribe to a tuning file inside a watched tree. The client delivers its
    /// new contents to Game::reload_data before simulation.
    #[cfg(debug_assertions)]
    pub fn watch_data(&mut self, path: impl AsRef<Path>) -> Result<(), Error> {
        let live = self
            .watcher
            .as_mut()
            .and_then(|w| w.live.as_mut())
            .ok_or("call watch_assets first")?;
        live.data.insert(std::path::absolute(path)?);
        Ok(())
    }

    /// Subscribe to a data file and replace its inputs after a successful parse.
    /// Paths are relative to the working directory and must lie in watched trees.
    /// A changed input delivers DataChanged for each transitive subscriber once per batch.
    #[cfg(debug_assertions)]
    pub fn watch_data_inputs(
        &mut self,
        path: impl AsRef<Path>,
        inputs: impl IntoIterator<Item = impl AsRef<Path>>,
    ) -> Result<(), Error> {
        let path = std::path::absolute(path)?;
        let inputs = inputs
            .into_iter()
            .map(std::path::absolute)
            .collect::<std::io::Result<Vec<_>>>()?;
        let live = self
            .watcher
            .as_mut()
            .and_then(|w| w.live.as_mut())
            .ok_or("call watch_assets first")?;
        live.data.insert(path.clone());
        live.dependents.retain(|_, parents| {
            parents.remove(&path);
            !parents.is_empty()
        });
        for input in inputs {
            live.dependents
                .entry(input)
                .or_default()
                .insert(path.clone());
        }
        Ok(())
    }

    /// Replace the editor's supplemental directory watches without disturbing
    /// recursive project watches. Install the new set before dropping the old one.
    #[cfg(debug_assertions)]
    pub fn replace_input_directories(&mut self, dirs: &BTreeSet<PathBuf>) -> Result<(), Error> {
        let watch = self.watcher.as_mut().ok_or("call watch_assets first")?;
        if dirs.is_empty() {
            watch.extra = None;
            return Ok(());
        }
        let sender = watch.sender.clone();
        let mut extra = notify::recommended_watcher(move |event| {
            let _ = sender.send(event);
        })?;
        for dir in dirs {
            extra.watch(dir, RecursiveMode::NonRecursive)?;
        }
        watch.extra = Some(extra);
        Ok(())
    }

    /// Whether debounced reloads are enabled. Calling [Self::watch] alone leaves this false.
    #[cfg(debug_assertions)]
    pub fn watching_assets(&self) -> bool {
        self.watcher.as_ref().is_some_and(|w| w.live.is_some())
    }

    /// Watches a directory recursively. Model and dependency changes reload behind their current id.
    pub fn watch(&mut self, root: impl AsRef<Path>) -> Result<(), Error> {
        if self.watcher.is_none() {
            let (send, events) = mpsc::channel();
            #[cfg(debug_assertions)]
            let sender = send.clone();
            let watcher = notify::recommended_watcher(move |event| {
                let _ = send.send(event);
            })?;
            self.watcher = Some(FileWatcher {
                #[cfg(debug_assertions)]
                extra: None,
                #[cfg(debug_assertions)]
                sender,
                watcher,
                events,
                #[cfg(debug_assertions)]
                live: None,
            });
        }
        self.watcher
            .as_mut()
            .expect("watcher has been initialized")
            .watcher
            .watch(&std::path::absolute(root)?, RecursiveMode::Recursive)?;
        Ok(())
    }

    pub(super) fn poll_watch(&mut self, on_event: &mut impl FnMut(AssetEvent)) {
        let Some(watch) = &mut self.watcher else {
            return;
        };
        let mut paths = BTreeSet::new();
        for result in watch.events.try_iter() {
            match result {
                Ok(event) if !event.kind.is_access() => {
                    paths.extend(
                        event
                            .paths
                            .into_iter()
                            .filter_map(|p| std::path::absolute(p).ok()),
                    );
                }
                Ok(_) => {}
                Err(error) => on_event(AssetEvent::WatchError(error.to_string())),
            }
        }
        #[cfg(debug_assertions)]
        if let Some(live) = &mut watch.live {
            if paths.is_empty() && live.pending.is_empty() {
                return;
            }
            #[allow(
                clippy::disallowed_methods,
                reason = "editor saves settle in real time even when simulation is paused"
            )]
            let now = std::time::Instant::now();
            for path in std::mem::take(&mut paths) {
                live.pending.insert(path, now);
            }
            let mut pending = std::mem::take(&mut live.pending);
            pending.retain(|path, last| {
                // WGSL compiles behind the last valid program. Spend the
                // latency budget on compilation instead of waiting on disk.
                let quiet_ms = if path.extension().is_some_and(|ext| ext == "wgsl") {
                    25
                } else {
                    100
                };
                if now.duration_since(*last) < std::time::Duration::from_millis(quiet_ms) {
                    return true;
                }
                if live.writes.contains_key(path)
                    && live.echo(path, std::fs::read(path).ok().as_deref())
                {
                    return false;
                }
                paths.insert(path.clone());
                false
            });
            live.pending = pending;
            for path in live.affected(&paths) {
                on_event(AssetEvent::DataChanged(path));
            }
        }
        if paths.is_empty() {
            return;
        }
        for path in changed_notifications(&self.slots, &paths) {
            on_event(AssetEvent::FileChanged(path));
        }
        for id in changed_models(&self.slots, &paths) {
            if let Err(error) = self.reload(id) {
                on_event(AssetEvent::Failed {
                    id,
                    error: error.to_string(),
                });
            }
        }
    }
}

/// Every file the loader reads for this slot: its source, its explicit or derived sidecar, and
/// any dependencies a completed or failed read recorded.
fn slot_paths(slot: &Slot) -> Vec<PathBuf> {
    let mut paths = vec![slot.path.as_path().to_owned()];
    if let Some(sidecar) = &slot.sidecar {
        paths.push(sidecar.as_path().to_owned());
    } else if !is_pack(slot.path.as_path()) {
        paths.push(default_sidecar(slot.path.as_path()));
    }
    paths.extend(slot.dependencies.iter().cloned());
    paths
}

fn absolute_owned_paths<'a>(slots: impl Iterator<Item = &'a Slot>) -> BTreeSet<PathBuf> {
    slots
        .flat_map(slot_paths)
        .filter_map(|path| std::path::absolute(path).ok())
        .collect()
}

/// Filters changed files to the ones a slot still cares about. A file that only a
/// never-requested reservation owns stays silent; unrelated files and files shared with a
/// requested model are reported.
fn changed_notifications(slots: &[Slot], paths: &BTreeSet<PathBuf>) -> Vec<PathBuf> {
    let requested = absolute_owned_paths(slots.iter().filter(|slot| slot.requested > 0));
    let reserved = absolute_owned_paths(slots.iter().filter(|slot| slot.requested == 0));
    paths
        .iter()
        .filter(|path| !reserved.contains(*path) || requested.contains(*path))
        .cloned()
        .collect()
}

fn changed_models(slots: &[Slot], paths: &BTreeSet<PathBuf>) -> Vec<ModelId> {
    slots
        .iter()
        .enumerate()
        // Reserved models load when the game asks for them.
        .filter(|(_, slot)| slot.requested > 0)
        .filter(|(_, slot)| {
            slot_paths(slot)
                .iter()
                .filter_map(|path| std::path::absolute(path).ok())
                .any(|path| paths.contains(&path))
        })
        .map(|(index, _)| ModelId(index as u32))
        .collect()
}

impl Slot {
    pub(super) fn update_dependencies(&mut self, dependencies: Vec<PathBuf>, succeeded: bool) {
        if succeeded {
            self.dependencies = dependencies;
        } else {
            for path in dependencies {
                if !self.dependencies.contains(&path) {
                    self.dependencies.push(path);
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::loader::Message;
    use amper_client_core::DataPath;

    fn slot(path: PathBuf, requested: u64) -> Slot {
        Slot {
            path: DataPath::new(path),
            sidecar: None,
            superseded: None,
            requested,
            unloaded_through: 0,
            published: 0,
            provisional: false,
            model: None,
            complete: false,
            published_source: None,
            released: false,
            recovered: 0,
            recovering: false,
            samples: Vec::new(),
            error: None,
            progress: Default::default(),
            dependencies: Vec::new(),
        }
    }

    #[test]
    fn pixel_recovery_keeps_the_configured_sources_watch_list() {
        use crate::{Mip, Model, Texture, TextureFormat, TextureUsage};
        use std::sync::mpsc;

        let root = std::env::current_dir()
            .unwrap()
            .join(".scratch/watch-recovery");
        let old_source = root.join("old.zpak");
        let old_sidecar = root.join("old.anim.json");
        let old_texture = root.join("old_texture.png");
        let new_source = root.join("new.zpak");
        let new_sidecar = root.join("new.anim.json");
        let new_texture = root.join("new_texture.png");

        let model = Model {
            textures: vec![Texture {
                name: "paint".into(),
                usage: TextureUsage::Data,
                format: TextureFormat::Rgba8,
                mips: vec![Mip {
                    width: 4,
                    height: 4,
                    bytes: vec![7; 64],
                }],
            }],
            ..Model::default()
        };

        let mut assets = Assets::default();
        let id = assets
            .reserve_path(
                DataPath::new(old_source.clone()),
                Some(DataPath::new(old_sidecar.clone())),
                false,
            )
            .unwrap();
        let (jobs, queued) = mpsc::channel();
        assets.worker = Some(jobs);

        // Publish the old source, then release its pixels for a cold renderer.
        assets.slots[id.0 as usize].requested = 1;
        complete(
            &mut assets,
            Message::Done {
                id,
                revision: 1,
                path: DataPath::new(old_source.clone()),
                sidecar: Some(DataPath::new(old_sidecar.clone())),
                recovery: false,
                backlog_bytes: 0,
                result: Ok(model),
                dependencies: vec![old_texture.clone()],
            },
        );
        assert!(assets.model_complete(id));
        assets.release_pixels(id);
        assert!(assets.pixels_released(id));
        assert_eq!(
            assets.slots[id.0 as usize].dependencies.as_slice(),
            std::slice::from_ref(&old_texture)
        );

        // Replace it with a source that fails. The failure records the new source's files.
        assets
            .replace_source(
                id,
                DataPath::new(new_source.clone()),
                Some(DataPath::new(new_sidecar.clone())),
                false,
            )
            .unwrap();
        let job = queued.try_recv().expect("the replacement queued no job");
        assert_eq!((job.revision, job.recovery), (2, false));
        complete(
            &mut assets,
            Message::Done {
                id,
                revision: 2,
                path: DataPath::new(new_source.clone()),
                sidecar: Some(DataPath::new(new_sidecar.clone())),
                recovery: false,
                backlog_bytes: 0,
                result: Err("replacement is missing".into()),
                dependencies: vec![new_texture.clone()],
            },
        );
        assert!(assets.error(id).is_some());
        assert_eq!(
            assets.slots[id.0 as usize].dependencies.as_slice(),
            std::slice::from_ref(&new_texture)
        );

        // Pixel recovery reads the published source, not the failed replacement.
        assets.reload_released(id).unwrap();
        let job = queued.try_recv().expect("recovery queued no job");
        assert_eq!((job.revision, job.recovery), (3, true));
        assert_eq!(job.path.as_path(), old_source.as_path());
        assert_eq!(
            job.sidecar.as_ref().map(|sidecar| sidecar.as_path()),
            Some(old_sidecar.as_path())
        );
        complete(
            &mut assets,
            Message::Done {
                id,
                revision: 3,
                path: DataPath::new(old_source.clone()),
                sidecar: Some(DataPath::new(old_sidecar.clone())),
                recovery: true,
                backlog_bytes: 0,
                result: Ok(Model::default()),
                dependencies: vec![old_texture.clone()],
            },
        );
        assert!(!assets.pixels_released(id));
        assert_eq!(assets.error(id), None);
        assert_eq!(
            assets.slots[id.0 as usize].dependencies.as_slice(),
            std::slice::from_ref(&new_texture),
            "recovery overwrote the configured source's watch list"
        );

        let triggered = |path: PathBuf| changed_models(&assets.slots, &BTreeSet::from([path]));
        for old in [&old_source, &old_sidecar, &old_texture] {
            assert!(
                triggered(old.clone()).is_empty(),
                "{} still reloads the failed replacement",
                old.display()
            );
        }
        for new in [&new_source, &new_sidecar, &new_texture] {
            assert_eq!(
                triggered(new.clone()),
                [ModelId(id.0)],
                "{} does not reload the configured source",
                new.display()
            );
        }
    }

    fn complete(assets: &mut Assets, done: Message) {
        assets.send.send(done).unwrap();
        assets.poll(|_| {});
    }

    #[test]
    fn reserved_derived_sidecars_are_silent_but_shared_and_unrelated_paths_report() {
        let root = std::env::current_dir()
            .unwrap()
            .join(".scratch/watch-filter");
        let slots = [
            slot(root.join("rig.glb"), 0),
            slot(root.join("unit.glb"), 1),
            slot(root.join("shared.glb"), 0),
            slot(root.join("shared.glb"), 1),
        ];
        let paths = BTreeSet::from([
            root.join("rig.glb"),
            root.join("rig.anim.json"),
            root.join("unit.anim.json"),
            root.join("shared.glb"),
            root.join("other.txt"),
        ]);

        let notifications = changed_notifications(&slots, &paths);
        assert!(!notifications.contains(&root.join("rig.glb")));
        assert!(!notifications.contains(&root.join("rig.anim.json")));
        assert!(notifications.contains(&root.join("unit.anim.json")));
        assert!(notifications.contains(&root.join("shared.glb")));
        assert!(notifications.contains(&root.join("other.txt")));

        let changed = changed_models(&slots, &paths);
        assert_eq!(changed, [ModelId(1), ModelId(3)]);
    }
}

#[cfg(all(test, debug_assertions))]
#[test]
fn save_echo_preserves_external_changes() {
    let mut live = Live::default();
    let path = Path::new("scene");
    live.writes.insert(path.into(), b"local".to_vec());
    assert!(live.echo(path, Some(b"local")));
    assert!(live.echo(path, Some(b"local")));
    assert!(!live.echo(Path::new("other"), Some(b"local")));
    assert!(!live.echo(path, Some(b"remote")));
    assert!(!live.echo(path, Some(b"local")));
}

#[cfg(all(test, debug_assertions))]
#[test]
fn debounce_delivers_external_replacement_after_save() -> Result<(), Error> {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../.scratch");
    std::fs::create_dir_all(&root)?;
    let root = root.canonicalize()?;
    let path = root.join(format!("echo-{}.json", std::process::id()));
    let mut assets = Assets::default();
    assets.watch_assets(&root)?;
    assets.watch_data(&path)?;
    // Feed deterministic events and advance the recorded quiet interval.
    let (tx, rx) = mpsc::channel();
    assets.watcher.as_mut().unwrap().events = rx;
    assets.note_data_write(&path, b"own".to_vec())?;
    for (bytes, expected) in [("own", false), ("own", false), ("external", true)] {
        std::fs::write(&path, bytes)?;
        tx.send(Ok(Event::new(notify::EventKind::Any).add_path(path.clone())))?;
        let mut delivered = false;
        assets.poll_watch(&mut |e| assert!(!matches!(e, AssetEvent::DataChanged(_))));
        let live = assets.watcher.as_mut().unwrap().live.as_mut().unwrap();
        *live.pending.get_mut(&path).unwrap() -= std::time::Duration::from_millis(101);
        assets.poll_watch(&mut |e| {
            if let AssetEvent::DataChanged(p) = e {
                assert_eq!(p, path);
                delivered = true
            }
        });
        assert_eq!(delivered, expected);
    }
    std::fs::remove_file(path)?;
    Ok(())
}

#[cfg(all(test, debug_assertions))]
#[test]
fn dependent_data_handles_cycles_and_replaced_inputs() -> Result<(), Error> {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../.scratch");
    std::fs::create_dir_all(&root)?;
    let root = root.canonicalize()?;
    let mut assets = Assets::default();
    assets.watch_assets(&root)?;
    let scene = root.join("scene.json");
    let prefab = root.join("tree.prefab");
    let mesh = root.join("tree.glb");
    assets.watch_data_inputs(&scene, [&prefab])?;
    assets.watch_data_inputs(&prefab, [&scene, &mesh])?;
    let changed = BTreeSet::from([mesh.clone()]);
    let affected = |assets: &Assets| {
        assets
            .watcher
            .as_ref()
            .unwrap()
            .live
            .as_ref()
            .unwrap()
            .affected(&changed)
    };
    assert_eq!(affected(&assets), [prefab.clone(), scene.clone()]);
    assets.watch_data_inputs(&prefab, [&mesh])?;
    assets.watch_data(&mesh)?;
    assert_eq!(
        affected(&assets),
        [mesh.clone(), prefab.clone(), scene.clone()]
    );
    assets.watch_data_inputs(&prefab, [&scene])?;
    assert_eq!(affected(&assets), [mesh]);
    Ok(())
}
