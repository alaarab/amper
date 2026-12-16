//! Standalone project tools. The host owns the active adapter, parked tabs own the rest.
use super::*;
use amper_client::ui::DevOverlay;
use serde_json::{Value, json};
use std::{cell::RefCell, fs, path::PathBuf, rc::Rc};
mod dock;
mod export;
mod files;
mod history;
mod import;
mod monitor;
pub(super) use monitor::Monitor;
mod palette;
mod plane;
mod settings;
mod tabs;
mod window;
use window::{BG, Canvas};
#[derive(Clone, Copy, PartialEq)]
enum Page {
    Scenes,
    Settings,
    Export,
    Import,
    Files,
    History,
    Palette,
    Two,
    Confirm,
}
impl Page {
    fn title(self) -> &'static str {
        match self {
            Self::Palette => "Command Palette",
            Self::Settings => "Project Settings",
            Self::Scenes => "Open Scene",
            Self::History => "Undo History",
            Self::Files => "FileSystem",
            Self::Import => "Import",
            Self::Export => "Export Project",
            Self::Two => "2D",
            Self::Confirm => "Unsaved scene",
        }
    }
}
#[derive(Clone)]
enum Op {
    Page(Page),
    Tab(usize),
    Open(PathBuf),
    Close,
    Discard,
    SaveClose,
    Back,
    SaveAll,
    Scale,
    Key(KeyCode, bool),
    Panel(&'static str),
    Plugin(String, String),
    Resource(bool),
    Seek(usize),
    Group(&'static str),
    Edit(String),
    Filter(&'static str),
    Star(String),
    Reveal(PathBuf),
    Run(&'static str),
    Usage(&'static str),
    UndoMove,
    Import,
}
struct Row {
    title: String,
    hint: String,
    op: Op,
}
impl Row {
    fn new(title: impl Into<String>, hint: impl Into<String>, op: Op) -> Self {
        Self {
            title: title.into(),
            hint: hint.into(),
            op,
        }
    }
}
pub(super) struct Workspace {
    manifest: PathBuf,
    source: Vec<u8>,
    settings: Value,
    tabs: Vec<tabs::Tab>,
    bar: Rc<RefCell<tabs::Bar>>,
    revision: Option<(Option<u64>, Option<std::time::SystemTime>)>,
    page: Option<Page>,
    group: &'static str,
    rows: Vec<Row>,
    query: String,
    index: usize,
    edit: Option<String>,
    message: String,
    importing: Option<import::Pending>,
    export_result: String,
    job: Option<export::Job>,
    last_move: Option<(PathBuf, PathBuf, std::time::SystemTime)>,
    plane: plane::Plane,
    windows: Vec<std::process::Child>,
    ctrl: bool,
    shift: bool,
    pub overlay: Option<(DevOverlay, f32, Rect)>,
}
fn save_active(d: &mut Desktop) -> Result<(), Error> {
    if d.editor.pending_field() || d.editor.transforming() {
        return Err("Finish editing first".into());
    }
    for panel in &mut d.editor.panels {
        if panel.unsaved() {
            panel.save_resource(d.scene.as_mut(), &mut d.editor.history)?;
            if panel.unsaved() {
                return Err("Save the active resource first".into());
            }
        }
    }
    d.scene.save()?;
    Ok(())
}
impl Workspace {
    fn new(manifest: PathBuf) -> Result<Self, Error> {
        let mut w = Self {
            manifest,
            source: vec![],
            settings: Value::Null,
            tabs: vec![],
            bar: Default::default(),
            revision: None,
            page: None,
            group: "display",
            rows: vec![],
            query: String::new(),
            index: 0,
            edit: None,
            message: String::new(),
            importing: None,
            export_result: String::new(),
            job: None,
            last_move: None,
            plane: Default::default(),
            windows: vec![],
            ctrl: false,
            shift: false,
            overlay: None,
        };
        w.reload()?;
        Ok(w)
    }
    fn root(&self) -> &Path {
        self.manifest.parent().unwrap()
    }
    fn relative(&self, path: &Path) -> String {
        path.strip_prefix(self.root())
            .unwrap_or(path)
            .to_string_lossy()
            .replace('\\', "/")
    }
    fn reload(&mut self) -> Result<(), Error> {
        let source = fs::read(&self.manifest)?;
        let mut doc: Value = serde_json::from_slice(&source)?;
        let settings = doc["editor_settings"].take();
        if !settings.is_null() && !settings.is_object() {
            return Err("Expected editor_settings object".into());
        }
        self.source = source;
        self.settings = settings;
        Ok(())
    }
    fn open(&mut self, d: &mut Desktop, page: Page) -> Result<(), Error> {
        // Native Scene2D and TileMap panels already own the textured XY canvas.
        if page == Page::Two && d.editor.panels.iter().any(|panel| panel.owns_viewport()) {
            self.page = None;
            return Ok(());
        }
        self.rows = match page {
            Page::Palette => {
                let mut rows = palette::rows();
                rows.push(Row::new("Offline help", "F1", Op::Key(F1, false)));
                for name in ["Profiler", "Visual profiler", "Monitors", "Errors & log"] {
                    rows.push(Row::new(
                        format!("Debugger   {name}"),
                        "Open",
                        Op::Panel(name),
                    ));
                }
                rows.push(Row::new(
                    "Manage plugins",
                    "Project Settings",
                    Op::Panel("Plugins"),
                ));
                for (name, ext) in &d.plugins.registry.active {
                    for tool in ext.tools.iter().filter(|t| t.property.is_none()) {
                        rows.push(Row::new(
                            format!("{name}   {}", tool.label),
                            tool.shortcut.clone().unwrap_or_default(),
                            Op::Plugin(name.clone(), tool.label.clone()),
                        ));
                    }
                }
                rows.push(Row::new(
                    "Visual shader",
                    "Selected graph or scene shader",
                    Op::Resource(true),
                ));
                rows.push(Row::new("Blockout", "Scene blockout", Op::Resource(false)));
                for (i, t) in self.tabs.iter().enumerate() {
                    rows.push(Row::new(
                        format!("Switch scene   {}", self.relative(t.scene.path())),
                        if i == 0 { "Ctrl+Tab" } else { "" },
                        Op::Tab(i),
                    ));
                }
                for (label, key) in settings::GROUPS {
                    rows.push(Row::new(label, "Project Settings", Op::Group(key)));
                }
                rows.extend(
                    files::rows(self, d)
                        .into_iter()
                        .filter(|r| !matches!(r.op, Op::Edit(_))),
                );
                rows.extend(import::rows(self, d));
                rows
            }
            Page::History => history::rows(d),
            Page::Settings => settings::rows(self),
            Page::Scenes => files::scenes(self, d)?,
            Page::Files => files::rows(self, d),
            Page::Import => import::rows(self, d),
            Page::Export => export::rows(self),
            Page::Confirm => vec![
                Row::new(
                    "Save and close",
                    self.relative(d.scene.path()),
                    Op::SaveClose,
                ),
                Row::new("Discard changes", "", Op::Discard),
                Row::new("Cancel", "Esc", Op::Back),
            ],
            Page::Two => vec![Row::new("Return to 3D", "Esc", Op::Back)],
        };
        d.editor.release_keys();
        d.camera.keys.clear();
        self.page = Some(page);
        self.query.clear();
        self.message.clear();
        if page == Page::Export {
            self.message = self.export_result.clone();
        }
        self.index = if page == Page::Settings {
            settings::GROUPS
                .iter()
                .position(|(_, key)| *key == self.group)
                .unwrap_or_default()
        } else {
            0
        };
        self.edit = None;
        Ok(())
    }
    fn apply(&mut self, d: &mut Desktop, line: &str) -> Result<(), Error> {
        match self.page {
            Some(Page::Settings) => settings::apply(self, line)?,
            Some(Page::Files) => files::move_file(self, d, line)?,
            Some(Page::Export) => {
                let (platform, args) = line.split_once('=').ok_or("Use platform=arguments")?;
                if !matches!(
                    platform,
                    "linux" | "windows" | "macos" | "web" | "android" | "ios"
                ) {
                    return Err("Unknown platform".into());
                }
                let mut presets = self.settings["export"].clone();
                if !presets.is_null() && !presets.is_object() {
                    return Err("Expected export presets".into());
                }
                export::arguments(args)?;
                presets[platform] = json!(args);
                self.store("export", presets)?;
            }
            _ => return Ok(()),
        }
        self.open(d, self.page.unwrap())?;
        self.message = "Saved".into();
        Ok(())
    }
    fn run(&mut self, d: &mut Desktop, op: Op) -> Result<(), Error> {
        match op {
            Op::Page(page @ (Page::History | Page::Import)) => {
                if d.editor.pending_field() || d.editor.panels.iter().any(|p| p.unsaved()) {
                    return Err("Finish the active edit first".into());
                }
                let mut bar = self.bar.borrow_mut();
                bar.dock = (bar.dock != Some(page)).then_some(page);
                bar.scroll = 0;
            }
            Op::Page(page) => return self.open(d, page),
            Op::Tab(i) => {
                let path = self
                    .tabs
                    .get(i)
                    .ok_or("Tab already closed")?
                    .scene
                    .path()
                    .to_owned();
                self.switch(d, &path)?;
            }
            Op::Open(path) => self.switch(d, &path)?,
            Op::Close | Op::Discard | Op::SaveClose => {
                let path = self
                    .tabs
                    .first()
                    .ok_or("Open a second scene before closing this tab")?
                    .scene
                    .path()
                    .to_owned();
                if matches!(op, Op::Close)
                    && (d.scene_changed() || d.editor.panels.iter().any(|p| p.unsaved()))
                {
                    return self.open(d, Page::Confirm);
                }
                if matches!(op, Op::SaveClose) {
                    save_active(d)?;
                }
                // Only a confirmed discard may replace dirty scene-bound panels.
                self.switch_checked(d, &path, matches!(op, Op::Discard))?;
                self.tabs.pop();
            }
            Op::SaveAll => {
                save_active(d)?;
                self.save_others()?;
            }
            Op::Panel(name) => {
                if !d.editor.panels.iter_mut().any(|p| p.open_tool(name)) {
                    return Err("Panel is unavailable in this workspace".into());
                }
            }
            Op::Plugin(name, label) => d.plugin_command(&name, &label)?,
            Op::Resource(shader) => {
                let mut command = std::process::Command::new(std::env::current_exe()?);
                command.arg("editor");
                if shader {
                    let path = d
                        .editor
                        .browser_file
                        .as_ref()
                        .filter(|p| p.to_string_lossy().ends_with(".shader.json"))
                        .cloned()
                        .unwrap_or_else(|| d.scene.path().with_extension("shader.json"));
                    command
                        .arg(
                            path.parent()
                                .ok_or("Missing resource directory")?
                                .join("project.json"),
                        )
                        .arg(path.file_name().ok_or("Missing graph name")?);
                } else {
                    command
                        .arg("blockout")
                        .arg(d.scene.path().with_extension("blockout.json"));
                }
                self.windows.push(command.spawn()?);
            }
            Op::Scale => d.editor.cycle_scale(),
            Op::Key(key, ctrl)
                if matches!(
                    lookup(key.into(), ctrl),
                    Some(
                        Action::Forward
                            | Action::Backward
                            | Action::StrafeLeft
                            | Action::StrafeRight
                            | Action::Rise
                            | Action::Fall
                    )
                ) =>
            {
                d.camera.keys.insert(key);
                d.camera.advance(0.1);
                d.camera.keys.remove(&key);
            }
            Op::Key(key, ctrl) => match key {
                F1 => d.help.open(""),
                F3 => {
                    d.script.set(!d.script.get());
                    d.editor.release_keys();
                }
                F6 => d.open_preview(Kind::Vfx),
                F7 => d.open_preview(Kind::Ui),
                F8 => d.toggle_tracks(None)?,
                F9 => d.toggle_tracks(Some("cinematic"))?,
                _ => d.editor.command_key(key, ctrl),
            },
            Op::Seek(n) => {
                history::seek(d, n)?;
                self.page = None;
            }
            Op::UndoMove => {
                let (old, new, stamp) = self.last_move.clone().ok_or("No move to undo")?;
                if fs::metadata(&new)?.modified()? != stamp {
                    return Err("Moved file changed on disk".into());
                }
                let previous = d.editor.browser_file.replace(new);
                let result = files::move_file(self, d, &self.relative(&old));
                d.editor.browser_file = previous;
                result?;
                self.last_move = None;
            }
            Op::Group(group) => {
                self.group = group;
                return self.open(d, Page::Settings);
            }
            Op::Edit(text) => {
                self.edit = Some(text);
                self.message.clear();
                return Ok(());
            }
            Op::Filter(kind) => d.editor.browser_filter = kind.into(),
            Op::Star(name) => {
                files::star(self, name)?;
                return self.open(d, Page::Files);
            }
            Op::Reveal(path) => d.editor.browser_request = Some(path),
            Op::Run(platform) => {
                if self.dirty()
                    || d.scene_changed()
                    || d.editor.pending_field()
                    || self.importing.is_some()
                    || d.editor.panels.iter().any(|p| p.unsaved())
                {
                    return Err("Save changes and finish importing before export".into());
                }
                self.job = Some(export::launch(self, platform)?);
                self.message = format!("Exporting {platform} ...");
                return Ok(());
            }
            Op::Usage(mode) => {
                if self.importing.is_some() {
                    return Err("Wait for the active import".into());
                }
                let name = self.relative(d.editor.browser_file.as_ref().ok_or("Select an asset")?);
                let mut map = self.settings["imports"].clone();
                if !map.is_null() && !map.is_object() {
                    return Err("Expected import settings".into());
                }
                map[name] = json!(mode);
                self.store("imports", map)?;
                self.page = None;
            }
            Op::Import => {
                self.importing = import::start(self, d)?;
                self.page = None;
                return Ok(());
            }
            Op::Back => {}
        }
        self.page = None;
        Ok(())
    }
    fn dispatch(&mut self, d: &mut Desktop, op: Op) {
        if let Err(e) = self.run(d, op) {
            if self.page.is_none() {
                let _ = self.open(d, Page::Palette);
            }
            self.message = e.to_string();
            if self.page == Some(Page::Export) {
                self.export_result = self.message.clone();
            }
        }
    }
    fn matches(&self) -> Vec<&Row> {
        let query = self.query.to_lowercase();
        self.rows
            .iter()
            .filter(|r| {
                let text = format!("{} {}", r.title, r.hint).to_lowercase();
                query.split_whitespace().all(|word| text.contains(word))
            })
            .collect()
    }
    fn accept(&mut self, d: &mut Desktop) {
        if let Some(line) = self.edit.clone() {
            if let Err(e) = self.apply(d, &line) {
                self.message = e.to_string();
            }
        } else if let Some(row) = self.matches().get(self.index) {
            self.dispatch(d, row.op.clone());
        }
    }
    pub(super) fn release_input(&mut self, editor: &mut Editor) {
        self.ctrl = false;
        self.shift = false;
        if self.page == Some(Page::Two) {
            self.plane.end_gesture(editor);
        }
    }

    fn key(&mut self, d: &mut Desktop, key: &KeyStroke) -> bool {
        let PhysicalKey::Code(code) = key.physical else {
            return self.page.is_some();
        };
        match code {
            ControlLeft | ControlRight | SuperLeft | SuperRight => self.ctrl = key.pressed,
            ShiftLeft | ShiftRight => self.shift = key.pressed,
            _ => {}
        }
        if self.page.is_none() {
            if !key.pressed
                || key.repeat
                || !self.ctrl
                || d.editor.transforming()
                || d.editor.editing_text()
            {
                return false;
            }
            let op = match code {
                KeyP if self.shift => Op::Page(Page::Palette),
                KeyO => Op::Page(Page::Scenes),
                KeyW => Op::Close,
                Tab if !self.tabs.is_empty() => Op::Tab(0),
                _ => return false,
            };
            self.dispatch(d, op);
            return true;
        }
        if !key.pressed {
            return true;
        }
        if self.page == Some(Page::Two) {
            if matches!(code, Escape | Enter | NumpadEnter) {
                d.editor.history.end_drag();
                self.plane.leave();
                self.page = None;
            } else if self.ctrl && matches!(code, KeyZ | KeyY | KeyS) {
                let result = if code == KeyS {
                    save_active(d)
                } else {
                    self.plane.end_gesture(&mut d.editor);
                    d.editor
                        .step_history(d.scene.as_mut(), code == KeyY)
                        .map_err(Into::into)
                };
                self.message = result.err().map(|e| e.to_string()).unwrap_or_default();
            }
            return true;
        }
        match code {
            Escape => {
                if self.edit.take().is_none() {
                    self.page = None;
                }
                self.message.clear();
            }
            Enter | NumpadEnter if !key.repeat => self.accept(d),
            ArrowUp => self.index = self.index.saturating_sub(1),
            ArrowDown => self.index = (self.index + 1).min(self.matches().len().saturating_sub(1)),
            _ => {
                let input = self.edit.as_mut().unwrap_or(&mut self.query);
                if code == Backspace {
                    input.pop();
                } else if self.ctrl && code == KeyA {
                    input.clear();
                } else if !self.ctrl
                    && let Some(text) = &key.text
                {
                    input.extend(text.chars().filter(|c| !c.is_control()));
                }
                self.index = 0;
            }
        }
        true
    }
}
impl Desktop {
    pub(super) fn attach_workspace(&mut self, manifest: PathBuf, shot: &str) -> Result<(), Error> {
        let mut w = Workspace::new(manifest)?;
        self.viewport.refresh_imports(w.root());
        if let Some(i) = self
            .editor
            .panels
            .iter()
            .position(|p| p.asset_grid_height().is_some())
        {
            let browser = self.editor.panels.remove(i);
            self.editor.panels.insert(
                i,
                Box::new(dock::Catalogue {
                    browser,
                    bar: w.bar.clone(),
                }),
            );
        }
        self.editor
            .panels
            .push(Box::new(tabs::Strip(w.bar.clone())));
        if matches!(shot, "palette" | "settings" | "xy") {
            w.open(
                self,
                if shot == "xy" {
                    Page::Two
                } else if shot == "palette" {
                    Page::Palette
                } else {
                    Page::Settings
                },
            )?;
        }
        self.workspace = Some(w);
        Ok(())
    }
    pub(super) fn workspace_key(&mut self, key: &KeyStroke) -> bool {
        if self.preview.is_some() || self.backup.is_some() || self.editor.terrain_edit {
            return false;
        }
        let Some(mut w) = self.workspace.take() else {
            return false;
        };
        let handled = w.key(self, key);
        self.workspace = Some(w);
        handled
    }
    pub(super) fn workspace_frame(&mut self, cx: &mut PresentCx<'_>) -> bool {
        if self.backup.is_some() || self.editor.terrain_edit {
            return false;
        }
        let Some(mut w) = self.workspace.take() else {
            return false;
        };
        w.windows
            .retain_mut(|child| matches!(child.try_wait(), Ok(None)));
        if let Some(job) = &w.importing {
            match job.poll(w.root()) {
                Ok(None) => {}
                result => {
                    w.importing = None;
                    match result {
                        Ok(Some(message)) => {
                            self.viewport.refresh_imports(w.root());
                            self.editor.property_error(&message);
                            if !self.editor.panels.iter().any(|p| p.unsaved()) {
                                self.editor.browser_refresh = true;
                            }
                        }
                        Err(e) => self.editor.property_error(&e.to_string()),
                        Ok(None) => {}
                    }
                }
            }
        }
        if let Some(job) = &mut w.job {
            match job.poll() {
                Ok(None) => {}
                result => {
                    w.job = None;
                    w.message = match result {
                        Ok(Some(s)) => s,
                        Err(e) => e.to_string(),
                        _ => String::new(),
                    };
                    self.editor.property_error(&w.message);
                    w.export_result = w.message.clone();
                }
            }
        }
        let request = w.bar.borrow_mut().request.take();
        if let Some(op) = request {
            w.dispatch(self, op);
        }
        w.update_bar(self);
        {
            let mut bar = w.bar.borrow_mut();
            if let Some(page) = bar.dock {
                bar.rows = if page == Page::History {
                    history::rows(self)
                } else {
                    import::rows(&w, self)
                };
            }
        }
        let modal = w.page.is_some();
        if w.page == Some(Page::Two) {
            w.draw_plane(self, cx);
        } else if modal {
            w.draw(self, cx);
            if w.page != Some(Page::Two) && self.backup.is_none() && self.preview.is_none() {
                self.viewport(cx);
                w.composite(&mut self.editor);
            }
        }
        self.workspace = Some(w);
        modal
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use amper_client::headless::{Headless, HeadlessConfig};

    fn fixture() -> Result<(tempfile::TempDir, Workspace), Error> {
        let dir = tempfile::tempdir()?;
        let manifest = dir.path().join("project.json");
        fs::write(&manifest, b"{\n  \"scene_roots\": [\".\"]\n}\n")?;
        Ok((dir, Workspace::new(manifest)?))
    }

    #[test]
    fn settings_roundtrip_preserves_roots_and_detects_concurrent_edits() -> Result<(), Error> {
        let (_dir, mut w) = fixture()?;
        fs::write(w.root().join("main.lua"), b"return {}")?;
        for (group, line) in [
            ("display", "width=1920"),
            ("input", "jump=Space,GamepadSouth"),
            ("rendering", "quality=medium"),
            ("layers", "2=Actors"),
            ("autoloads", "Main=main.lua"),
        ] {
            w.group = group;
            settings::apply(&mut w, line)?;
        }
        let project = EditorProject::load(&w.manifest)?;
        assert_eq!(project.scene_roots, [w.root().join(".")]);
        assert!(settings::apply(&mut w, "Main=project.json").is_err());
        w.group = "input";
        assert!(settings::apply(&mut w, "jump=UnknownKey").is_err());
        w.group = "layers";
        assert!(settings::apply(&mut w, "02=Actors").is_err());
        let read = Workspace::new(w.manifest.clone())?;
        assert_eq!(read.settings, w.settings);
        w.group = "layers";
        assert!(settings::apply(&mut w, "33=Invalid").is_err());
        settings::apply(&mut w, "2=")?;
        assert!(w.settings["layers"]["2"].is_null());
        fs::write(&w.manifest, b"{}")?;
        assert!(settings::apply(&mut w, "1=World").is_err());
        assert_eq!(fs::read(w.manifest)?, b"{}");
        Ok(())
    }

    #[test]
    fn palette_indexes_bound_actions_and_matches_multiple_words() -> Result<(), Error> {
        let (_dir, mut w) = fixture()?;
        w.rows = palette::rows();
        w.query = "PROJECT set".into();
        assert_eq!(w.matches()[0].title, "Project Settings");
        w.query = "ctrl+c".into();
        assert!(
            w.matches()
                .iter()
                .any(|r| matches!(r.op, Op::Key(KeyC, true)))
        );
        Ok(())
    }

    fn tab_host(w: Workspace, a: &Path) -> Result<Headless<Desktop>, Error> {
        let project = EditorProject::load(&w.manifest)?;
        let scene = JsonScene::load_checked(a)?;
        let host = Headless::new(
            HeadlessConfig {
                size: [1024, 768],
                ..Default::default()
            },
            |cx| {
                let mut d = Desktop::new(cx, project, Box::new(scene), vec![])?;
                d.attach_workspace(w.manifest, "")?;
                Ok(d)
            },
        )?;
        Ok(host)
    }

    #[test]
    fn parked_tab_reconciles_inherited_prefab_children_on_undo_and_redo() -> Result<(), Error> {
        let (dir, w) = fixture()?;
        let a = dir.path().join("a.json");
        let b = dir.path().join("b.json");
        let base = dir.path().join("base.prefab");
        fs::write(&a, b"{}")?;
        fs::write(&b, b"{}")?;
        fs::write(
            dir.path().join("variant.prefab"),
            r#"{"prefab":"base.prefab","overrides":{}}"#,
        )?;
        let branch = |child: &str| {
            json!({
                "root": amper_edit::Entity::default(),
                "children": { (child): amper_edit::Entity::default() }
            })
            .to_string()
        };
        fs::write(&base, branch("old"))?;
        let mut host = tab_host(w, &a)?;
        let d = host.game();
        let mut w = d.workspace.take().unwrap();
        let source = JsonScene::parse(
            a.clone(),
            br#"{"tree":{"prefab":"variant.prefab","overrides":{}}}"#,
        )?;
        let changes = source
            .ids()
            .into_iter()
            .map(|id| (id.clone(), source.read(&id)))
            .collect();
        d.editor
            .history
            .create_branches(d.scene.as_mut(), changes, &["tree".into()])?;
        assert_eq!(d.scene.ids(), ["tree", "tree/old"]);
        w.switch(d, &b)?;
        fs::write(base, branch("new"))?;
        w.switch(d, &a)?;
        assert_eq!(d.scene.ids(), ["tree", "tree/new"]);
        d.editor.step_history(d.scene.as_mut(), false)?;
        assert!(d.scene.ids().is_empty());
        d.editor.step_history(d.scene.as_mut(), true)?;
        assert_eq!(d.scene.ids(), ["tree", "tree/new"]);
        Ok(())
    }

    #[test]
    fn prefab_publication_undo_survives_tab_switch_and_save_reload() -> Result<(), Error> {
        let (dir, w) = fixture()?;
        let a = dir.path().join("a.json");
        let b = dir.path().join("b.json");
        let file = dir.path().join("lamp.prefab");
        let original = serde_json::to_vec(&amper_edit::Entity::default())?;
        fs::write(&file, &original)?;
        fs::write(&a, b"{}")?;
        fs::write(&b, b"{}")?;
        let mut host = tab_host(w, &a)?;
        let d = host.game();
        let mut w = d.workspace.take().unwrap();
        let sibling = amper_edit::Entity::instance(&a, "lamp.prefab".into())?;
        let mut edited = sibling.clone();
        edited.transform.scale.x = 3.;
        d.editor
            .history
            .set(d.scene.as_mut(), "one", Some(edited.clone()))?;
        d.editor
            .history
            .set(d.scene.as_mut(), "two", Some(sibling.clone()))?;
        amper_edit::apply_to_prefab(d.scene.as_mut(), &mut d.editor.history, "one", |source| {
            source.transform.scale.x = edited.transform.scale.x;
            Ok(())
        })?;
        assert_ne!(fs::read(&file)?, original);
        assert_eq!(d.scene.read("two").unwrap().transform.scale.x, 3.);
        w.switch(d, &b)?;
        w.switch(d, &a)?;
        d.editor.step_history(d.scene.as_mut(), false)?;
        d.scene.save()?;
        let loaded = JsonScene::load_checked(&a)?;
        assert_eq!(fs::read(file)?, original);
        for (id, expected) in [("one", edited), ("two", sibling)] {
            assert_eq!(d.scene.read(id), Some(expected.clone()));
            assert_eq!(loaded.read(id), Some(expected));
        }
        let (cursor, entries) = d.editor.history.timeline();
        assert_eq!(cursor, 2);
        assert_eq!(
            entries.skip(cursor).collect::<Vec<_>>(),
            ["Publish lamp.prefab"]
        );
        Ok(())
    }

    #[test]
    fn save_all_marks_each_success_before_a_conflict() -> Result<(), Error> {
        let (dir, w) = fixture()?;
        let [a, b, c] = ["a.json", "b.json", "c.json"].map(|name| dir.path().join(name));
        for file in [&a, &b, &c] {
            fs::write(file, b"{}")?;
        }
        let mut host = tab_host(w, &a)?;
        let d = host.game();
        let mut w = d.workspace.take().unwrap();
        for next in [&b, &c] {
            d.editor
                .history
                .set(d.scene.as_mut(), "node", Some(Default::default()))?;
            w.switch(d, next)?;
        }
        fs::write(&b, b"external")?;
        assert!(
            w.run(d, Op::SaveAll)
                .unwrap_err()
                .to_string()
                .contains("b.json")
        );
        assert!(!w.tabs[0].dirty);
        assert!(w.tabs[1].dirty);
        assert!(JsonScene::load_checked(&a)?.read("node").is_some());
        assert_eq!(fs::read(&b)?, b"external");
        Ok(())
    }

    #[test]
    fn tabs_keep_history_and_close_protects_unsaved_edits() -> Result<(), Error> {
        let (dir, w) = fixture()?;
        let a = dir.path().join("a.json");
        let b = dir.path().join("b.json");
        fs::write(&a, b"{}")?;
        fs::write(&b, b"{}")?;
        let mut host = tab_host(w, &a)?;
        let d = host.game();
        d.editor
            .history
            .set(d.scene.as_mut(), "node", Some(Default::default()))?;
        let mut w = d.workspace.take().unwrap();
        d.editor.select_many(["node".into()]);
        w.plane.place(d, Vec2::new(1.26, -2.49))?;
        assert_eq!(
            d.scene.read("node").unwrap().transform.translation,
            Vec3::new(1.25, -2.5, 0.)
        );
        d.editor.step_history(d.scene.as_mut(), false)?;
        d.script.set(true);
        w.switch(d, &b)?;
        assert!(!d.script.get());
        assert!(w.dirty());
        assert_eq!(d.editor.history.timeline().0, 0);
        w.switch(d, &a)?;
        assert_eq!(d.editor.history.timeline().0, 1);
        history::seek(d, 0)?;
        assert!(d.scene.read("node").is_none());
        history::seek(d, 1)?;
        w.run(d, Op::Close)?;
        assert!(w.page == Some(Page::Confirm));
        w.run(d, Op::SaveClose)?;
        assert!(JsonScene::load_checked(&a)?.read("node").is_some());
        assert_eq!(d.scene.path(), b);
        w.switch(d, &a)?;
        d.workspace = Some(w);
        host.key(&KeyStroke::text(F3, "", true));
        host.step(2);
        host.key(&KeyStroke::text(KeyX, "x", true));
        host.step(1);
        let d = host.game();
        let mut w = d.workspace.take().unwrap();
        assert!(d.editor.panels.iter().any(|p| p.unsaved()));
        assert!(w.switch(d, &b).is_err());
        w.run(d, Op::Close)?;
        assert!(w.page == Some(Page::Confirm));
        w.run(d, Op::Discard)?;
        assert_eq!(d.scene.path(), b);
        assert!(!a.with_extension("amp").exists());
        d.workspace = Some(w);
        for code in [ControlLeft, ShiftLeft, KeyP] {
            host.key(&KeyStroke::text(code, "", true));
        }
        host.step(2);
        assert!(host.game().workspace.as_ref().unwrap().page == Some(Page::Palette));
        host.key(&KeyStroke::text(Escape, "", true));
        host.step(1);
        assert!(host.game().workspace.as_ref().unwrap().page.is_none());
        Ok(())
    }
}
