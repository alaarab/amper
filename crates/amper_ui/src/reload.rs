//! Live reload (`dev`, native): rebuilds a screen in place when its file, a fragment it uses
//! or its theme changes, keeping what the player would notice.

use super::{Dom, Edit, Instance, Screen, Ui};
use crate::{
    NodeRef, Rect, ScreenAssets, ScreenId,
    data::{Compiled, FontStyle, WidgetKind},
    draw::{Brush, Rotation},
    source::Role,
    text::Run,
};
use amper_client_core::{DataPath, IdMap};
use glam::Vec2;
use serde::Deserialize;
use std::{
    collections::BTreeMap,
    path::{Path, PathBuf},
};

/// Seconds a changed file has to stay unchanged before it is read. An editor saves in more
/// than one write, and reading after the first would find the file empty or half written.
pub const RELOAD_QUIET: f64 = 0.1;

/// What one live reload did.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct UiReload {
    /// The screens rebuilt from their files, with their names.
    pub reloaded: Vec<(ScreenId, String)>,
    /// What failed (a screen's name) and the error. A screen that fails keeps the tree it had.
    pub failed: Vec<(String, String)>,
}

impl UiReload {
    /// True if no screens reloaded and no failures were recorded.
    pub fn is_empty(&self) -> bool {
        self.reloaded.is_empty() && self.failed.is_empty()
    }
}

pub(in crate::tree) struct Live {
    /// Where each screen was loaded from, by screen name.
    sources: IdMap<String, Source>,
    /// Changed files waiting out `RELOAD_QUIET`, with the time of their latest change.
    pending: Vec<(PathBuf, f64)>,
    /// What failed, by screen name, until it loads again; the UI's own theme, strings and
    /// fragment files under [`UI_ASSETS`].
    errors: Vec<(String, String)>,
    /// The UI's own files that failed to read when last tried, as `Source::unread` is for a
    /// screen's.
    unread: Vec<PathBuf>,
    /// The on-screen notice of those errors, and its laid-out text.
    notice: String,
    /// A line the shell keeps above the errors.
    note: String,
    run: Run,
    font: usize,
}

#[path = "hud.rs"]
mod hud;

struct Source {
    edits: Option<hud::Prefab>,
    path: DataPath,
    /// The assets the screen was loaded with, before the loader added its own theme and
    /// fragments.
    provided: ScreenAssets,
    /// The files of `provided` that failed to read when last tried, by the path they were
    /// loaded from: read again on every try, changed or not, until they read cleanly.
    unread: Vec<PathBuf>,
    /// The screen's file and every theme, strings and fragment file it read.
    files: Vec<PathBuf>,
}

impl Live {
    pub(super) fn remember(
        &mut self,
        path: &DataPath,
        provided: &ScreenAssets,
        doc: &Compiled,
        saved: Option<Vec<u8>>,
    ) {
        let own = path.embedded_bytes().is_none().then(|| path.as_path());
        let files = own
            .into_iter()
            .chain(doc.assets.files.iter().map(|(_, file)| file))
            .map(canonical)
            .collect();
        let edits = saved.map(|saved| {
            self.sources
                .get_mut(&doc.name)
                .filter(|s| s.path.as_path() == path.as_path())
                .and_then(|s| s.edits.take())
                .filter(|e| e.saved == saved)
                .unwrap_or_else(|| hud::Prefab::new(saved))
        });
        let source = Source {
            edits,
            path: path.clone(),
            provided: provided.clone(),
            unread: Vec::new(),
            files,
        };
        self.sources.insert(doc.name.clone(), source);
    }

    fn reads(&self, file: &Path) -> bool {
        self.sources
            .values()
            .any(|source| source.files.iter().any(|known| known == file))
    }

    fn settle(&mut self, name: &str, error: Option<String>) {
        self.errors.retain(|(failed, _)| failed != name);
        if let Some(error) = error {
            self.errors.push((name.to_owned(), error));
        }
        self.write_notice();
    }

    fn write_notice(&mut self) {
        self.notice.clone_from(&self.note);
        if !self.errors.is_empty() {
            if !self.notice.is_empty() {
                self.notice.push('\n');
            }
            self.notice
                .push_str("Reload failed; the last good version stays in use.");
            for (name, error) in &self.errors {
                self.notice.push('\n');
                self.notice.push_str(name);
                self.notice.push_str(": ");
                self.notice.push_str(error);
            }
        }
    }
}

/// The name the UI's own theme, strings and fragment files fail under, in
/// [`Ui::reload_errors`] and [`UiReload::failed`].
const UI_ASSETS: &str = "(ui assets)";

/// The path a watcher reports for a file: absolute, with links resolved where the file exists.
fn canonical(path: &Path) -> PathBuf {
    std::fs::canonicalize(path)
        .or_else(|_| std::path::absolute(path))
        .unwrap_or_else(|_| path.to_owned())
}

/// Reads again the files of `assets` that changed or are listed in `unread`, every one of
/// them. `changed` holds paths as the watcher names them; `unread` holds paths as `assets`
/// does, which still match once a file is gone and its path no longer resolves. A file that
/// fails keeps what was last read from it and goes in `unread`, which ends up holding exactly
/// the files that failed this time; the first error is returned.
fn reread(
    assets: &mut ScreenAssets,
    changed: &[PathBuf],
    unread: &mut Vec<PathBuf>,
) -> Result<(), String> {
    let stale: Vec<(Role, PathBuf)> = assets
        .files
        .iter()
        .filter(|(_, file)| {
            unread.iter().any(|known| known == file) || changed.contains(&canonical(file))
        })
        .map(|(role, file)| (role.clone(), file.to_owned()))
        .collect();
    unread.clear();
    let mut outcome = Ok(());
    for (role, file) in stale {
        let path = DataPath::new(&file);
        let read = match role {
            Role::Theme => assets.load_theme(&path),
            Role::Strings => assets.load_strings(&path),
            Role::Fragment(name) => assets.load_fragment(&name, &path),
        };
        if let Err(error) = read {
            unread.push(file);
            if outcome.is_ok() {
                outcome = Err(error.to_string());
            }
        }
    }
    outcome
}

impl Ui {
    /// Turns live reload on or off.
    ///
    /// While it is on, the UI records where each screen it loads came from: its file, its
    /// fragments, theme and strings. [`Ui::reload_files`] then rebuilds the screens that read
    /// a changed file. Turn it on before loading the screens it should rebuild. The client
    /// shell drives it from the asset watcher; see `InitCx::watch_ui` in `amper_client`.
    pub fn set_live_reload(&mut self, on: bool) {
        amper_client_core::heap_scope!(Ui);
        if on == self.live.is_some() {
            return;
        }
        if !on {
            self.cancel_hud_input();
        }
        self.live = on.then(|| {
            Box::new(Live {
                sources: IdMap::new(),
                pending: Vec::new(),
                errors: Vec::new(),
                unread: Vec::new(),
                notice: String::new(),
                note: String::new(),
                run: Run::default(),
                font: self.overlay_font(),
            })
        });
    }

    /// Whether live reload is on.
    pub fn live_reload(&self) -> bool {
        self.live.is_some()
    }

    /// Every file the screens loaded under live reload were read from, absolute.
    pub fn reload_sources(&self) -> Vec<PathBuf> {
        amper_client_core::heap_scope!(Ui);
        let mut files: Vec<PathBuf> = self
            .live
            .iter()
            .flat_map(|live| live.sources.values())
            .flat_map(|source| source.files.iter().cloned())
            .collect();
        files.sort();
        files.dedup();
        files
    }

    /// What the last reloads left broken: a screen's name and its error, until it loads again.
    /// A theme, strings or fragment file the UI holds itself (see [`Ui::screen_assets`]) that
    /// fails to read shows here as `(ui assets)` until it reads cleanly.
    pub fn reload_errors(&self) -> &[(String, String)] {
        self.live
            .as_deref()
            .map_or(&[][..], |live| live.errors.as_slice())
    }

    /// Shows on the reload notice that a game data file was refused, or clears that once it
    /// reads cleanly. The client shell calls this after `Game::reload_data`.
    pub fn data_reloaded(&mut self, file: &str, error: Option<String>) {
        if error.is_some() {
            self.set_live_reload(true);
        }
        if let Some(live) = self.live.as_deref_mut() {
            live.settle(file, error);
        }
    }

    /// Keeps one line above the reload errors, or removes it when empty. The client shell
    /// shows the state of its time controls with it.
    pub fn set_reload_note(&mut self, note: &str) {
        if !note.is_empty() {
            self.set_live_reload(true);
        }
        if let Some(live) = self.live.as_deref_mut()
            && live.note != note
        {
            note.clone_into(&mut live.note);
            live.write_notice();
        }
    }

    /// Rebuilds, in place, every screen that read one of `changed`: its own file, a fragment
    /// it uses, or its theme or strings. A screen that failed to reload before is tried again.
    ///
    /// A rebuilt screen keeps its place in the stack, the model (which the tree only reads),
    /// and per node, matched by `id`: its [`NodeRef`], focus, scroll offset, text field state
    /// (text, caret, selection, composition), a slider's, toggle's or select's value while the
    /// widget kind stays the same, and what the game set on it (rotation, mask, tween, tiling,
    /// blend, letter spacing). Nodes without an `id`, and nodes inside list
    /// rows, start afresh. A file that does not parse or validate leaves the screen as it
    /// was and adds its error to [`Ui::reload_errors`] and to a notice drawn over the UI,
    /// both cleared by the screen's next good load; a theme, strings or fragment file that
    /// failed is read again on every try until it reads cleanly. The UI's own files are read
    /// again too, and fail under the name `(ui assets)`. A file that now names another screen
    /// loads that screen beside the old one, with no state carried; the old screen stays as
    /// it was and is no longer reloaded. A file that now names a screen another file provides
    /// is refused: it fails, and both screens stay as they were. Does nothing while live
    /// reload is off.
    pub fn reload_files<P: AsRef<Path>>(&mut self, changed: &[P]) -> UiReload {
        amper_client_core::heap_scope!(Ui);
        let mut report = UiReload::default();
        let Some(live) = self.live.as_deref() else {
            return report;
        };
        let changed: Vec<PathBuf> = changed.iter().map(|p| canonical(p.as_ref())).collect();
        let names: Vec<String> = live
            .sources
            .iter()
            .filter(|(name, source)| {
                source.files.iter().any(|file| changed.contains(file))
                    || live.errors.iter().any(|(failed, _)| failed == *name)
            })
            .map(|(name, _)| name.clone())
            .collect();
        // Screens loaded later with the UI's own assets read the new theme too.
        let touched = !live.unread.is_empty()
            || self
                .assets
                .files
                .iter()
                .any(|(_, file)| changed.contains(&canonical(file)));
        if touched {
            let live = self.live.as_deref_mut().expect("live reload is on");
            let error = reread(&mut self.assets, &changed, &mut live.unread).err();
            live.settle(UI_ASSETS, error.clone());
            if let Some(error) = error {
                report.failed.push((UI_ASSETS.to_owned(), error));
            }
        }
        for name in names {
            let Some(source) = self
                .live
                .as_deref()
                .and_then(|live| live.sources.get(&name))
            else {
                continue;
            };
            let path = source.path.clone();
            let mut provided = source.provided.clone();
            let mut unread = source.unread.clone();
            let outcome = reread(&mut provided, &changed, &mut unread)
                .and_then(|()| self.unclaimed(&name, &path))
                .and_then(|()| self.rebuild(&name, &path, &provided));
            let live = self.live.as_deref_mut().expect("live reload is on");
            match outcome {
                Ok((id, loaded)) => {
                    if loaded != name {
                        // The file holds another screen now. The old one keeps what it has and
                        // is no longer reloaded from it.
                        live.sources.shift_remove(&name);
                        live.settle(&name, None);
                    }
                    live.settle(&loaded, None);
                    report.reloaded.push((id, loaded));
                }
                Err(error) => {
                    // What was read stays read: the next try starts from the files as they
                    // are now, not as they were when the screen last loaded. What failed to
                    // read is read again on that try.
                    if let Some(source) = live.sources.get_mut(&name) {
                        source.provided = provided;
                        source.unread = unread;
                    }
                    live.settle(&name, Some(error.clone()));
                    report.failed.push((name, error));
                }
            }
        }
        report
    }

    /// Notes that a file changed at `now`, in seconds on the UI clock: a file a screen read,
    /// or one of the UI's own theme, strings and fragment files. While a screen is waiting to
    /// reload after an error, any `.json` file is noted too, since any UI data file might mend
    /// it. Other changes are ignored.
    pub fn file_changed(&mut self, path: &Path, now: f64) {
        if self.live.is_none() {
            return;
        }
        amper_client_core::heap_scope!(Ui);
        let file = canonical(path);
        let own = self
            .assets
            .files
            .iter()
            .any(|(_, known)| canonical(known) == file);
        let Some(live) = self.live.as_deref_mut() else {
            return;
        };
        let retry = !live.errors.is_empty()
            && file
                .extension()
                .is_some_and(|ext| ext.eq_ignore_ascii_case("json"));
        if !own && !retry && !live.reads(&file) {
            return;
        }
        match live.pending.iter_mut().find(|(known, _)| *known == file) {
            Some((_, at)) => *at = now,
            None => live.pending.push((file, now)),
        }
    }

    /// Reloads the files noted by [`Ui::file_changed`] once all of them have been unchanged
    /// for [`RELOAD_QUIET`] seconds, so a file saved in several writes is read once, whole.
    pub fn reload_settled(&mut self, now: f64) -> UiReload {
        let Some(live) = self.live.as_deref_mut() else {
            return UiReload::default();
        };
        if live.pending.is_empty() || live.pending.iter().any(|&(_, at)| now - at < RELOAD_QUIET) {
            return UiReload::default();
        }
        amper_client_core::heap_scope!(Ui);
        let due: Vec<PathBuf> = live.pending.drain(..).map(|(file, _)| file).collect();
        self.reload_files(&due)
    }

    /// Refuses the file of screen `name` when it now names a screen another file provides:
    /// loading it would replace that screen and drop its state. Reads only the name; a file
    /// that does not parse is left to the load to report.
    fn unclaimed(&self, name: &str, path: &DataPath) -> Result<(), String> {
        #[derive(Deserialize)]
        struct Named {
            screen: String,
        }
        let Ok(Named { screen }) = path.json::<Named>() else {
            return Ok(());
        };
        let owner = self
            .live
            .as_deref()
            .and_then(|live| live.sources.get(&screen))
            .filter(|_| screen != name);
        match owner {
            Some(owner) => Err(format!(
                "{} now names screen {screen}, which {} already provides",
                path.as_path().display(),
                owner.path.as_path().display()
            )),
            None => Ok(()),
        }
    }

    /// Loads a screen again from its source and carries its nodes' state across. Returns the
    /// screen loaded and its name, which is another screen's when the file renamed it.
    fn rebuild(
        &mut self,
        name: &str,
        path: &DataPath,
        provided: &ScreenAssets,
    ) -> Result<(ScreenId, String), String> {
        let kept = self
            .screens
            .get(name)
            .map(|screen| Kept::take(screen, &self.fonts));
        let id = self
            .load_screen_with_assets(path, provided)
            .map_err(|error| error.to_string())?;
        let (loaded, screen) = self.screens.get_index_mut(id.0 as usize).unwrap();
        // The size class the window gives it, at once: what is carried across (letter spacing
        // on the font a class gives) applies to the look the screen will wear.
        let class = screen.doc.pick(self.viewport, self.scale_factor);
        screen.wear(class);
        // Renamed in its file, it is another screen: the old one's state stays with the old one.
        if let Some(kept) = kept.filter(|_| loaded == name) {
            kept.restore(screen, &mut self.fonts);
            // Focus is carried by id, so it can land on a copy this class now hides.
            screen.refocus(class);
        }
        Ok((id, loaded.clone()))
    }

    pub(super) fn paint_reload_notice(&mut self) {
        let viewport = self.viewport_rect();
        let unit = self.scale_factor.max(1.0);
        let Some(live) = self.live.as_deref_mut() else {
            return;
        };
        if live.notice.is_empty() {
            return;
        }
        let pad = 10.0 * unit;
        let font = self.fonts.get_index(live.font).unwrap().0;
        let width = (viewport.size.x * 0.6).max(1.0);
        self.text.layout(
            live.font,
            font,
            unit,
            Some(width),
            &live.notice,
            &mut live.run,
        );
        let mut notice = notice_rect(viewport, live.run.size, pad);
        // A note alone is no error, and the corners belong to the game.
        let (fill, border) = if live.errors.is_empty() {
            notice.min.y = ((viewport.size.y - notice.size.y) * 0.5).max(viewport.min.y);
            ([0.05, 0.06, 0.08, 0.88], [0.6, 0.64, 0.7, 1.0])
        } else {
            ([0.42, 0.04, 0.05, 0.94], [1.0, 0.45, 0.4, 1.0])
        };
        self.paint.clip = viewport;
        self.paint.rotation = Rotation::IDENTITY;
        self.paint.add(
            notice,
            fill,
            Brush::Solid {
                radius: 6.0 * unit,
                border,
                width: unit,
            },
        );
        self.text.draw(
            &live.run,
            (notice.min + Vec2::splat(pad)).round(),
            1.0,
            [1.0; 4],
            &mut self.paint,
        );
    }
}

/// Where the reload notice goes: at the bottom left of the window, around text `text` across
/// and down, with `pad` around it and between it and the window's edges.
/// A notice taller than the window keeps its top on screen: the header and the first errors.
fn notice_rect(viewport: Rect, text: Vec2, pad: f32) -> Rect {
    let size = (text + Vec2::splat(pad * 2.0)).min(viewport.size);
    let top = (viewport.max().y - size.y - pad).max(viewport.min.y);
    Rect::new(Vec2::new(pad, top), size)
}

/// A screen's per-node state, kept across a reload by each node's `id`.
struct Kept {
    focus: Option<NodeRef>,
    nodes: BTreeMap<(String, usize), Node>,
}

/// What a node carries across a reload.
struct Node {
    id: NodeRef,
    kind: WidgetKind,
    scroll: f32,
    /// A slider's, toggle's or select's value: carried only to a widget of the same kind.
    value: f32,
    edit: Option<Edit>,
    tile_override: Option<Option<f32>>,
    multiply_override: Option<bool>,
    /// Letter spacing the game set, as bits; applied to the node's font as the file now
    /// gives it, so a changed font or size shows.
    spacing: Option<u32>,
    rotation_override: Option<(f32, Vec2)>,
    mask_override: Option<Option<String>>,
    tween: Option<super::Tween>,
}

impl Kept {
    fn take(screen: &Screen, fonts: &IdMap<FontStyle, ()>) -> Self {
        let nodes = named(screen)
            .map(|(key, i)| {
                let instance = &screen.dom.instances[i];
                let node = Node {
                    id: instance.id,
                    kind: screen.doc.nodes[instance.def].kind,
                    scroll: instance.scroll,
                    value: instance.value,
                    edit: instance.edit.as_ref().map(copy),
                    tile_override: instance.tile_override,
                    multiply_override: instance.multiply_override,
                    spacing: instance
                        .font_override
                        .and_then(|font| fonts.get_index(font))
                        .map(|(font, ())| font.spacing_bits),
                    rotation_override: instance.rotation_override,
                    mask_override: instance.mask_override.clone(),
                    tween: instance.tween,
                };
                (key, node)
            })
            .collect();
        Self {
            focus: screen.focus,
            nodes,
        }
    }

    fn restore(mut self, screen: &mut Screen, fonts: &mut IdMap<FontStyle, ()>) {
        let matched: Vec<(usize, Node)> = named(screen)
            .filter_map(|(key, i)| Some((i, self.nodes.remove(&key)?)))
            .collect();
        let mut focus = None;
        // The reloaded screen's default focus names a node by the id it was just given.
        let mut default = screen.focus;
        for (i, node) in matched {
            let instance: &mut Instance = &mut screen.dom.instances[i];
            if self.focus == Some(node.id) {
                focus = self.focus;
            }
            if screen.focus == Some(instance.id) {
                default = Some(node.id);
            }
            instance.id = node.id;
            instance.scroll = node.scroll;
            // A select's choice only while the new options still have it.
            let spec = &screen.doc.nodes[instance.def];
            if spec.kind == node.kind
                && (spec.kind != WidgetKind::Select || (node.value as usize) < spec.options.len())
            {
                instance.value = node.value;
            }
            if instance.edit.is_some() && node.edit.is_some() {
                instance.edit = node.edit;
            }
            instance.tile_override = node.tile_override;
            instance.multiply_override = node.multiply_override;
            if let Some(bits) = node.spacing {
                let base = screen.doc.nodes[instance.def].visual.font;
                let mut font = fonts.get_index(base).unwrap().0.clone();
                font.spacing_bits = bits;
                instance.font_override = Some(fonts.insert_full(font, ()).0);
            }
            instance.rotation_override = node.rotation_override;
            instance.mask_override = node.mask_override;
            instance.tween = node.tween;
        }
        // A focused node that is gone leaves the screen's default focus.
        screen.focus = if focus.is_some() || self.focus.is_none() {
            focus
        } else {
            default
        };
    }
}

/// The screen's nodes outside list rows that have an `id`, keyed by the id and how many
/// nodes before them share it.
fn named(screen: &Screen) -> impl Iterator<Item = ((String, usize), usize)> + '_ {
    let mut seen: BTreeMap<&str, usize> = BTreeMap::new();
    tree(&screen.dom).into_iter().filter_map(move |i| {
        let name = screen.doc.nodes[screen.dom.instances[i].def].name.as_str();
        if name.is_empty() {
            return None;
        }
        let count = seen.entry(name).or_default();
        *count += 1;
        Some(((name.to_owned(), *count - 1), i))
    })
}

/// The screen's own nodes in document order, without list rows.
fn tree(dom: &Dom) -> Vec<usize> {
    let mut out = Vec::with_capacity(dom.instances.len());
    let mut stack = vec![dom.root];
    while let Some(i) = stack.pop() {
        out.push(i);
        let children = dom.instances[i].children.clone();
        stack.extend(dom.children[children].iter().rev());
    }
    out
}

fn copy(edit: &Edit) -> Edit {
    Edit {
        rejected: edit.rejected,
        value: edit.value.clone(),
        preedit: edit.preedit.clone(),
        composition_cursor: edit.composition_cursor,
        cursor: edit.cursor,
        anchor: edit.anchor,
        initialized: edit.initialized,
        replaced: edit.replaced,
        echoed: edit.echoed,
        scroll: edit.scroll,
        history: edit.history.clone(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_notice_taller_than_the_window_keeps_its_top_on_screen() {
        let viewport = Rect::new(Vec2::ZERO, Vec2::new(800.0, 200.0));
        let short = notice_rect(viewport, Vec2::new(300.0, 40.0), 10.0);
        assert_eq!(
            short,
            Rect::new(Vec2::new(10.0, 130.0), Vec2::new(320.0, 60.0))
        );
        // Errors enough to fill the window three times over: the header and the first errors
        // are what show.
        let tall = notice_rect(viewport, Vec2::new(300.0, 600.0), 10.0);
        assert_eq!(tall.min.y, viewport.min.y);
        assert_eq!(tall.size.y, viewport.size.y);
    }
}
