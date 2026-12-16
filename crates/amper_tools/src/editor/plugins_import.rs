use super::*;
use amper_plugin::imports::{Asset, watch};

use std::{
    cell::RefCell,
    rc::Rc,
    sync::mpsc::{Receiver, TryRecvError},
    time::{Instant, SystemTime},
};
#[derive(Default)]
pub(super) struct Monitor {
    cancel: amper_plugin::imports::Cancellation,
    last: Option<Instant>,
    stamp: Option<Vec<Option<SystemTime>>>,
    worker: Option<Receiver<std::io::Result<Vec<Asset>>>>,
    panel: Rc<RefCell<Import>>,
}
#[derive(Default)]
struct Import {
    assets: Vec<Asset>,
    index: usize,
    changes: std::collections::BTreeMap<std::path::PathBuf, Asset>,
    applying: Option<Asset>,
    failed: std::collections::BTreeMap<std::path::PathBuf, Asset>,
    option: usize,
}
impl Monitor {
    pub(super) fn cancel(&mut self) {
        self.cancel.cancel();
        self.cancel = Default::default();
        self.worker = None;
        {
            let mut panel = self.panel.borrow_mut();
            if let Some(asset) = panel.applying.take() {
                panel.changes.entry(asset.path.clone()).or_insert(asset);
            }
        }
    }
    pub(super) fn tick(
        &mut self,
        root: &Path,
        registry: &amper_plugin::Registry,
        editor: &mut Editor,
    ) -> bool {
        if root.as_os_str().is_empty() {
            return false;
        }
        if let Some(rx) = &self.worker {
            match rx.try_recv() {
                Err(TryRecvError::Empty) => {}
                result => {
                    self.worker = None;
                    let mut panel = self.panel.borrow_mut();
                    if let Some(asset) = panel.applying.take() {
                        if matches!(&result, Ok(Ok(_))) {
                            panel.failed.remove(&asset.path);
                        } else {
                            panel.failed.insert(asset.path.clone(), asset);
                        }
                    }
                    match result {
                        Ok(Ok(assets)) => panel.assets = assets,
                        Ok(Err(e)) => editor.property_error(&e.to_string()),
                        Err(_) => editor.property_error("Import worker stopped"),
                    }
                }
            }
        }
        if self.last.is_some_and(|t| t.elapsed().as_secs() < 1) {
            return false;
        }
        self.last = Some(Instant::now());
        if let Ok(next) = watch(root)
            && self
                .stamp
                .replace(next.clone())
                .is_some_and(|old| old != next)
        {
            return true;
        }
        if self.worker.is_none() && registry.active.values().any(|v| !v.imports.is_empty()) {
            let registry = registry.clone();
            let cancel = self.cancel.clone();
            let root = root.to_owned();
            let change = self.panel.borrow_mut().changes.pop_first().map(|(_, a)| a);
            self.panel.borrow_mut().applying = change.clone();
            let (tx, rx) = std::sync::mpsc::channel();
            if std::thread::Builder::new()
                .spawn(move || {
                    let _ = tx.send(registry.scan(&root, change.as_ref(), &cancel));
                })
                .is_ok()
            {
                self.worker = Some(rx)
            } else {
                self.cancel();
                editor.property_error("Could not start import worker");
            }
        }
        false
    }
    pub(super) fn panel(&self) -> Panel {
        Box::new(ImportPanel(self.panel.clone()))
    }
}
struct ImportPanel(Rc<RefCell<Import>>);
impl EditorPanel<PanelCx<'_>> for ImportPanel {
    fn plugin_panel(&self) -> bool {
        true
    }
    fn dock(&self) -> Dock {
        Dock::Bottom
    }
    fn extent(&self) -> f32 {
        50.
    }
    fn show(&mut self, cx: &mut PanelCx<'_>, b: Bounds) {
        super::plugins::background(cx, b);
        let mut state = self.0.borrow_mut();
        let n = state.assets.len();
        if n == 0 {
            super::plugins::row(cx, b, 0, "Import    /    Waiting for source files", true);
            return;
        }
        state.index %= n;
        let asset = &state.assets[state.index];
        let label = if state.failed.contains_key(&asset.path) {
            format!("Retry failed import   /   {}", asset.relative.display())
        } else {
            format!(
                "Import   /   {}   ({}/{n})   >     {}",
                asset.relative.to_string_lossy(),
                state.index + 1,
                asset.status
            )
        };
        if super::plugins::row(cx, b, 0, &label, true) {
            let path = asset.path.clone();
            if let Some(asset) = state.failed.remove(&path) {
                state.changes.entry(path).or_insert(asset);
                return;
            }
            state.index = (state.index + 1) % n;
            return;
        }
        let mut change = state
            .changes
            .get(&asset.path)
            .or_else(|| state.applying.as_ref().filter(|v| v.path == asset.path))
            .or_else(|| state.failed.get(&asset.path))
            .unwrap_or(asset)
            .clone();
        let scale = change.scale;
        let width = b.width / 4.;
        let count = change.options.len();
        if let Some((key, choices)) = change.options.iter().nth(state.option % count.max(1)) {
            let Some(value) = change.settings.get(key) else {
                return;
            };
            if super::plugins::row(
                cx,
                Bounds {
                    x: b.x + width * 2.,
                    width,
                    ..b
                },
                1,
                &format!("{key} >"),
                true,
            ) {
                state.option = (state.option + 1) % count;
                return;
            }
            if super::plugins::row(
                cx,
                Bounds {
                    x: b.x + width * 3.,
                    width,
                    ..b
                },
                1,
                &format!("{value} >"),
                true,
            ) {
                let index = choices.iter().position(|v| v == value).unwrap_or(0);
                change
                    .settings
                    .insert(key.clone(), choices[(index + 1) % choices.len()].clone());
                state.changes.insert(change.path.clone(), change);
                return;
            }
        }

        for (i, delta) in [-1, 1].into_iter().enumerate() {
            let label = if i == 0 {
                format!("−  Scale  {}×", 2f32.powi(scale))
            } else {
                "+  Scale".into()
            };
            if super::plugins::row(
                cx,
                Bounds {
                    x: b.x + i as f32 * width,
                    width,
                    ..b
                },
                1,
                &label,
                false,
            ) {
                change.scale = (scale + delta).clamp(-10, 10);
                state.changes.insert(change.path.clone(), change);
                return;
            }
        }
    }
}
