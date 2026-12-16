//! Desktop adapter for plugin contributions. Rebuild between frames, never during panel traversal.
use super::*;
use amper_client::editor::IconKind;
use amper_plugin::{Dock as PluginDock, Icon, Registry, Side, Tool, enable, installed, settings};
use std::{cell::Cell, path::PathBuf, rc::Rc};

use amper_edit::Document;
use std::sync::mpsc::{Receiver, TryRecvError};
type Rows = Vec<(String, bool, Option<String>)>;
enum Reply {
    Nodes(Document, Document),
    Scene(amper_plugin::Transaction),
}
type Edit = std::io::Result<Reply>;
pub(super) struct InFlight {
    scene: PathBuf,
    result: Receiver<Edit>,
    revision: Option<u64>,
    selection: Vec<String>,
}
pub(super) type Pending = Rc<Cell<Option<InFlight>>>;
#[derive(Default)]
pub(super) struct Plugins {
    monitor: super::plugins_import::Monitor,
    scripts: std::collections::BTreeMap<(String, String), super::plugin_widget::SharedScript>,
    states: std::collections::BTreeMap<(String, String), Rc<std::cell::RefCell<serde_json::Value>>>,
    tab: Rc<std::cell::RefCell<String>>,
    root: PathBuf,
    pub registry: Registry,
    refresh: Rc<Cell<bool>>,
    loading: Option<Receiver<(Registry, Rows)>>,
    pending: Pending,
}

fn load(
    root: PathBuf,
    mut registry: Registry,
    names: BTreeSet<String>,
    enabled: BTreeSet<String>,
    reserved: BTreeSet<String>,
) -> (Registry, Rows) {
    for name in registry.active.keys().cloned().collect::<Vec<_>>() {
        if !names.contains(&name) || !enabled.contains(&name) {
            registry.unload(&name)
        }
    }
    let mut rows = vec![];
    for name in names {
        let on = enabled.contains(&name);
        let mut error = None;
        if on && let Err(e) = registry.reload_checked(&root.join("addons").join(&name), &reserved) {
            error = Some(if registry.active.contains_key(&name) {
                format!("Keeping last version. {e}")
            } else {
                e.to_string()
            });
        }
        rows.push((name, on, error));
    }
    (registry, rows)
}

fn detach(editor: &mut Editor, registry: &Registry) {
    editor.clear_package_widgets();
    editor.property_tools.clear();
    editor.plugin_handle = None;
    editor.plugin_gizmo = None;
    editor.panels.retain(|p| !p.plugin_panel());
    for ext in registry.active.values() {
        for key in ext.components.keys() {
            editor.unregister_plugin_component(key);
        }
    }
}
impl Desktop {
    pub(super) fn load_plugins(&mut self, root: &Path) {
        self.plugins.root = root.into();
        self.plugins.refresh.set(true);
        self.refresh_plugins();
    }
    pub(super) fn refresh_plugins(&mut self) {
        if self.backup.is_some() {
            return;
        }
        let plugins = &mut self.plugins;
        let editor = &mut self.editor;
        if plugins.loading.is_none()
            && !plugins.refresh.get()
            && plugins
                .monitor
                .tick(&plugins.root, &plugins.registry, editor)
        {
            plugins.refresh.set(true);
        }
        if plugins.refresh.get() || plugins.loading.is_some() {
            plugins.pending.take();
            if plugins.refresh.get() {
                editor.stop_plugin_gestures(self.scene.as_mut());
                plugins.monitor.cancel();
                plugins.loading = None;
            }
        }
        if let Some(job) = plugins.pending.take() {
            if job.scene != self.scene.path()
                || job.revision != self.scene.edit_revision()
                || !job.selection.iter().eq(editor.selection())
            {
                editor.property_error("Scene or selection changed. Plugin edit cancelled");
                return;
            }
            match job.result.try_recv() {
                Err(TryRecvError::Empty) => {
                    plugins.pending.set(Some(job));
                    return;
                }
                Err(_) => editor.property_error("Native tool stopped"),
                Ok(result) => {
                    if let Err(e) = result.and_then(|reply| match reply {
                        Reply::Nodes(a, b) => editor.finish_plugin_edit(self.scene.as_mut(), a, b),
                        Reply::Scene(t) => t.apply(self.scene.as_mut(), &mut editor.history),
                    }) {
                        editor.property_error(&e.to_string())
                    }
                }
            }
        }
        let (registry, rows) = if let Some(job) = plugins.loading.take() {
            match job.try_recv() {
                Ok(v) => v,
                Err(TryRecvError::Empty) => {
                    plugins.loading = Some(job);
                    return;
                }
                Err(_) => {
                    editor.property_error("Plugin loader stopped");
                    return;
                }
            }
        } else {
            if !plugins.refresh.replace(false) {
                return;
            }
            let root = plugins.root.clone();
            let (names, enabled) = match installed(&root).and_then(|n| Ok((n, settings(&root)?))) {
                Ok(v) => v,
                Err(e) => {
                    editor.property_error(&e.to_string());
                    return;
                }
            };
            let registry = plugins.registry.clone();
            let reserved = editor.reserved_components();
            if enabled
                .iter()
                .any(|n| amper_plugin::native(&root.join("addons").join(n)))
            {
                let (tx, rx) = std::sync::mpsc::channel();
                if std::thread::Builder::new()
                    .spawn(move || {
                        let _ = tx.send(load(root, registry, names, enabled, reserved));
                    })
                    .is_ok()
                {
                    let slots: Vec<Panel> = editor
                        .panels
                        .iter()
                        .filter(|p| p.plugin_panel())
                        .map(|p| Box::new(Loading(p.dock(), p.extent())) as Panel)
                        .collect();
                    detach(editor, &plugins.registry);
                    editor.panels.extend(slots);
                    plugins.loading = Some(rx)
                } else {
                    editor.property_error("Cannot start plugin loader")
                }
                return;
            }
            load(root, registry, names, enabled, reserved)
        };
        detach(editor, &plugins.registry);
        plugins.registry = registry;
        if rows.is_empty() {
            return;
        }
        let mut docks = vec![];
        let mut tools = vec![];
        for (name, ext) in &plugins.registry.active {
            for (key, template) in &ext.components {
                let icon = match template.icon {
                    Icon::Mesh => IconKind::Mesh,
                    Icon::Light => IconKind::Light,
                    Icon::Prefab => IconKind::Prefab,
                    Icon::Entity => IconKind::Entity,
                };
                editor.register_component(key, template.fields.clone());
                editor.plugin_icons.insert(key.clone(), icon);
            }
            for spec in &ext.widgets {
                let dock = match spec.side {
                    Side::Left => Dock::Left,
                    Side::Right => Dock::Right,
                    Side::Bottom => Dock::Bottom,
                };
                if let Some(source) = &spec.script {
                    let key = (name.clone(), spec.name.clone());
                    let control = plugins.scripts.entry(key).or_insert_with(|| {
                        super::plugin_widget::SharedScript::new(
                            source,
                            format!("{name}/{}", spec.name),
                        )
                    });
                    control.reload(source);
                    editor.package_widget(
                        dock,
                        spec.extent,
                        spec.property.clone(),
                        control.clone(),
                    );
                } else if let Some(session) = plugins.registry.session(name) {
                    let action = ext
                        .tools
                        .iter()
                        .find(|t| Some(&t.label) == spec.action.as_ref())
                        .cloned();
                    let widget = super::plugin_widget::Remote::new(
                        session.clone(),
                        spec.name.clone(),
                        plugins
                            .states
                            .entry((name.clone(), spec.name.clone()))
                            .or_default()
                            .clone(),
                        action,
                        plugins.pending.clone(),
                    );
                    editor.package_widget(dock, spec.extent, spec.property.clone(), widget);
                }
            }
            for dock in &ext.docks {
                let buttons = dock
                    .buttons
                    .iter()
                    .filter_map(|label| ext.tools.iter().find(|t| &t.label == label).cloned())
                    .collect();
                docks.push(DockTab {
                    identity: format!("{name}/{}", dock.title),
                    dock: dock.clone(),
                    buttons,
                    session: plugins.registry.session(name),
                    last: None,
                    update: None,
                    text: None,
                });
            }
            for tool in &ext.tools {
                if let Some([component, key]) = &tool.property {
                    let action = tool.clone();
                    let pending = plugins.pending.clone();
                    let decrease = if let amper_plugin::Action::Step(step) = tool.action {
                        let mut less = tool.clone();
                        less.action = amper_plugin::Action::Step(-step);
                        Some(action_callback(less, pending.clone()))
                    } else {
                        None
                    };
                    editor.property_tools.insert(
                        (component.clone(), key.clone()),
                        amper_client::editor::PropertyTool {
                            decrease,
                            label: tool.label.clone(),
                            edit: action_callback(action, pending),
                        },
                    );
                } else {
                    tools.push(tool.clone())
                }
            }
        }
        if plugins
            .registry
            .active
            .values()
            .any(|v| !v.imports.is_empty())
        {
            editor.panels.push(plugins.monitor.panel());
        }
        if !docks.is_empty() {
            editor.panels.push(Box::new(DockPanel {
                index: docks
                    .iter()
                    .position(|d| d.identity == *plugins.tab.borrow())
                    .unwrap_or(0),
                tab: plugins.tab.clone(),
                docks,
                pending: plugins.pending.clone(),
            }));
        }
        editor.panels.push(Box::new(Settings {
            page: 0,
            pending: plugins.pending.clone(),
            root: plugins.root.clone(),
            rows,
            tools,
            refresh: plugins.refresh.clone(),
            open: false,
        }));
    }
    pub(super) fn suspend_plugins(&mut self) {
        self.editor.stop_plugin_gestures(self.scene.as_mut());
        self.plugins.monitor.cancel();
        self.plugins.pending.take();
        detach(&mut self.editor, &self.plugins.registry);
        self.plugins.refresh.set(true);
    }
}
impl Plugins {
    pub(super) fn ready(&self) -> bool {
        self.loading.is_none() && !self.refresh.get() && !self.registry.active.is_empty()
    }
    pub(super) fn gizmo_action(&self, tool: Tool) -> Rc<amper_client::editor::PropertyEdit> {
        action_callback(tool, self.pending.clone())
    }
}
impl Desktop {
    pub(super) fn plugin_command(&mut self, name: &str, label: &str) -> Result<(), Error> {
        if !self.plugins.ready() {
            return Err("Plugins are reloading".into());
        }
        let tool = self
            .plugins
            .registry
            .active
            .get(name)
            .and_then(|ext| {
                ext.tools
                    .iter()
                    .find(|tool| tool.label == label && tool.property.is_none())
            })
            .ok_or("Plugin command is no longer available")?;
        run(
            tool,
            &mut self.editor,
            self.scene.as_mut(),
            &self.plugins.pending,
        );
        Ok(())
    }
    pub(super) fn plugin_key(&mut self, code: KeyCode) -> bool {
        if self.backup.is_some() || self.script.get() || !self.plugins.ready() {
            return false;
        }
        let key = format!("{code:?}");
        let Some(tool) = self
            .plugins
            .registry
            .active
            .values()
            .flat_map(|e| &e.tools)
            .find(|t| t.shortcut.as_ref() == Some(&key))
        else {
            return false;
        };
        run(
            tool,
            &mut self.editor,
            self.scene.as_mut(),
            &self.plugins.pending,
        );
        true
    }
}
fn action_callback(tool: Tool, pending: Pending) -> Rc<amper_client::editor::PropertyEdit> {
    Rc::new(move |editor, scene| run(&tool, editor, scene, &pending))
}
pub(super) fn run(
    tool: &Tool,
    editor: &mut Editor,
    scene: &mut dyn SceneAdapter,
    pending: &Pending,
) {
    run_with_actions(tool, editor, scene, pending, serde_json::Value::Null)
}
pub(super) fn run_with_actions(
    tool: &Tool,
    editor: &mut Editor,
    scene: &mut dyn SceneAdapter,
    pending: &Pending,
    actions: serde_json::Value,
) {
    if matches!(
        tool.action,
        amper_plugin::Action::Bound(..) | amper_plugin::Action::Scene(..)
    ) {
        if let Some(job) = pending.take() {
            pending.set(Some(job));
            editor.property_error("A plugin tool is already running");
            return;
        }
        let before: Document = editor
            .selection()
            .filter_map(|id| scene.read(id).map(|e| (id.clone(), e)))
            .collect();
        let request = if let amper_plugin::Action::Scene(name, session) = &tool.action {
            let Ok(doc) = amper_plugin::snapshot_scene(scene) else {
                editor.property_error("Cannot snapshot scene");
                return;
            };
            Some((session.clone(), name.clone(), doc))
        } else {
            None
        };
        if request.is_none() && before.is_empty() {
            editor.property_error("Select a node");
            return;
        }
        let tool = tool.clone();
        let (tx, rx) = std::sync::mpsc::channel();
        if std::thread::Builder::new()
            .spawn(move || {
                if let Some((session,name,doc))=request{
                let result=session.request(serde_json::json!({"event":"transaction","tool":name,"scene":doc,"selected":before,"actions":actions})).and_then(|bytes|session.transaction(&bytes).map(Reply::Scene));
                let _=tx.send(result);return
                }
                let mut after = before.clone();
                let result = after
                    .iter_mut()
                    .try_for_each(|(id, e)| tool.widget_edit(id,e,&actions));
                let _ = tx.send(result.map(|()| Reply::Nodes(before, after)));
            })
            .is_ok()
        {
            pending.set(Some(InFlight {
                result: rx,
                scene: scene.path().to_owned(),
                revision: scene.edit_revision(),
                selection: editor.selection().cloned().collect(),
            }))
        } else {
            editor.property_error("Cannot start native tool")
        }
    } else if let Err(e) = editor.edit_selection(scene, |e| tool.edit(e)) {
        editor.property_error(&e.to_string())
    }
}
pub(super) fn row(cx: &mut PanelCx<'_>, b: Bounds, index: usize, text: &str, accent: bool) -> bool {
    let y = b.y + index as f32 * 25.;
    if y + 25. > b.y + b.height {
        return false;
    }
    let hover = cx
        .cursor
        .is_some_and(|p| p.x >= b.x && p.x < b.x + b.width && p.y >= y && p.y < y + 25.);
    let color = if hover {
        [1.; 4]
    } else if accent {
        [0.28, 0.86, 1., 1.]
    } else {
        [0.75, 0.82, 0.92, 1.]
    };
    cx.frame.labels.push((
        Vec2::new(b.x + 12., y + 4.),
        text.chars().take(((b.width - 22.) / 8.) as usize).collect(),
        color,
    ));
    hover && cx.pressed
}
pub(super) fn background(cx: &mut PanelCx<'_>, b: Bounds) {
    cx.frame
        .panels
        .push(Rect::new(Vec2::new(b.x, b.y), Vec2::new(b.width, b.height)));
}
struct DockTab {
    identity: String,
    dock: PluginDock,
    buttons: Vec<Tool>,
    session: Option<std::sync::Arc<amper_plugin::Snapshot>>,
    last: Option<Vec<String>>,
    update: Option<Receiver<std::io::Result<String>>>,
    text: Option<String>,
}
impl DockTab {
    fn observe(&mut self, cx: &mut PanelCx<'_>) {
        let Some(session) = &self.session else { return };
        if !self.dock.on_selection {
            return;
        }
        if let Some(rx) = self.update.take() {
            match rx.try_recv() {
                Ok(Ok(text)) => self.text = Some(text),
                Ok(Err(e)) => cx.editor.property_error(&e.to_string()),
                Err(TryRecvError::Empty) => {
                    self.update = Some(rx);
                    return;
                }
                Err(_) => cx.editor.property_error("Selection callback stopped"),
            }
        }
        if self
            .last
            .as_ref()
            .is_some_and(|last| last.iter().eq(cx.editor.selection()))
        {
            return;
        }
        let ids: Vec<_> = cx.editor.selection().cloned().collect();
        let selected: Document = ids
            .iter()
            .filter_map(|id| cx.scene.read(id).map(|e| (id.clone(), e)))
            .collect();
        self.last = Some(ids);
        let scene = cx.scene.ids();
        let title = self.dock.title.clone();
        let session = session.clone();
        let (tx, rx) = std::sync::mpsc::channel();
        if std::thread::Builder::new()
            .spawn(move || {
                let _ = tx.send(session.selection(title, scene, selected));
            })
            .is_ok()
        {
            self.update = Some(rx)
        }
    }
}
struct DockPanel {
    tab: Rc<std::cell::RefCell<String>>,
    docks: Vec<DockTab>,
    index: usize,
    pending: Pending,
}
impl EditorPanel<PanelCx<'_>> for DockPanel {
    fn plugin_panel(&self) -> bool {
        true
    }
    fn dock(&self) -> Dock {
        match self.docks[self.index].dock.side {
            Side::Left => Dock::Left,
            Side::Right => Dock::Right,
            Side::Bottom => Dock::Bottom,
        }
    }
    fn extent(&self) -> f32 {
        if matches!(self.dock(), Dock::Bottom) {
            54.
        } else {
            180.
        }
    }
    fn show(&mut self, cx: &mut PanelCx<'_>, b: Bounds) {
        background(cx, b);
        self.docks[self.index].observe(cx);
        let DockTab {
            dock,
            buttons,
            text,
            ..
        } = &self.docks[self.index];
        let title = if self.docks.len() > 1 {
            format!(
                "{}  ({}/{})  >",
                dock.title,
                self.index + 1,
                self.docks.len()
            )
        } else {
            dock.title.clone()
        };
        if row(cx, b, 0, &title, true) {
            self.index = (self.index + 1) % self.docks.len();
            *self.tab.borrow_mut() = self.docks[self.index].identity.clone();
            return;
        }
        let bottom = matches!(dock.side, Side::Bottom);
        let width = if bottom {
            b.width / (1 + buttons.len()) as f32
        } else {
            b.width
        };
        row(
            cx,
            Bounds { width, ..b },
            1,
            &text.as_ref().unwrap_or(&dock.text).replace(
                "{selected}",
                cx.editor.selected.as_deref().unwrap_or("No selection"),
            ),
            false,
        );
        for (i, tool) in buttons.iter().enumerate() {
            let (x, n) = if bottom {
                (b.x + (i + 1) as f32 * width, 1)
            } else {
                (b.x, i + 2)
            };
            if row(
                cx,
                Bounds { x, width, ..b },
                n,
                &format!("[ {} ]", tool.label),
                true,
            ) {
                run(tool, cx.editor, cx.scene, &self.pending)
            }
        }
    }
}
struct Settings {
    page: usize,
    pending: Pending,
    root: PathBuf,
    rows: Vec<(String, bool, Option<String>)>,
    tools: Vec<Tool>,
    refresh: Rc<Cell<bool>>,
    open: bool,
}
impl EditorPanel<PanelCx<'_>> for Settings {
    fn open_tool(&mut self, name: &str) -> bool {
        if name != "Plugins" {
            return false;
        }
        self.open = true;
        self.page = 0;
        true
    }
    fn plugin_panel(&self) -> bool {
        true
    }
    fn dock(&self) -> Dock {
        Dock::Bottom
    }
    fn extent(&self) -> f32 {
        let count = if self.open {
            self.rows.len()
        } else {
            self.tools.len()
        };
        25. * (1 + count.min(2) + usize::from(count > 2) + usize::from(self.open)) as f32
    }
    fn show(&mut self, cx: &mut PanelCx<'_>, b: Bounds) {
        background(cx, b);
        let failed = self.rows.iter().any(|r| r.2.is_some());
        if row(
            cx,
            b,
            0,
            if self.open {
                "Project Settings   /   Plugins    -"
            } else if failed {
                "Project Settings   /   Plugins    +    Load error"
            } else {
                "Project Settings   /   Plugins    +"
            },
            true,
        ) {
            self.page = 0;
            self.open = !self.open;
            return;
        }
        let count = if self.open {
            self.rows.len()
        } else {
            self.tools.len()
        };
        if count > 2
            && row(
                cx,
                b,
                3,
                &format!("Next page    {} / {}", self.page + 1, count.div_ceil(2)),
                true,
            )
        {
            self.page = (self.page + 1) % count.div_ceil(2);
            return;
        }
        if self.open {
            for (i, (name, on, error)) in self.rows.iter().skip(self.page * 2).take(2).enumerate() {
                let label = format!(
                    "{}   {}    {}",
                    if *on { "[x]" } else { "[ ]" },
                    name,
                    error.as_deref().unwrap_or("")
                );
                if row(cx, b, i + 1, &label, false) {
                    match enable(&self.root, name, !on) {
                        Ok(()) => self.refresh.set(true),
                        Err(e) => cx.editor.property_error(&e.to_string()),
                    }
                }
            }
            if row(
                cx,
                b,
                count.min(2) + 1 + usize::from(count > 2),
                "Reload plugins",
                true,
            ) {
                self.refresh.set(true)
            }
        } else {
            for (i, tool) in self.tools.iter().skip(self.page * 2).take(2).enumerate() {
                let label = format!(
                    "Tools   /   {}    {}",
                    tool.label,
                    tool.shortcut.as_deref().unwrap_or("")
                );
                if row(cx, b, i + 1, &label, false) {
                    run(tool, cx.editor, cx.scene, &self.pending)
                }
            }
        }
    }
}
struct Loading(Dock, f32);
impl EditorPanel<PanelCx<'_>> for Loading {
    fn plugin_panel(&self) -> bool {
        true
    }
    fn dock(&self) -> Dock {
        self.0
    }
    fn extent(&self) -> f32 {
        self.1
    }
    fn show(&mut self, cx: &mut PanelCx<'_>, b: Bounds) {
        background(cx, b);
        row(cx, b, 0, "Reloading…", false);
    }
}
