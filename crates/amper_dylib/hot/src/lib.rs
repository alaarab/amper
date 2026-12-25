//! Trusted native development plugins. See the hot reload chapter for the ABI.
#![cfg(not(target_arch = "wasm32"))]
#![allow(unsafe_code, clippy::disallowed_methods, clippy::disallowed_types)]
use std::{
    collections::BTreeMap,
    sync::{Arc, Mutex},
};
use std::{
    fs,
    io::{self, Read},
    path::Path,
    process::Command,
    sync::mpsc::{self, Receiver},
    thread,
    time::{Duration, Instant},
};
use tempfile::TempDir;
#[path = "../../../../examples/hot/src/api.rs"]
pub mod api;
mod editor;
mod game;
use game::Gameplay;
pub use game::{RigState, Visual};

#[repr(C)]
#[derive(Default, Clone, Copy)]
pub struct Instance {
    pub position: [f32; 3],
    pub offset: [f32; 3],
    pub memory: [u8; 32],
    pub id_hash: u64,
    pub components: u32,
}
struct Candidate {
    stamp: Result<u64, String>,
    result: io::Result<Module>,
}
type Inbox = Arc<Mutex<Option<Candidate>>>;
struct Backup {
    module: Module,
}

// Input is the previous serialized state. Output is a fresh snapshot and a HUD string.
type Step = unsafe extern "C" fn(
    *const u8,
    usize,
    f32,
    i32,
    *mut u8,
    usize,
    *mut u8,
    usize,
    *mut api::Api,
) -> i32;

struct Module {
    step: Step,
    // Field order matters on Windows. Unload before deleting the shadow copy.
    _library: libloading::Library,
    _dir: TempDir,
}

impl Module {
    fn load(path: &Path) -> io::Result<Self> {
        let dir = tempfile::tempdir()?;
        let copy = dir.path().join(path.file_name().unwrap());
        fs::copy(path, &copy)?;
        // SAFETY: explicitly opted-in local project implementing the v2 contract.
        // The function pointer never escapes the owning library.
        unsafe {
            let library = libloading::Library::new(copy).map_err(io::Error::other)?;
            let descriptor = library
                .get::<unsafe extern "C" fn() -> u64>(b"amper_abi_v2")
                .map_err(io::Error::other)?;
            if descriptor() != api::descriptor() {
                return Err(io::Error::other("Incompatible gameplay packet layout"));
            }
            let step = *library
                .get::<Step>(b"amper_step_v2")
                .map_err(io::Error::other)?;
            Ok(Self {
                step,
                _library: library,
                _dir: dir,
            })
        }
    }
}

fn baseline() -> bool {
    cfg!(test) && std::env::var_os("AMPER_OLD").is_some()
}

fn build(root: &Path, target: &Path, stop: &Receiver<()>) -> io::Result<Module> {
    let start = Instant::now();
    let mut log = tempfile::tempfile()?;
    let mut command = Command::new("cargo");
    if !baseline() {
        // The editor may itself have been built under a non-incremental CI wrapper.
        command
            .env("CARGO_INCREMENTAL", "1")
            .env("SCCACHE_ALLOW_INCREMENTAL", "1")
            .env("CARGO_PROFILE_DEV_DEBUG", "0");
    }
    let mut child = command
        .current_dir(root)
        .args([
            "build",
            "--lib",
            "--quiet",
            "--message-format=short",
            "--target-dir",
        ])
        .arg(target)
        .stderr(log.try_clone()?)
        .spawn()?;
    for _ in 0..60000 {
        if start.elapsed() >= Duration::from_secs(120) {
            break;
        }
        if let Some(status) = child.try_wait()? {
            if !status.success() {
                use io::Seek;
                log.rewind()?;
                let mut why = String::new();
                log.take(16384).read_to_string(&mut why)?;
                eprintln!("{why}");
                return Err(io::Error::other(
                    why.lines()
                        .find(|s| s.contains("error"))
                        .unwrap_or("Cargo failed")
                        .to_owned(),
                ));
            }
            let compiled = Instant::now();
            let result = Module::load(&target.join("debug").join(
                std::env::consts::DLL_PREFIX.to_owned() + "hot_game" + std::env::consts::DLL_SUFFIX,
            ));
            if std::env::var_os("AMPER_HOT_PROFILE").is_some() {
                eprintln!(
                    "hot cargo={} load={} us",
                    (compiled - start).as_micros(),
                    compiled.elapsed().as_micros()
                );
            }
            return result;
        }
        if stop.recv_timeout(Duration::from_millis(if baseline() { 20 } else { 2 }))
            != Err(mpsc::RecvTimeoutError::Timeout)
        {
            break;
        }
    }
    let _ = child.kill();
    let _ = child.wait();
    Err(io::Error::other(
        "Cargo cancelled or timed out after 120 seconds",
    ))
}

fn snapshot(root: &Path) -> io::Result<u64> {
    use std::hash::{DefaultHasher, Hash, Hasher};
    fn visit(path: &Path, h: &mut DefaultHasher) -> io::Result<()> {
        let mut entries = fs::read_dir(path)?.collect::<Result<Vec<_>, _>>()?;
        entries.sort_by_key(|e| e.file_name());
        for e in entries {
            let kind = e.file_type()?;
            if kind.is_dir() {
                visit(&e.path(), h)?
            } else if kind.is_file() {
                e.path().hash(h);
                fs::read(e.path())?.hash(h)
            }
        }
        Ok(())
    }
    let mut hash = DefaultHasher::new();
    fs::read(root.join("Cargo.toml"))?.hash(&mut hash);
    visit(&root.join("src"), &mut hash)?;
    Ok(hash.finish())
}

/// Call frame once per display frame. Pass zero dt to validate without advancing.
pub struct Reload {
    frame_edits: BTreeMap<String, amper_edit::Transform>,
    removed: std::collections::BTreeSet<String>,
    last_edit: Option<(std::path::PathBuf, u64)>,
    edit_error: Option<String>,
    document: amper_edit::Document,
    physical: amper_edit::Document,
    game: Gameplay,
    actions: BTreeMap<u64, [f32; 5]>,
    root: std::path::PathBuf,
    backup: Option<Backup>,
    updates: Inbox,
    instances: BTreeMap<String, Instance>,
    reset_stamp: Option<u64>,
    revision: u64,
    _stop: mpsc::Sender<()>,
    active: Option<Module>,
    state: Vec<u8>,
    next: Vec<u8>,
    pub hud: String,
    pub error: Option<String>,
    pub generation: u64,
    pub swapped: Option<Instant>,
}
impl Reload {
    /// Only watch trusted code. The plugin must obey the unsafe ABI in examples/hot.
    ///
    /// # Safety
    /// All versions must implement amper_step_v2 exactly, respect buffer lengths,
    /// never retain references and be safe to unload after returning.
    pub unsafe fn watch(root: &Path) -> io::Result<Self> {
        let root = root.canonicalize()?;
        let target = tempfile::tempdir()?;
        let updates = Inbox::default();
        let source = root.clone();
        let tx = updates.clone();
        let (stop, rx) = mpsc::channel();
        thread::Builder::new()
            .name("amper-hot".into())
            .spawn(move || {
                let mut last = None;
                loop {
                    let stamp = snapshot(&root).map_err(|e| e.to_string());
                    if last.as_ref() != Some(&stamp) {
                        *tx.lock().unwrap() = None;
                        if rx.recv_timeout(Duration::from_millis(if baseline() { 55 } else { 6 }))
                            != Err(mpsc::RecvTimeoutError::Timeout)
                        {
                            break;
                        }
                        if snapshot(&root).map_err(|e| e.to_string()) != stamp {
                            continue;
                        }
                        let result = stamp
                            .clone()
                            .map_err(io::Error::other)
                            .and_then(|_| build(&root, target.path(), &rx));
                        if snapshot(&root).map_err(|e| e.to_string()) == stamp {
                            last = Some(stamp.clone());
                            *tx.lock().unwrap() = Some(Candidate { stamp, result });
                        }
                    }
                    if rx.recv_timeout(Duration::from_millis(if baseline() { 80 } else { 10 }))
                        != Err(mpsc::RecvTimeoutError::Timeout)
                    {
                        break;
                    }
                }
            })?;
        Ok(Self {
            root: source,
            frame_edits: Default::default(),
            removed: Default::default(),
            last_edit: None,
            edit_error: None,
            document: Default::default(),
            physical: Default::default(),
            game: Gameplay::default(),
            actions: BTreeMap::new(),
            backup: None,
            updates,
            instances: BTreeMap::new(),
            reset_stamp: None,
            revision: 0,
            _stop: stop,
            active: None,
            state: vec![],
            next: vec![0; 65536],
            hud: String::new(),
            error: None,
            generation: 0,
            swapped: None,
        })
    }
    pub fn root(&self) -> &Path {
        &self.root
    }
    /// Skip unchanged editor documents when the scene adapter tracks edits.
    pub fn sync_scene(&mut self, scene: &dyn amper_edit::SceneAdapter) -> Result<(), String> {
        let revision = scene
            .edit_revision()
            .map(|rev| (scene.path().to_owned(), rev));
        if revision.is_some() && revision == self.last_edit {
            return self.edit_error.clone().map_or(Ok(()), Err);
        }
        let doc = scene
            .ids()
            .into_iter()
            .filter_map(|id| {
                let e = scene.read(&id)?;
                Some((id, e))
            })
            .collect();
        let result = self.document(doc);
        self.last_edit = revision;
        self.edit_error = result.as_ref().err().cloned();
        result
    }
    /// Refresh authored positions while retaining live memory by stable scene ID.
    pub fn scene(&mut self, entries: impl IntoIterator<Item = (String, [f32; 3])>) {
        let mut old = std::mem::take(&mut self.instances);
        for (id, position) in entries {
            let mut item = old.remove(&id).unwrap_or_default();
            item.position = position;
            item.id_hash = id.bytes().fold(0xcbf29ce484222325u64, |h, b| {
                (h ^ u64::from(b)).wrapping_mul(0x100000001b3)
            });
            self.instances.insert(id, item);
        }
        self.game
            .sync(&self.instances.values().copied().collect::<Vec<_>>());
    }
    /// Stage editor removals so delete-and-recreate gets a fresh ID only on acceptance.
    pub fn stage_removal(&mut self, id: &str) {
        self.last_edit = None;
        self.removed.insert(id.into());
    }
    /// Immediately discard a removal already committed by a custom host.
    pub fn forget(&mut self, id: &str) {
        self.last_edit = None;
        self.document.remove(id);
        self.physical.remove(id);
        if let Some(i) = self.instances.remove(id) {
            self.game.forget(i.id_hash);
        }
    }
    /// Discard all live code so an incompatible schema cannot regenerate
    /// itself while the user prepares a clean build.
    pub fn reset(&mut self) {
        self.reset_stamp = snapshot(&self.root).ok();
        self.active = None;
        self.last_edit = None;
        self.removed.clear();
        self.frame_edits.clear();
        self.document.clear();
        self.physical.clear();
        self.game = Gameplay::default();
        self.generation = 0;
        self.error = Some("Session reset. Edit and save to rebuild.".into());
        self.state.clear();
        self.instances.clear();
        self.backup = None;
        self.hud.clear();
    }
    pub fn components(&mut self, id: &str, flags: u32) {
        if let Some(i) = self.instances.get_mut(id) {
            i.components = flags;
        }
    }
    pub fn instance(&self, id: &str) -> Option<&Instance> {
        self.instances.get(id)
    }
    pub fn frame(&mut self, dt: f32, input: i32) {
        self.frame_checked(dt, input, &|_| Ok(()));
    }
    /// Check staged resource references before accepting a migration or live tick.
    pub fn frame_checked(
        &mut self,
        dt: f32,
        input: i32,
        check: &dyn Fn(&Self) -> Result<(), String>,
    ) {
        if !dt.is_finite() || dt < 0. {
            self.error = Some("Invalid frame duration".into());
            return;
        }
        let dt = dt.min(0.25);
        let update = self
            .updates
            .try_lock()
            .ok()
            .and_then(|mut slot| slot.take());
        if let Some(Candidate {
            stamp,
            result: update,
        }) = update
            && !matches!(stamp,Ok(s) if Some(s)==self.reset_stamp)
            && snapshot(&self.root).map_err(|e| e.to_string()) == stamp
        {
            let migrating = Instant::now();
            self.reset_stamp = None;
            self.revision += 1;
            match update.and_then(|m| {
                let original = (
                    self.state.clone(),
                    self.hud.clone(),
                    self.instances.clone(),
                    self.game.clone(),
                );
                if let Err(e) = self.run(&m, 0., 0, check) {
                    (self.state, self.hud, self.instances, self.game) = original;
                    return Err(e);
                }
                // Even when paused, exercise a live tick, then discard the probe.
                let paused = (dt == 0.).then(|| {
                    (
                        self.state.clone(),
                        self.hud.clone(),
                        self.instances.clone(),
                        self.game.clone(),
                    )
                });
                if let Err(e) = self.run(&m, if dt > 0. { dt } else { 1. / 60. }, input, check) {
                    (self.state, self.hud, self.instances, self.game) = original;
                    return Err(e);
                }
                if let Some(snapshot) = paused {
                    (self.state, self.hud, self.instances, self.game) = snapshot;
                }
                self.backup = self.active.take().map(|module| Backup { module });
                Ok(m)
            }) {
                Ok(m) => {
                    self.active = Some(m);
                    self.generation += 1;
                    self.swapped = Some(Instant::now());
                    if std::env::var_os("AMPER_HOT_PROFILE").is_some() {
                        eprintln!("hot migrate={} us", migrating.elapsed().as_micros());
                    }
                    self.error = None;
                    return;
                }
                Err(e) => self.error = Some(e.to_string()),
            }
        }
        if dt > 0.
            && let Some(m) = self.active.take()
        {
            if let Err(e) = self.run(&m, dt, input, check) {
                self.error = Some(e.to_string());
                // The previous module must accept the latest committed state.
                // If incompatible, leave progress frozen for the next edit.
                if let Some(backup) = self.backup.take()
                    && self.run(&backup.module, dt, input, check).is_ok()
                {
                    self.generation -= 1;
                    self.active = Some(backup.module);
                }
                return;
            }
            self.active = Some(m);
        }
    }
    fn run(
        &mut self,
        m: &Module,
        dt: f32,
        input: i32,
        check: &dyn Fn(&Self) -> Result<(), String>,
    ) -> io::Result<()> {
        let mut hud = [0; 256];
        let mut items: Vec<_> = self.instances.values().copied().collect();
        let staged = &mut self.game;
        staged.begin(&self.actions, input, dt == 0.);
        let mut api = api::Api {
            context: std::ptr::from_mut(staged).cast(),
            call: game::dispatch,
        };
        // SAFETY: live library, nonoverlapping buffers valid for the synchronous call.
        let n = unsafe {
            (m.step)(
                self.state.as_ptr(),
                self.state.len(),
                dt,
                input,
                self.next.as_mut_ptr(),
                self.next.len(),
                hud.as_mut_ptr(),
                hud.len(),
                &mut api,
            )
        };
        let bytes = self
            .next
            .get(..n as usize)
            .filter(|b| !b.is_empty())
            .ok_or_else(|| {
                staged.abort();
                io::Error::other("Game rejected state or panicked. Check migration.")
            })?;
        let text = std::str::from_utf8(&hud).map_err(|e| {
            staged.abort();
            io::Error::other(e)
        })?;
        if let Err(reason) = self.game.validate(&items).and_then(|()| check(self)) {
            self.game.abort();
            return Err(io::Error::other(reason));
        }
        // Commit point. No fallible operations after advancing the physics clock.
        self.game.finish(dt, &mut items);
        for (item, new) in self.instances.values_mut().zip(items) {
            item.offset = new.offset;
            item.memory = new.memory;
        }

        self.state.clear();
        self.state.extend_from_slice(bytes);
        self.hud.clear();
        self.hud.push_str(text.trim_end_matches('\0'));
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    pub(super) const GAME: &str = include_str!("../../../../examples/hot/src/lib.rs");
    pub(super) fn fixture() -> (TempDir, Reload) {
        let dir = tempfile::tempdir().unwrap();
        fs::create_dir(dir.path().join("src")).unwrap();
        fs::write(
            dir.path().join("Cargo.toml"),
            include_str!("../../../../examples/hot/Cargo.toml"),
        )
        .unwrap();
        fs::write(dir.path().join("src/lib.rs"), GAME).unwrap();
        fs::write(
            dir.path().join("src/api.rs"),
            include_str!("../../../../examples/hot/src/api.rs"),
        )
        .unwrap();
        // SAFETY: controlled fixture uses the example ABI.
        let mut r = unsafe { Reload::watch(dir.path()) }.unwrap();
        let arena = include_str!("../../../../examples/hot/scenes/arena.json");
        r.document(serde_json::from_str(arena).unwrap()).unwrap();
        wait(&mut r);
        for _ in 0..22 {
            r.frame(1. / 60., 16);
        }
        assert_eq!(r.sounds().collect::<Vec<_>>(), [1], "{:?}", r.error);
        assert!(r.hud.contains("Score 1"), "{:?}", r.error);
        (dir, r)
    }
    pub(super) fn wait(r: &mut Reload) {
        let before = r.revision;
        for _ in 0..1500 {
            r.frame(0., 0);
            if r.revision != before {
                return;
            }
            // wall-clock: poll backoff for the nonblocking frame API.
            thread::sleep(Duration::from_millis(10));
        }
        panic!("swap timed out");
    }
    #[test]
    fn swap_preserves_state() {
        let (dir, mut r) = fixture();
        let offset = r.instance("stage/mini").unwrap().offset;
        assert!(offset[0] > 0.8);
        let state = r.state.clone();
        // wall-clock: epoch for the diagnostic only. No elapsed time assertion.
        let start = Instant::now();
        fs::write(dir.path().join("src/lib.rs"), GAME.replace("2.5;", "0.8;")).unwrap();
        wait(&mut r);
        assert!(r.hud.contains("Speed 0.8"), "{:?}", r.error);
        assert_eq!(state, r.state);
        assert_eq!(offset, r.instance("stage/mini").unwrap().offset);
        r.scene([]);
        assert!(r.instance("stage/mini").is_none());
        eprintln!("save to swap {:?}", r.swapped.unwrap() - start);
    }
    #[test]
    fn failed_build_and_migration_keep_running() {
        let (dir, mut r) = fixture();
        for bad in [
            GAME.replace("if dt > 0. {", "if dt > 0. {return None} if dt > 0. {"),
            "broken".to_string(),
            GAME.replace("VERSION: u8 = 1", "VERSION: u8 = 2"),
        ] {
            fs::write(dir.path().join("src/lib.rs"), bad).unwrap();
            wait(&mut r);
            assert!(r.error.is_some());
            r.frame(0.01, 1);
            assert_eq!(r.generation, 1);
        }
        assert!(r.hud.contains("Score 1"));
        fs::write(dir.path().join("src/lib.rs"), GAME).unwrap();
        wait(&mut r);
        assert_eq!(r.generation, 2);
        assert!(r.error.is_none());
    }
    #[test]
    fn late_failure_rolls_back() {
        let (dir, mut r) = fixture();
        fs::write(
            dir.path().join("src/lib.rs"),
            GAME.replace("if dt > 0. {", "if dt == 0.01 {return None} if dt > 0. {"),
        )
        .unwrap();
        wait(&mut r);
        assert_eq!(r.generation, 2);
        for _ in 0..14 {
            r.frame(1. / 60., 16);
        }
        let x = r.instance("stage/mini").unwrap().offset[0];
        r.frame(0.01, 1);
        assert_eq!(r.generation, 1);
        assert_eq!(x, r.instance("stage/mini").unwrap().offset[0]);
        assert!(r.hud.contains("Score 1"));
        assert!(r.error.is_some());
    }
    #[test]
    fn reset_does_not_regenerate_old_schema() {
        let (dir, mut r) = fixture();
        r.reset();
        r.frame(0.1, 1);
        assert!(r.state.is_empty());
        fs::write(
            dir.path().join("src/lib.rs"),
            GAME.replace("VERSION: u8 = 1", "VERSION: u8 = 2"),
        )
        .unwrap();
        wait(&mut r);
        assert_eq!(r.state[0], 2);
    }
    #[test]
    fn stale_candidate_is_ignored() {
        let (_dir, mut r) = fixture();
        *r.updates.lock().unwrap() = Some(Candidate {
            stamp: Err("outdated".into()),
            result: Err(io::Error::other("obsolete")),
        });
        r.frame(0.01, 0);
        assert!(r.error.is_none());
    }
    #[test]
    fn unloads_old_modules() {
        let (dir, mut r) = fixture();
        let mut samples = Vec::new();
        #[cfg(target_os = "linux")]
        let mut initial = 0;
        let count = if baseline() { 50 } else { 200 };
        for i in 0..count {
            // wall-clock: record swap distribution for diagnostics.
            let start = Instant::now();
            let old = r.backup.as_ref().map(|b| b.module._dir.path().to_owned());
            fs::write(
                dir.path().join("src/lib.rs"),
                GAME.replace("2.5;", &format!("2.5{i:03};")),
            )
            .unwrap();
            wait(&mut r);
            assert_eq!(r.generation, i + 2, "{:?}", r.error);
            samples.push(r.swapped.unwrap() - start);
            eprintln!("hot total={} us", samples.last().unwrap().as_micros());
            r.frame(0.016, 16);
            #[cfg(target_os = "linux")]
            if i >= 9 {
                let status = fs::read_to_string("/proc/self/status").unwrap();
                let rss = status
                    .lines()
                    .find(|l| l.starts_with("VmRSS"))
                    .unwrap()
                    .split_whitespace()
                    .nth(1)
                    .unwrap()
                    .parse::<u64>()
                    .unwrap();
                if i == 9 {
                    initial = rss;
                }
                assert!(
                    rss < initial + 16384,
                    "RSS grew from {initial} to {rss} KiB"
                );
                if i == 9 || i % 50 == 49 {
                    eprintln!("swap {} RSS {rss} KiB", i + 1);
                }
            }
            assert_eq!(r.visuals().count(), 3);
            assert_eq!(r.sounds().count(), 0);
            let Some(old) = old else { continue };
            assert!(!old.exists());
            #[cfg(target_os = "linux")]
            assert!(
                !fs::read_to_string("/proc/self/maps")
                    .unwrap()
                    .contains(old.to_str().unwrap())
            );
        }
        samples.sort();
        eprintln!(
            "{count} warm swaps median {:?}, p95 {:?}",
            samples[samples.len() / 2 - 1],
            samples[samples.len() * 95 / 100 - 1]
        );
    }
    #[test]
    fn live_transform_history_preserves_motion_and_recovers_from_conflicts() {
        use amper_edit::{History, JsonScene, SceneAdapter};
        let (dir, mut r) = fixture();
        let mut scene = JsonScene::new(dir.path().join("scene.json"), r.document.clone());
        let name = "stage/mini";
        let mut history = History::default();
        let mut live = r.editor_scene(&mut scene, true);
        let original = live.read(name).unwrap();
        let mut changed = original.clone();
        changed.transform.rotation = serde_json::from_str("[0,1,0,0]").unwrap();
        changed.transform.scale.z += 1.;
        changed.transform.translation.y += 2.;
        history
            .batch(
                &mut live,
                [(name.into(), Some(changed.clone()))].into(),
                false,
            )
            .unwrap();
        let mut moved = live.read(name).unwrap();
        moved.transform.translation.x += 3.;
        let x = moved.transform.translation.x;
        live.apply(name, moved).unwrap();
        history.undo(&mut live).unwrap();
        let mut expected = original.transform;
        expected.translation.x = x;
        assert_eq!(live.read(name).unwrap().transform, expected);
        history.redo(&mut live).unwrap();
        changed.transform.translation.x = x;
        assert_eq!(live.read(name).unwrap().transform, changed.transform);
        changed.transform.translation.z += 2.;
        history
            .batch(
                &mut live,
                [(name.into(), Some(changed.clone()))].into(),
                false,
            )
            .unwrap();
        changed.transform.translation.z += 1.;
        let z = changed.transform.translation.z;
        live.apply(name, changed).unwrap();
        assert!(history.undo(&mut live).is_err());
        history.undo(&mut live).unwrap();
        expected.translation.z = z;
        assert_eq!(live.read(name).unwrap().transform, expected);
    }

    #[test]
    fn live_inspector_round_trip() {
        use amper_edit::{JsonScene, SceneAdapter, Value};
        let (dir, mut r) = fixture();
        let mut scene = JsonScene::new(dir.path().join("scene.json"), r.document.clone());
        let name = "stage/mini";
        let mut row = r.inspect(name, scene.read(name)).unwrap();
        row.components
            .get_mut("Live 102 v1")
            .unwrap()
            .get_mut("Speed % [0]")
            .unwrap()
            .value = Value::Number(55.);
        let mut history = amper_edit::History::default();
        history
            .batch(
                &mut r.editor_scene(&mut scene, true),
                [(name.into(), Some(row))].into(),
                false,
            )
            .unwrap();
        r.frame(1. / 60., 16);
        let pos = r.instance(name).unwrap().offset;
        {
            let mut live = r.editor_scene(&mut scene, true);
            history.undo(&mut live).unwrap();
            assert_eq!(
                live.read(name).unwrap().components["Live 102 v1"]["Speed % [0]"].value,
                Value::Number(100.)
            );
            history.redo(&mut live).unwrap();
            assert!(live.remove(name).is_err());
        }
        assert_eq!(r.instance(name).unwrap().offset, pos);
        assert!(
            !scene
                .read(name)
                .unwrap()
                .components
                .contains_key("Live 102 v1")
        );
        let id = r.runtime_ids().next().unwrap();
        assert!(
            r.inspect(&id, None)
                .unwrap()
                .components
                .contains_key("Live 100 v1")
        );
        fs::write(dir.path().join("src/lib.rs"), GAME.replace("2.5;", "4.;")).unwrap();
        wait(&mut r);
        assert_eq!(r.generation, 2, "{:?}", r.error);
        assert_eq!(
            r.inspect(name, scene.read(name)).unwrap().components["Live 102 v1"]["Speed % [0]"]
                .value,
            Value::Number(55.)
        );
    }
    #[test]
    fn gameplay_across_swaps() {
        let (dir, mut r) = fixture();
        let path = dir.path().join("src/lib.rs");
        let probe = r#"
        if dt>0. {
            assert!(g.query(key("Mesh")).contains(&player));
            let wall=g.query(key("Collider"))[0];
            let body=g.call(GET,request(wall,key("RigidBody.body")))?;
            assert!(std::str::from_utf8(body.payload()).ok()?.contains("Static"));
            let boundary=g.call(RAY,request(0,0).at([0.,0.1,0.]).with([1.,0.,0.]).scalar(4.))?;
            assert_eq!(boundary.entity,wall);
            g.call(PREFAB,request(wall,702))?;
            let arena=g.call(INSTANCE,request(0,702).at([30.,0.,0.]))?.entity;
            let hit=g.call(RAY,request(0,0).at([30.,0.1,0.]).with([1.,0.,0.]).scalar(4.))?;
            assert_eq!(hit.entity,arena);
            g.call(DESPAWN,request(arena,0))?;
            const KIND:Id=700;
            let version=SCHEMA;
            let size=version*2;
            g.call(REGISTER,request(0,KIND).layout(version,size))?;
            let entity=if let Some(id)=g.query(KIND).first(){
                let p=g.call(GET,request(*id,KIND))?;
                assert_eq!(p.payload(), &[9,8,0,0]);
                assert_eq!(p.version,2);
                let ev=g.call(RECEIVE,request(0,700))?;
                let stale=Id::from_le_bytes(ev.payload().try_into().ok()?);
                assert!(g.call(VALID,request(stale,0)).is_none());
                assert!(g.call(TELEPORT,request(stale,0)).is_none());
                *id
            }else{
                g.call(SPAWN,request(0,0))?.entity
            };
            g.call(TELEPORT,request(entity,0).at([10.,3.,0.]))?;
            if version==2 {g.call(REMOVE,request(entity,KIND))?;}
            g.call(ADD,request(entity,KIND).layout(version,size))?;
            assert!(g.call(ADD,request(entity,KIND).layout(version,size)).is_none());
            let mut p=request(entity,KIND).layout(version,size);
            p.data[..2].copy_from_slice(&[9,8]);
            g.call(SET,p)?;
            g.call(BODY,request(entity,DYNAMIC.into()).at([0.2;3]))?;
            g.call(FORCE,request(entity,0).at([1.,0.,0.]).scalar(dt))?;
            let hit=g.call(RAY,request(0,0).at([10.,4.,0.]).with([0.,-1.,0.]).scalar(3.))?;
            assert_eq!(hit.entity,entity);
            assert!((hit.value-0.8).abs()<0.001);
            g.call(PREFAB,request(entity,701))?;
            let child=g.call(SPAWN,request(0,0).at([11.,5.,1.]))?.entity;
            g.call(PREFAB_MEMBER,request(child,701))?;
            g.call(DESPAWN,request(child,0))?;
            let copy=g.call(INSTANCE,request(0,701).at([15.,0.,0.]))?.entity;
            let member=g.call(MEMBER,request(copy,0))?.entity;
            assert_eq!(g.call(POSITION,request(member,0))?.a,[16.,2.,1.]);
            g.call(TELEPORT,request(copy,0).at([20.,0.,0.]))?;
            g.call(GROUP_OFFSETS,request(copy,0).with([2.,1.,1.]))?;
            assert_eq!(g.call(POSITION,request(member,0))?.a,[22.,2.,1.]);
            g.call(PREFAB,request(copy,703))?;
            let nested=g.call(INSTANCE,request(0,703).at([40.,0.,0.]))?.entity;
            let inner=g.call(MEMBER,request(nested,0))?.entity;
            assert_eq!(g.call(POSITION,request(inner,0))?.a,[42.,2.,1.]);
            g.call(DESPAWN,request(nested,0))?;
            let binding=g.call(ACTION,request(0,124))?;
            assert_eq!((binding.value,binding.a,binding.b),(1.,[0.3,-0.5,0.],[2.,1.,0.]));
            g.call(REMOVE,request(copy,KIND))?;
            g.call(DESPAWN,request(copy,0))?;
            assert!(g.call(VALID,request(member,0)).is_none());
            g.call(SEND,request(0,700).bytes(&copy.to_le_bytes())?)?;
            g.call(SOUND,request(0,7))?;
            assert_eq!(g.call(ACTION,request(0,123))?.value,0.75);
            g.call(CLIP,request(0,8).at([0.,1.,0.]).scalar(1.))?;
            g.call(PLAY,request(entity,8))?;
            g.call(BLEND,request(entity,8).scalar(0.1))?;
            g.call(PARAM,request(entity,WEIGHT).scalar(0.5))?;
            g.call(VISUAL,request(entity,0).at([1.;3]).with([1.;3]))?;
        }
        "#;
        r.action(123, 0.75);
        r.binding(124, true, [0.3, -0.5], 2, 1);
        for version in 1..=2 {
            let src = GAME.replace(
                "let mut action =",
                &format!(
                    "{} let mut action =",
                    probe.replace("SCHEMA", &version.to_string())
                ),
            );
            fs::write(&path, src).unwrap();
            wait(&mut r);
            assert_eq!(r.generation, version + 1, "{:?}", r.error);
            assert_eq!(r.sounds().count(), 0);
            r.frame(1. / 60., 4);
            assert!(r.error.is_none(), "{:?}", r.error);
            assert_eq!(r.sounds().collect::<Vec<_>>(), [7]);
            let v = r.visuals().find(|v| v.color == [1.; 3]).unwrap();
            assert!(
                v.position[0] > 10. && v.position[1] > 3.,
                "{:?}",
                v.position
            );
        }
    }
    #[test]
    fn live_edit_while_moving() {
        let (dir, mut r) = fixture();
        let player = u64::from_le_bytes(r.state[1..9].try_into().unwrap());
        let hash = r.instance("stage/mini").unwrap().id_hash;
        let token = r.rig(hash).unwrap().token;
        assert_eq!(token.0, player);
        assert_eq!(r.rig(hash).unwrap().params["alert"], 1.);
        let mut doc = r.document.clone();
        let facing = &mut doc.get_mut("stage/mini").unwrap().transform.rotation;
        facing.y = std::f32::consts::FRAC_1_SQRT_2;
        facing.w = std::f32::consts::FRAC_1_SQRT_2;
        let expected = facing.to_array();
        r.document(doc).unwrap();
        r.frame(0., 0);
        assert_eq!(r.rotation(hash), Some(expected));
        // wall-clock: measure the first advancing frame that uses the edit.
        let start = Instant::now();
        fs::write(dir.path().join("src/lib.rs"), GAME.replace("2.5;", "3.5;")).unwrap();
        for _ in 0..1500 {
            r.frame(0.01, 16);
            if r.generation == 2 {
                break;
            }
            // wall-clock: bound watcher polling while the plugin rebuilds.
            thread::sleep(Duration::from_millis(10));
        }
        assert_eq!(r.generation, 2, "live swap timed out: {:?}", r.error);
        eprintln!("save to advancing frame {:?}", start.elapsed());
        assert_eq!(r.rig(hash).unwrap().token, token);
        assert!(r.hud.contains("Score 1   Speed 3.5"));
        assert_eq!(r.visuals().count(), 3);
        assert_eq!(r.rotation(hash), Some(expected));
        let mut doc = r.document.clone();
        let bounds = doc.get_mut("stage/bounds").unwrap();
        use amper_physics::scene::{Collider, PhysicsComponent, Shape};
        let mut trigger = Collider::new(Shape::Sphere(0.1));
        trigger.trigger = true;
        bounds
            .components
            .insert("Collider:sensor".into(), trigger.fields());
        r.document(doc).unwrap();
        assert_eq!(r.rotation(hash), Some(expected));
        for _ in 0..60 {
            r.frame(1. / 60., 16);
        }
        let x = r.instance("stage/mini").unwrap().offset[0] - 0.1;
        assert!((2.29..2.36).contains(&x), "wall missed at {x}");
    }

    #[test]
    fn ordinary_frame_cost() {
        let (_dir, mut r) = fixture();
        let mut doc = r.document.clone();
        for i in 0..500 {
            doc.insert(format!("point{i}"), amper_edit::Entity::default());
        }
        r.document(doc).unwrap();
        // wall-clock: report frame cost without asserting a machine-specific deadline.
        let start = Instant::now();
        for _ in 0..120 {
            r.frame(1. / 60., 16);
        }
        eprintln!(
            "arena plus 500 entities average frame {:?}",
            start.elapsed() / 120
        );
        assert!(r.error.is_none());
    }
    #[test]
    fn rejected_scene_and_clip_preserve_live_objects() {
        let (dir, mut r) = fixture();
        let hash = api::key("stage/mini");
        let player = r.rig(hash).unwrap().token;
        let before = r.instance("stage/mini").unwrap().offset;
        let mut broken = r.document.clone();
        use amper_edit::{JsonScene, SceneAdapter};
        let mut scene = JsonScene::new(dir.path().join("paused.json"), broken.clone());
        let mut history = amper_edit::History::default();
        history
            .batch(
                &mut r.editor_scene(&mut scene, false),
                [("stage/mini".into(), None)].into(),
                false,
            )
            .unwrap();
        broken.remove("stage/mini");
        broken
            .get_mut("stage/bounds")
            .unwrap()
            .components
            .remove("RigidBody");
        assert!(r.document(broken).is_err());
        history
            .undo(&mut r.editor_scene(&mut scene, false))
            .unwrap();
        r.sync_scene(&scene).unwrap();
        assert!(r.validate_rigs(std::iter::empty()).is_err());
        r.validate_rigs([hash]).unwrap();
        assert_eq!(r.rig(hash).unwrap().token, player);
        assert_eq!(r.instance("stage/mini").unwrap().offset, before);
        let bad = GAME.replace(
            "score_events(g, &mut score)?;",
            r#"
          let coin=g.query(PICKUP)[0];
          g.call(DESPAWN,request(coin,0))?;
          g.call(PLAY,request(player,0).bytes(b"typo")?)?;
        score_events(g, &mut score)?; "#,
        );
        fs::write(dir.path().join("src/lib.rs"), bad).unwrap();
        for _ in 0..1500 {
            r.frame_checked(0., 0, &|staged| {
                if staged.rig(hash).unwrap().clip == "typo" {
                    return Err("Missing clip typo".into());
                }
                Ok(())
            });
            if r.revision == 2 {
                break;
            }
            // wall-clock: poll the bounded build worker.
            thread::sleep(Duration::from_millis(10));
        }
        assert_eq!(r.revision, 2, "resource validation timed out");
        assert_eq!(r.error.as_deref(), Some("Missing clip typo"));
        assert_eq!(r.generation, 1);
        assert_eq!(r.visuals().count(), 3);
        assert_eq!(r.rig(hash).unwrap().token, player);
        let mut scene = JsonScene::new(dir.path().join("replace.json"), r.document.clone());
        let unrelated = r.runtime_ids().collect::<Vec<_>>();
        let mut live_history = amper_edit::History::default();
        {
            let mut live = r.editor_scene(&mut scene, true);
            let mut row = live.read("stage/mini").unwrap();
            row.components
                .get_mut("Live 102 v1")
                .unwrap()
                .get_mut("Speed % [0]")
                .unwrap()
                .value = amper_edit::Value::Number(80.);
            live_history
                .batch(&mut live, [("stage/mini".into(), Some(row))].into(), false)
                .unwrap();
            live_history.undo(&mut live).unwrap();
        }
        {
            let mut paused = r.editor_scene(&mut scene, false);
            let row = paused.read("stage/mini").unwrap();
            paused.remove("stage/mini").unwrap();
            paused.spawn("stage/mini", row).unwrap();
        }
        let bounds = scene.read("stage/bounds").unwrap();
        let mut invalid = bounds.clone();
        invalid.components.remove("RigidBody");
        scene.apply("stage/bounds", invalid).unwrap();
        assert!(r.sync_scene(&scene).is_err());
        assert_eq!(r.rig(hash).unwrap().token, player);
        scene.apply("stage/bounds", bounds).unwrap();
        r.sync_scene(&scene).unwrap();
        assert_eq!(unrelated, r.runtime_ids().collect::<Vec<_>>());
        assert_ne!(r.rig(hash).unwrap().token, player);
        r.frame(1. / 60., 0);
        let mut live = r.editor_scene(&mut scene, true);
        assert!(live_history.redo(&mut live).is_err());
        assert_eq!(
            live.read("stage/mini").unwrap().components["Live 102 v1"]["Speed % [0]"].value,
            amper_edit::Value::Number(100.)
        );
    }
}
