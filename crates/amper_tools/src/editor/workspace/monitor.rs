//! Validate model derivatives away from the render thread. Keep the original
//! path available so a stale derivative can fall back to the source immediately.
use super::*;
use std::{
    collections::BTreeMap,
    sync::mpsc,
    time::{Duration, Instant},
};

type Paths = BTreeMap<PathBuf, PathBuf>;
struct Batch {
    started: Instant,
    result: mpsc::Receiver<Paths>,
}
pub(in crate::editor) struct Monitor {
    root: PathBuf,
    originals: Paths,
    pending: Option<Batch>,
    next: Instant,
}
impl Monitor {
    pub(in crate::editor) fn new(root: &Path) -> Self {
        Self {
            root: root.into(),
            originals: Paths::new(),
            pending: None,
            next: Instant::now(),
        }
    }
    pub(in crate::editor) fn update(&mut self, aliases: &mut Paths) {
        self.originals.retain(|key, _| aliases.contains_key(key));
        for (key, path) in aliases.iter() {
            if !self.originals.contains_key(key) {
                self.originals.insert(key.clone(), path.clone());
                self.next = Instant::now();
            }
        }
        if let Some(batch) = &self.pending {
            match batch.result.try_recv() {
                Ok(paths) => {
                    for (key, target) in paths {
                        if let Some(current) = aliases.get_mut(&key) {
                            *current = target;
                        }
                    }
                }
                Err(mpsc::TryRecvError::Empty)
                    if batch.started.elapsed() < Duration::from_secs(120) =>
                {
                    return;
                }
                _ => aliases.clone_from(&self.originals),
            }
            self.pending = None;
        }
        if Instant::now() < self.next || self.originals.is_empty() {
            return;
        }
        self.next = Instant::now() + Duration::from_secs(5);
        let root = self.root.clone();
        let mut paths = self.originals.clone();
        let (tx, result) = mpsc::channel();
        if std::thread::Builder::new()
            .name("editor import check".into())
            .spawn(move || {
                for path in paths.values_mut() {
                    if let Some(imported) = AssetBrowser::imported(&root, path, "zpak") {
                        *path = imported;
                    }
                }
                let _ = tx.send(paths);
            })
            .is_ok()
        {
            self.pending = Some(Batch {
                started: Instant::now(),
                result,
            });
        }
    }
}
