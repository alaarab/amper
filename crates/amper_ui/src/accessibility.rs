//! Semantics for retained screens. Read after layout, including in headless tools.
use super::{Ui, WidgetKind};
use accesskit::{Action, ActionData, ActionRequest, Node, NodeId, Role, Tree, TreeId, TreeUpdate};
use std::collections::BTreeMap;

const ROOT: NodeId = NodeId(0);
fn role(kind: WidgetKind) -> Role {
    use WidgetKind::*;
    match kind {
        Box | Nine => Role::GenericContainer,
        Text => Role::Label,
        Image | Icon => Role::Image,
        Button => Role::Button,
        Toggle => Role::CheckBox,
        Slider => Role::Slider,
        Select => Role::ComboBox,
        List | Repeat => Role::List,
        Scroll => Role::ScrollView,
        TextInput => Role::TextInput,
        Progress | Bar | Radial => Role::ProgressIndicator,
        Tooltip => Role::Tooltip,
        Custom => Role::Group,
    }
}
fn option_id(node: crate::NodeRef, index: usize) -> NodeId {
    NodeId((1 << 61) | (u64::from(node.0) << 29) | index as u64)
}
fn id(node: crate::NodeRef) -> NodeId {
    NodeId(u64::from(node.0) + 1)
}
/// How soon a screen reader in the browser speaks a change to this node.
#[cfg(any(test, target_arch = "wasm32"))]
fn aria_live(live: accesskit::Live) -> &'static str {
    match live {
        accesskit::Live::Off => "off",
        accesskit::Live::Polite => "polite",
        accesskit::Live::Assertive => "assertive",
    }
}

#[cfg(any(test, target_arch = "wasm32"))]
struct BrowserTree {
    inputs: Option<u64>,
    tree: TreeUpdate,
}

#[cfg(any(test, target_arch = "wasm32"))]
impl Ui {
    // Read the composed text (including translations) and the final focusability
    // after queued input. Layout alone misses edits and changes of focus.
    fn browser_inputs(&self) -> Option<u64> {
        use std::hash::{Hash, Hasher};
        #[cfg(feature = "dev")]
        {
            let editor = &self.editor_access;
            if editor.dialog.is_some()
                || editor.focus.is_some()
                || !editor.scene.is_empty()
                || !editor.fields.is_empty()
                || !editor.labels.is_empty()
            {
                return None;
            }
        }
        let mut hash = std::collections::hash_map::DefaultHasher::new();
        self.focused().map(|p| self.instance(p).id).hash(&mut hash);
        let screen = self.focus_screen();
        for &p in &self.placed {
            if !self.in_scope(p.screen) || p.opacity <= 0. {
                continue;
            }
            let spec = self.spec(p);
            // A custom widget can read arbitrary model or private state.
            if spec.widget.is_some() {
                return None;
            }
            let inst = self.instance(p);
            (
                p.screen,
                p.i,
                inst.id,
                inst.parent,
                p.enabled,
                self.focusable(p) && screen == Some(p.screen),
            )
                .hash(&mut hash);
            (
                std::mem::discriminant(&spec.kind),
                spec.password,
                spec.interactive,
                &spec.name,
                &spec.accessible_name,
                &spec.accessible_description,
                spec.state.is_some(),
                spec.tab.is_some(),
                &spec.options,
            )
                .hash(&mut hash);
            (
                &inst.run.text,
                inst.selected,
                inst.value.to_bits(),
                inst.scroll.to_bits(),
            )
                .hash(&mut hash);
            if spec.kind == WidgetKind::TextInput && !spec.password {
                inst.edit.as_ref().map(|edit| &edit.value).hash(&mut hash);
            }
        }
        Some(hash.finish())
    }

    fn browser_update(&self, previous: Option<&mut BrowserTree>) -> Option<BrowserTree> {
        let inputs = self.browser_inputs();
        if inputs.is_some() && previous.as_ref().is_some_and(|last| last.inputs == inputs) {
            return None;
        }
        let tree = self.browser_tree();
        if let Some(last) = previous
            && last.tree == tree
        {
            last.inputs = inputs;
            return None;
        }
        Some(BrowserTree { inputs, tree })
    }
}

// A field being edited belongs to the page until focus leaves it.
#[cfg(any(test, target_arch = "wasm32"))]
fn sync_browser_field(
    node: &Node,
    active: bool,
    read: impl FnOnce() -> String,
    write: impl FnOnce(&str),
) {
    if !active
        && let Some(value) = node.value()
        && read() != value
    {
        write(value);
    }
}

impl Ui {
    /// Dispatch after clearing last frame's actions. MenuActions does this automatically.
    pub fn dispatch_accessibility(&mut self) -> bool {
        if self.access_requests.is_empty() {
            return false;
        }
        let mut pending = std::mem::take(&mut self.access_requests);
        let mut consumed = false;
        for request in pending.drain(..) {
            consumed |= self.accessibility_action(request);
        }
        self.access_requests = pending;
        consumed
    }
    fn receive_accessibility(&mut self, requests: impl Iterator<Item = ActionRequest>) {
        // Hosts without MenuActions still get focus and changes on the next frame.
        self.dispatch_accessibility();
        let blocked = self.blocked();
        for request in requests.take(super::MAX_ACTIONS) {
            if request.target_node.0 >= 1 << 63
                || (cfg!(target_arch = "wasm32") && request.action == Action::Focus)
            {
                self.accessibility_action(request);
                continue;
            }
            // It would come through once the transition is over.
            if !blocked || request.action == Action::Focus {
                self.access_requests.push(request);
            }
        }
    }
    /// Whether a pointer press moved the focus to `focus`. The browser's keyboard then stays
    /// on the canvas: taking it away would blur the canvas and cancel the press.
    #[cfg(any(test, target_arch = "wasm32"))]
    fn focused_by_pointer(&self, focus: NodeId) -> bool {
        self.pointer_focus.map(id) == Some(focus)
    }
    #[cfg(any(test, target_arch = "wasm32", target_os = "ios"))]
    pub(crate) fn editing_label(&self) -> &str {
        let Some(p) = self.focused() else {
            return "Game text input";
        };
        let spec = self.spec(p);
        if spec.accessible_name.is_empty() {
            &spec.name
        } else {
            &spec.accessible_name
        }
    }
    // The browser uses fixed, hidden elements. Keep geometry for focusability and
    // custom widgets, then discard it before comparing or storing mirror nodes.
    #[cfg(any(test, target_arch = "wasm32"))]
    fn browser_tree(&self) -> TreeUpdate {
        let mut tree = self.accessibility_tree();
        for (_, node) in &mut tree.nodes {
            node.clear_bounds();
        }
        tree
    }
    pub fn accessibility_tree(&self) -> TreeUpdate {
        let mut nodes = vec![(ROOT, Node::new(Role::Window))];
        #[cfg(feature = "dev")]
        if let Some(message) = &self.editor_access.dialog {
            let dialog = scene_key("close");
            nodes[0].1.push_child(dialog);
            let mut alert = Node::new(Role::AlertDialog);
            alert.set_label(message.as_str());
            alert.set_modal();
            alert.set_live(accesskit::Live::Assertive);
            for (name, _) in CLOSE_ACTIONS {
                let id = scene_key(name);
                let mut button = Node::new(Role::Button);
                button.set_label(name);
                button.add_action(Action::Focus);
                button.add_action(Action::Click);
                alert.push_child(id);
                nodes.push((id, button));
            }
            nodes.push((dialog, alert));
            return TreeUpdate {
                nodes,
                tree: Some(Tree::new(ROOT)),
                tree_id: TreeId::ROOT,
                focus: self
                    .editor_access
                    .focus
                    .unwrap_or_else(|| scene_key("Cancel")),
            };
        }
        let mut parents = BTreeMap::new();
        let mut focus = ROOT;
        let focused = self.focused().map(|p| self.instance(p).id);
        for &p in &self.placed {
            if !self.in_scope(p.screen) || p.opacity <= 0. {
                continue;
            }
            let inst = self.instance(p);
            let spec = self.spec(p);
            let key = id(inst.id);
            let mut n = Node::new(if spec.password {
                Role::PasswordInput
            } else if spec.interactive && !spec.kind.focusable() {
                Role::Button
            } else {
                role(spec.kind)
            });
            let rect = p.rotation.bounds(p.rect);
            let end = rect.min + rect.size;
            n.set_bounds(accesskit::Rect::new(
                rect.min.x.into(),
                rect.min.y.into(),
                end.x.into(),
                end.y.into(),
            ));
            let text = inst.run.text.as_str();
            let label = match spec.kind {
                WidgetKind::Text | WidgetKind::Button | WidgetKind::Toggle if !text.is_empty() => {
                    text
                }
                _ => &spec.name,
            };
            let combined;
            let label = if spec.accessible_name.is_empty() {
                label
            } else if matches!(spec.kind, WidgetKind::Button | WidgetKind::Toggle)
                && !text.is_empty()
                && text != spec.accessible_name
            {
                combined = format!("{}: {text}", spec.accessible_name);
                &combined
            } else {
                &spec.accessible_name
            };
            if !spec.accessible_description.is_empty() {
                n.set_description(spec.accessible_description.as_str());
            }
            if spec.name == "subtitles" {
                n.set_live(accesskit::Live::Polite)
            }
            if !label.is_empty() {
                if spec.kind == WidgetKind::Text {
                    n.set_value(label)
                } else {
                    n.set_label(label)
                }
            }
            if !p.enabled {
                n.set_disabled()
            }
            if spec.state.is_some() || spec.tab.is_some() {
                n.set_selected(inst.selected)
            }
            match spec.kind {
                WidgetKind::Toggle => n.set_toggled((inst.value > 0.5).into()),
                WidgetKind::Select => {
                    n.set_value(text);
                    n.set_expanded(true);
                    for (index, option) in spec.options.iter().enumerate() {
                        let option_key = option_id(inst.id, index);
                        let mut child = Node::new(Role::ListBoxOption);
                        child.set_label(option.as_str());
                        child.set_selected(index == inst.value as usize);
                        if self.focusable(p) && self.focus_screen() == Some(p.screen) {
                            child.add_action(Action::Click)
                        } else {
                            child.set_disabled()
                        }
                        n.push_child(option_key);
                        nodes.push((option_key, child));
                    }
                }
                WidgetKind::TextInput if !spec.password => {
                    if let Some(edit) = &inst.edit {
                        n.set_value(edit.value.as_str())
                    }
                }
                WidgetKind::Slider
                | WidgetKind::Progress
                | WidgetKind::Bar
                | WidgetKind::Radial => {
                    n.set_numeric_value(inst.value.into());
                    n.set_min_numeric_value(0.);
                    n.set_max_numeric_value(1.);
                }
                _ => (),
            }
            if p.enabled && spec.kind.scrolls() {
                n.add_action(Action::ScrollDown);
                n.add_action(Action::ScrollUp);
                n.set_scroll_y(inst.scroll.into());
            }
            if self.focusable(p) && self.focus_screen() == Some(p.screen) {
                if focused == Some(inst.id) {
                    focus = key
                }
                n.add_action(Action::Focus);
                match spec.kind {
                    WidgetKind::Slider => {
                        for action in [Action::Increment, Action::Decrement, Action::SetValue] {
                            n.add_action(action)
                        }
                    }
                    WidgetKind::TextInput => n.add_action(Action::SetValue),
                    _ => n.add_action(Action::Click),
                }
            }
            let parent: usize = inst
                .parent
                .and_then(|i| parents.get(&(p.screen.0, i)).copied())
                .unwrap_or(0);
            if spec.kind == WidgetKind::Tooltip && parent != 0 {
                if let Some(i) = inst.parent {
                    let screen = self.screen(p.screen).unwrap();
                    let owner = &screen.dom.instances[i];
                    let button = &screen.doc.nodes[owner.def];
                    if button.kind == WidgetKind::Button
                        && button.accessible_name.is_empty()
                        && owner.run.text.is_empty()
                        && !text.is_empty()
                    {
                        nodes[parent].1.set_label(text);
                    }
                }
                nodes[parent].1.push_described_by(key);
                if !text.is_empty() && nodes[parent].1.label().is_none_or(str::is_empty) {
                    nodes[parent].1.set_label(text);
                }
                if !text.is_empty() {
                    n.set_value(text);
                }
            }
            if spec.tab.is_some() && spec.kind == WidgetKind::Button {
                n.set_role(Role::Tab);
                nodes[parent].1.set_role(Role::TabList);
            }
            if nodes[parent].1.role() == Role::List && n.role() == Role::GenericContainer {
                n.set_role(Role::ListItem);
            }
            if let Some(widget) = spec.widget.and_then(|index| self.widgets.get_index(index)) {
                widget.1.accessibility(inst.id, &self.model, &mut n);
            }
            nodes[parent].1.push_child(key);
            parents.insert((p.screen.0, p.i), nodes.len());
            nodes.push((key, n));
        }
        #[cfg(feature = "dev")]
        if self.top(crate::LayerName::Modal).is_none() {
            if !self.editor_access.scene.is_empty() {
                let root = scene_key("scene");
                let mut tree = Node::new(Role::Tree);
                tree.set_label("Scene");
                let mut branches = BTreeMap::new();
                for item in &self.editor_access.scene {
                    let mut n = Node::new(Role::TreeItem);
                    n.set_label(item.name.as_str());
                    n.set_bounds(item.bounds);
                    n.add_action(Action::Focus);
                    n.set_selected(item.selected);
                    if let Some(open) = item.open {
                        n.set_expanded(open)
                    }
                    n.add_action(Action::Click);
                    for (action, label, on) in item.controls() {
                        let key = item.key(action);
                        n.push_child(key);
                        let mut control = Node::new(Role::CheckBox);
                        control.set_label(format!("{label} {}", item.name));
                        control.set_toggled(on.into());
                        let mut bounds = item.bounds;
                        let unit = bounds.width() / 294.;
                        let x = match action {
                            SceneAction::Expand => item.disclosure,
                            SceneAction::Visibility => 242.,
                            SceneAction::Lock => 266.,
                            SceneAction::Multi => item.disclosure + 20.,
                            SceneAction::Select => unreachable!(),
                        };
                        bounds.x0 = x * unit;
                        bounds.x1 = (x + 20.) * unit;
                        control.set_bounds(bounds);
                        control.add_action(Action::Focus);
                        control.add_action(Action::Click);
                        nodes.push((key, control));
                    }
                    branches.insert(item.name.as_str(), nodes.len());
                    nodes.push((item.key(SceneAction::Select), n));
                }
                for item in &self.editor_access.scene {
                    let key = item.key(SceneAction::Select);
                    if let Some(i) = item
                        .name
                        .rsplit_once('/')
                        .and_then(|(p, _)| branches.get(p))
                    {
                        nodes[*i].1.push_child(key);
                    } else {
                        tree.push_child(key)
                    }
                }
                nodes[0].1.push_child(root);
                nodes.push((root, tree));
            }
            let mut inspector = Node::new(Role::Group);
            inspector.set_label("Inspector");
            for field in &self.editor_access.fields {
                let key = field.key();
                let mut n = Node::new(match field.kind {
                    FieldKind::Edit => Role::TextInput,
                    FieldKind::Toggle => Role::CheckBox,
                    FieldKind::Button | FieldKind::Fold(_) => Role::Button,
                });
                n.set_bounds(field.bounds);
                n.set_label(field.name.as_str());
                n.set_value(field.value.as_str());
                match field.kind {
                    FieldKind::Toggle => n.set_toggled(match field.value.as_str() {
                        "true" => accesskit::Toggled::True,
                        "false" => accesskit::Toggled::False,
                        _ => accesskit::Toggled::Mixed,
                    }),
                    FieldKind::Fold(open) => n.set_expanded(open),
                    _ => (),
                }
                if field.disabled {
                    n.set_disabled()
                } else {
                    n.add_action(Action::Focus);
                    n.add_action(if field.kind == FieldKind::Edit {
                        Action::SetValue
                    } else {
                        Action::Click
                    });
                }
                inspector.push_child(key);
                nodes.push((key, n));
            }
            if !inspector.children().is_empty() {
                let key = scene_key("inspector");
                nodes[0].1.push_child(key);
                nodes.push((key, inspector));
            }
            for (i, (pos, text, scale)) in self.editor_access.labels.iter().enumerate() {
                let key = NodeId((1 << 62) + i as u64);
                let mut n = Node::new(Role::Label);
                n.set_value(text.as_str());
                n.set_bounds(accesskit::Rect::new(
                    pos.x.into(),
                    pos.y.into(),
                    (pos.x + text.chars().count() as f32 * 8. * scale).into(),
                    (pos.y + 16. * scale).into(),
                ));
                nodes[0].1.push_child(key);
                nodes.push((key, n));
            }
        }
        #[cfg(feature = "dev")]
        if let Some(key) = self.editor_access.focus
            && nodes.iter().any(|(k, _)| *k == key)
        {
            focus = key;
        }
        TreeUpdate {
            nodes,
            tree: Some(Tree::new(ROOT)),
            tree_id: TreeId::ROOT,
            focus,
        }
    }
    /// The visible controls as plain JSON for `amper agent`, with ids for [`Self::request_click`].
    /// A password field's value is left out.
    pub fn accessibility_json(&self) -> serde_json::Value {
        let tree = self.accessibility_tree();
        tree.nodes
            .iter()
            .filter(|(key, _)| *key != ROOT)
            .map(|(key, node)| {
                let value = (node.role() != Role::PasswordInput)
                    .then(|| node.value().map(str::to_owned))
                    .flatten();
                (key, node, value)
            })
            // Layout boxes say nothing to an agent and outnumber the controls.
            .filter(|(_, node, value)| {
                node.label().is_some() || value.is_some() || node.supports_action(Action::Click)
            })
            .map(|(key, node, value)| {
                serde_json::json!({
                    "id": key.0.to_string(),
                    "role": format!("{:?}", node.role()),
                    "label": node.label(),
                    "value": value,
                    "disabled": node.is_disabled(),
                    "focused": tree.focus == *key,
                    "clickable": node.supports_action(Action::Click),
                    "bounds": node.bounds().map(|r| [r.x0, r.y0, r.x1, r.y1]),
                })
            })
            .collect()
    }
    /// Presses a control as assistive technology would, on the next frame. False when the control
    /// is gone, disabled or takes no press, and while a screen transition blocks input.
    pub fn request_click(&mut self, node: u64) -> bool {
        let target_node = NodeId(node);
        let pressable = !self.blocked()
            && self.accessibility_tree().nodes.iter().any(|(key, node)| {
                *key == target_node && node.supports_action(Action::Click) && !node.is_disabled()
            });
        if pressable {
            self.receive_accessibility(std::iter::once(ActionRequest {
                action: Action::Click,
                target_tree: TreeId::ROOT,
                target_node,
                data: None,
            }));
        }
        pressable
    }
    pub fn accessibility_action(&mut self, request: ActionRequest) -> bool {
        if request.target_tree != TreeId::ROOT {
            return false;
        }
        self.pointer_focus = None;
        #[cfg(feature = "dev")]
        if self.editor_access.dialog.is_some() {
            for (label, decision) in CLOSE_ACTIONS {
                if request.target_node == scene_key(label) {
                    match request.action {
                        Action::Focus => self.editor_access.focus = Some(request.target_node),
                        Action::Click => self.editor_access.decision = Some(decision),
                        _ => return false,
                    }
                    return true;
                }
            }
            return false;
        }
        #[cfg(feature = "dev")]
        if self.top(crate::LayerName::Modal).is_none()
            && let Some(field) = self
                .editor_access
                .fields
                .iter()
                .find(|f| !f.disabled && f.key() == request.target_node)
        {
            if request.action == Action::Focus {
                self.editor_access.focus = Some(request.target_node);
                self.editor_access.reveal = true;
                return true;
            }
            let value = match (field.kind != FieldKind::Edit, request.action, request.data) {
                (true, Action::Click, _) => None,
                (false, Action::SetValue, Some(ActionData::Value(v))) => Some(v.into_string()),
                _ => return false,
            };
            self.editor_access
                .pending
                .push_back(EditorRequest::Edit(field.clone(), value));
            return true;
        }
        #[cfg(feature = "dev")]
        if matches!(request.action, Action::Click | Action::Focus)
            && self.top(crate::LayerName::Modal).is_none()
        {
            for item in &self.editor_access.scene {
                for action in
                    std::iter::once(SceneAction::Select).chain(item.controls().map(|(a, _, _)| a))
                {
                    if item.key(action) == request.target_node {
                        if request.action == Action::Focus {
                            self.editor_access.focus = Some(request.target_node);
                            self.editor_access.reveal = true;
                            return true;
                        }
                        self.editor_access
                            .pending
                            .push_back(EditorRequest::Scene(item.name.clone(), action));
                        return true;
                    }
                }
            }
        }
        // As for a pointer or a key. The focus may move: a screen reader or a browser already did.
        if self.blocked() && request.action != Action::Focus {
            return false;
        }
        if request.target_node.0 >> 61 == 1 && request.action == Action::Click {
            let index = (request.target_node.0 & ((1 << 29) - 1)) as usize;
            let Some(p) = self
                .placed
                .iter()
                .copied()
                .find(|&p| option_id(self.instance(p).id, index) == request.target_node)
            else {
                return false;
            };
            if self.spec(p).kind != WidgetKind::Select
                || index >= self.spec(p).options.len()
                || self.focus_screen() != Some(p.screen)
                || !self.in_scope(p.screen)
                || !self.focusable(p)
            {
                return false;
            }
            self.focus(self.instance(p).id);
            self.change(p, index as f32, None);
            return true;
        }
        let Some(p) = self
            .placed
            .iter()
            .copied()
            .find(|&p| id(self.instance(p).id) == request.target_node)
        else {
            return false;
        };
        if !self.in_scope(p.screen) || !p.enabled || p.opacity <= 0. {
            return false;
        }
        if let Some(index) = self.spec(p).widget
            && self.focus_screen() == Some(p.screen)
            && request.action != Action::Focus
        {
            let target = self.instance(p).id;
            let mut semantics = Node::new(Role::Group);
            let widget = self.widgets.get_index_mut(index).unwrap().1;
            widget.accessibility(target, &self.model, &mut semantics);
            if semantics.supports_action(request.action)
                && !semantics.is_disabled()
                && widget.accessibility_action(target, &request)
            {
                return true;
            }
        }
        if self.spec(p).kind.scrolls()
            && matches!(request.action, Action::ScrollUp | Action::ScrollDown)
        {
            let sign = if request.action == Action::ScrollUp {
                -1.
            } else {
                1.
            };
            self.scroll_by(p, p.rect.size.y * 0.8 * sign);
            return true;
        }
        if self.focus_screen() != Some(p.screen) || !self.focusable(p) {
            return false;
        }
        #[cfg(feature = "dev")]
        {
            self.editor_access.focus = None;
        }
        let kind = self.spec(p).kind;
        let node = self.instance(p).id;
        match (request.action, request.data) {
            (Action::Focus, _) => self.focus(node),
            (Action::Click, _) if !matches!(kind, WidgetKind::Slider | WidgetKind::TextInput) => {
                self.focus(node);
                self.custom_input(p, &crate::UiInput::Accept);
                self.feedback(p, super::SoundEvent::Press);
                self.activate(p, None)
            }
            (Action::SetValue, Some(ActionData::Value(s))) if kind == WidgetKind::TextInput => {
                self.focus(node);
                if self.editing_node() != Some(node) {
                    return false;
                }
                self.edit(crate::ImeEdit::Replace(&s, s.len(), s.len()));
            }
            (action, data) if kind == WidgetKind::Slider => {
                let v = self.instance(p).value;
                let next = match (action, data) {
                    (Action::Increment, _) => v + 0.05,
                    (Action::Decrement, _) => v - 0.05,
                    (Action::SetValue, Some(ActionData::NumericValue(x))) if x.is_finite() => {
                        x as f32
                    }
                    _ => return false,
                };
                self.focus(node);
                self.change(p, next.clamp(0., 1.), None);
            }
            _ => return false,
        }
        true
    }
}

#[cfg(not(target_arch = "wasm32"))]
mod native {
    use super::*;
    use std::sync::{Weak, mpsc};
    use winit::{event::WindowEvent, event_loop::ActiveEventLoop, window::Window};
    struct Handler(Weak<Window>, mpsc::Sender<ActionRequest>);
    impl Handler {
        fn wake(&self) {
            if let Some(w) = self.0.upgrade() {
                w.request_redraw()
            }
        }
    }
    impl accesskit::ActivationHandler for Handler {
        fn request_initial_tree(&mut self) -> Option<TreeUpdate> {
            self.wake();
            None
        }
    }
    impl accesskit::ActionHandler for Handler {
        fn do_action(&mut self, r: ActionRequest) {
            if self.1.send(r).is_ok() {
                self.wake()
            }
        }
    }
    struct Off;
    impl accesskit::DeactivationHandler for Off {
        fn deactivate_accessibility(&mut self) {}
    }
    pub struct Bridge(accesskit_winit::Adapter, mpsc::Receiver<ActionRequest>);
    impl Bridge {
        pub fn new(events: &ActiveEventLoop, window: &std::sync::Arc<Window>) -> Self {
            let (tx, rx) = mpsc::channel();
            let weak = std::sync::Arc::downgrade(window);
            Self(
                accesskit_winit::Adapter::with_direct_handlers(
                    events,
                    window,
                    Handler(weak.clone(), tx.clone()),
                    Handler(weak, tx),
                    Off,
                ),
                rx,
            )
        }
        pub fn event(&mut self, w: &Window, e: &WindowEvent) {
            self.0.process_event(w, e)
        }
        pub fn sync(&mut self, ui: &mut Ui) {
            ui.receive_accessibility(self.1.try_iter());
            self.0.update_if_active(|| ui.accessibility_tree());
        }
    }
}
#[cfg(not(target_arch = "wasm32"))]
pub use native::Bridge;

#[cfg(target_arch = "wasm32")]
#[path = "aria.rs"]
mod aria;
#[cfg(target_arch = "wasm32")]
pub use aria::Bridge;

/// Accent and warning inks for dark UI. Always pair colour with a word or shape.
#[derive(Clone, Copy, Default, PartialEq, Eq)]
pub enum Palette {
    #[default]
    Original,
    HighContrast,
    Deuteranopia,
    Protanopia,
    Tritanopia,
}
impl Palette {
    pub fn inks(self) -> [crate::Rgba; 2] {
        match self {
            Self::Original => [[0.3, 0.7, 1., 1.], [1., 0.3, 0.2, 1.]],
            Self::HighContrast => [[1., 1., 0., 1.], [1., 1., 1., 1.]],
            Self::Deuteranopia => [[0.2, 0.7, 1., 1.], [1., 0.65, 0., 1.]],
            Self::Protanopia => [[0.3, 0.85, 1., 1.], [1., 0.9, 0.25, 1.]],
            Self::Tritanopia => [[0., 1., 0.8, 1.], [1., 0.45, 0.6, 1.]],
        }
    }
}
impl Ui {
    pub fn set_palette(&mut self, palette: Palette) {
        self.palette = palette
    }
}

#[cfg(feature = "dev")]
#[derive(Default)]
pub(super) struct EditorAccess {
    dialog: Option<String>,
    decision: Option<CloseDecision>,
    fields: Vec<InspectorField>,
    reveal: bool,
    published: Option<NodeId>,
    focus: Option<NodeId>,
    scene: Vec<SceneItem>,
    labels: Vec<(glam::Vec2, String, f32)>,
    pending: std::collections::VecDeque<EditorRequest>,
    dispatched: bool,
}
#[cfg(feature = "dev")]
enum EditorRequest {
    Edit(InspectorField, Option<String>),
    Scene(String, SceneAction),
}
#[cfg(feature = "dev")]
impl EditorAccess {
    pub(super) fn clear_focus(&mut self) {
        self.focus = None;
        self.reveal = false;
    }
}
#[cfg(feature = "dev")]
impl Ui {
    pub fn accessible_close_dialog(&mut self, message: Option<&str>) -> Option<CloseDecision> {
        if self.editor_access.dialog.as_deref() != message {
            self.editor_access = EditorAccess {
                dialog: message.map(str::to_owned),
                ..Default::default()
            };
        }
        self.editor_access.decision.take()
    }
    pub fn clear_accessible_editor(&mut self) {
        self.editor_access = EditorAccess::default();
    }
    pub fn accessible_fields(
        &mut self,
        fields: Vec<InspectorField>,
    ) -> Option<(InspectorField, Option<String>)> {
        let e = &mut self.editor_access;
        e.fields = fields;
        e.dispatched = matches!(e.pending.front(), Some(EditorRequest::Edit(..)));
        if !e.dispatched {
            return None;
        }
        let EditorRequest::Edit(field, value) = e.pending.pop_front()? else {
            unreachable!()
        };
        e.fields
            .iter()
            .find(|f| f.same_target(&field))
            .cloned()
            .map(|f| (f, value))
    }
    /// Publish keyboard and pointer navigation without echoing an assistive focus request.
    pub fn publish_editor_focus(&mut self, field: Option<&InspectorField>, scene: Option<&str>) {
        let e = &mut self.editor_access;
        let key = field.map(InspectorField::key).or_else(|| {
            scene.and_then(|name| {
                e.scene
                    .iter()
                    .find(|n| n.name == name)
                    .map(|n| n.key(SceneAction::Select))
            })
        });
        if key != e.published && !e.reveal {
            e.focus = key;
        }
        e.published = key;
    }
    pub fn take_editor_focus(&mut self) -> Option<Result<InspectorField, String>> {
        let e = &mut self.editor_access;
        if !std::mem::take(&mut e.reveal) {
            return None;
        }
        let key = e.focus?;
        if let Some(f) = e.fields.iter().find(|f| f.key() == key) {
            return Some(Ok(f.clone()));
        }
        e.scene
            .iter()
            .find(|s| {
                s.key(SceneAction::Select) == key || s.controls().any(|(a, _, _)| s.key(a) == key)
            })
            .map(|s| {
                // The editor caret identifies a row, while the reader can focus
                // one of its checkboxes. Acknowledge that row without moving focus.
                e.published = Some(s.key(SceneAction::Select));
                Err(s.name.clone())
            })
    }
    pub fn accessible_editor(
        &mut self,
        scene: Vec<SceneItem>,
        frame: &crate::DevOverlay,
        scale: f32,
    ) -> Option<(String, SceneAction)> {
        let e = &mut self.editor_access;
        e.scene = scene;
        // Several controls share a row. Inspect just the nearest row above
        // each label, including labels drawn to the left of their values.
        let mut rows = BTreeMap::new();
        for field in &e.fields {
            if field.bounds.height() > 0. {
                rows.entry(field.bounds.y0.floor() as i32)
                    .or_insert_with(Vec::new)
                    .push(field);
            }
        }
        let redundant = |pos: &glam::Vec2, text: &str| {
            let y = f64::from(pos.y * scale);
            rows.range(..=y.floor() as i32)
                .next_back()
                .is_some_and(|(_, fields)| {
                    fields.iter().any(|field| {
                        let x = f64::from(pos.x * scale);
                        y < field.bounds.y1
                            && x >= field.bounds.x0 - f64::from(120. * scale)
                            && x < field.bounds.x1
                            && (field.value == text || field.name.ends_with(text.trim()))
                    })
                })
        };
        e.labels = frame
            .labels
            .iter()
            .filter(|(p, s, _)| !redundant(p, s))
            .map(|(p, s, _)| (*p * scale, s.clone(), scale))
            .chain(
                frame
                    .fitted_values
                    .iter()
                    .filter(|(p, s, _, _)| !redundant(p, s))
                    .map(|(p, s, _, _)| (*p * scale, s.clone(), scale)),
            )
            .collect();
        if e.dispatched || !matches!(e.pending.front(), Some(EditorRequest::Scene(..))) {
            return None;
        }
        let EditorRequest::Scene(name, action) = e.pending.pop_front()? else {
            unreachable!()
        };
        e.scene
            .iter()
            .any(|item| item.name == name)
            .then_some((name, action))
    }
}
#[cfg(feature = "dev")]
fn scene_key(name: &str) -> NodeId {
    use std::hash::{Hash, Hasher};
    let mut hash = std::collections::hash_map::DefaultHasher::new();
    name.hash(&mut hash);
    NodeId(hash.finish() | 1 << 63)
}

#[cfg(feature = "dev")]
#[derive(Clone, PartialEq)]
pub struct InspectorField {
    pub disabled: bool,
    pub selection: u64,
    pub revision: Option<u64>,
    pub bounds: accesskit::Rect,
    pub cell: usize,
    pub owner: String,
    pub index: usize,
    pub axis: usize,
    pub name: String,
    pub value: String,
    pub kind: FieldKind,
}
#[cfg(feature = "dev")]
#[derive(Clone, Copy, PartialEq, Debug)]
pub enum FieldKind {
    Edit,
    Button,
    Toggle,
    Fold(bool),
}
#[cfg(feature = "dev")]
impl InspectorField {
    pub fn same_target(&self, other: &Self) -> bool {
        !self.disabled
            && !other.disabled
            && self.selection == other.selection
            && self.revision == other.revision
            && self.key() == other.key()
            && std::mem::discriminant(&self.kind) == std::mem::discriminant(&other.kind)
    }
    fn key(&self) -> NodeId {
        scene_key(&format!(
            "field/{}/{:?}/{}/{}/{}/{}",
            self.selection, self.revision, self.owner, self.index, self.axis, self.name
        ))
    }
}

#[cfg(feature = "dev")]
#[derive(Clone, Copy, Debug)]
pub enum SceneAction {
    Select,
    Multi,
    Visibility,
    Lock,
    Expand,
}
#[cfg(feature = "dev")]
#[derive(Clone, PartialEq)]
pub struct SceneItem {
    pub disclosure: f64,
    pub bounds: accesskit::Rect,
    pub name: String,
    pub selected: bool,
    pub visible: bool,
    pub locked: bool,
    pub open: Option<bool>,
}
#[cfg(feature = "dev")]
impl SceneItem {
    fn key(&self, action: SceneAction) -> NodeId {
        scene_key(&format!("scene/{action:?}/{}", self.name))
    }
    fn controls(&self) -> impl Iterator<Item = (SceneAction, &'static str, bool)> {
        [
            (SceneAction::Multi, "Include in selection", self.selected),
            (SceneAction::Visibility, "Visible", self.visible),
            (SceneAction::Lock, "Locked", self.locked),
        ]
        .into_iter()
        .chain(
            self.open
                .map(|open| (SceneAction::Expand, "Expanded", open)),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{Direction, UiInput};
    use amper_client_core::DataPath;
    #[test]
    fn a_browser_live_region_keeps_its_urgency() {
        use accesskit::Live;
        for (live, attribute) in [
            (Live::Off, "off"),
            (Live::Polite, "polite"),
            (Live::Assertive, "assertive"),
        ] {
            assert_eq!(aria_live(live), attribute);
        }
    }

    #[test]
    fn custom_action_uses_the_advertised_target() {
        struct Dial(bool);
        impl crate::Widget for Dial {
            fn measure(&self, _: &crate::NodeView<'_>, avail: glam::Vec2) -> glam::Vec2 {
                avail
            }
            fn draw(&self, _: &crate::NodeView<'_>, _: &crate::Model, _: &mut crate::Draw2d<'_>) {}
            fn accessibility(&self, _: crate::NodeRef, _: &crate::Model, n: &mut Node) {
                n.set_role(Role::Slider);
                n.set_numeric_value(if self.0 { 1. } else { 0. });
                n.add_action(Action::Increment);
            }
            fn accessibility_action(&mut self, _: crate::NodeRef, r: &ActionRequest) -> bool {
                assert_eq!(r.action, Action::Increment);
                self.0 = true;
                true
            }
        }
        let mut ui = dialog();
        ui.register_widget("dial", Box::new(Dial(false)));
        let p = ui.focused().unwrap();
        let def = ui.instance(p).def;
        let key = id(ui.instance(p).id);
        let spec = &mut ui.screen_mut(p.screen).doc.nodes[def];
        spec.kind = WidgetKind::Custom;
        spec.widget = Some(0);
        let mut mirror = ui.browser_update(None).unwrap();
        assert!(mirror.inputs.is_none());
        assert!(ui.browser_update(Some(&mut mirror)).is_none());
        for (action, result) in [(Action::Decrement, false), (Action::Increment, true)] {
            assert_eq!(
                ui.accessibility_action(ActionRequest {
                    target_tree: TreeId::ROOT,
                    target_node: key,
                    action,
                    data: None
                }),
                result
            );
        }
        let tree = ui.accessibility_tree();
        let n = &tree.nodes.iter().find(|(k, _)| *k == key).unwrap().1;
        assert_eq!(n.numeric_value(), Some(1.));
        assert_eq!(
            ui.browser_update(Some(&mut mirror)).unwrap().tree,
            ui.browser_tree()
        );
    }

    #[cfg(feature = "dev")]
    #[test]
    fn inspector_snapshot_and_ordered_edits() {
        let mut ui = Ui::default();
        let mut field = InspectorField {
            disabled: false,
            selection: 0,
            revision: None,
            owner: "Light".into(),
            index: 0,
            axis: 0,
            cell: 0,
            name: "Power".into(),
            value: "Mixed".into(),
            kind: FieldKind::Edit,
            bounds: accesskit::Rect::new(10., 20., 200., 50.),
        };
        ui.accessible_fields(vec![field.clone()]);
        for text in ["2", "3"] {
            assert!(ui.accessibility_action(ActionRequest {
                target_tree: TreeId::ROOT,
                target_node: field.key(),
                action: Action::SetValue,
                data: Some(ActionData::Value(text.into()))
            }));
        }
        for text in ["2", "3"] {
            assert_eq!(
                ui.accessible_fields(vec![field.clone()])
                    .unwrap()
                    .1
                    .as_deref(),
                Some(text)
            );
            let tree = ui.accessibility_tree();
            let n = &tree.nodes[1].1;
            assert_eq!(
                (n.role(), n.label(), n.value()),
                (Role::TextInput, Some("Power"), Some(field.value.as_str()))
            );
            assert_eq!(n.bounds(), Some(field.bounds));
            assert!(n.supports_action(Action::Focus) && n.supports_action(Action::SetValue));
            field.value = text.into();
        }
    }
    #[test]
    fn widget_role_snapshots() {
        use WidgetKind::*;
        let mut ui = dialog();
        let p = ui.focused().unwrap();
        let key = id(ui.instance(p).id);
        let def = ui.instance(p).def;
        // Keep one measured rectangle and its parent constant. Compare the actual
        // exported nodes, including the action set, across every widget kind.
        for (kind, expected, actions) in [
            (Box, Role::GenericContainer, ""),
            (Text, Role::Label, ""),
            (Image, Role::Image, ""),
            (Icon, Role::Image, ""),
            (Nine, Role::GenericContainer, ""),
            (Button, Role::Button, "FC"),
            (Toggle, Role::CheckBox, "FC"),
            (Slider, Role::Slider, "F+-V"),
            (Select, Role::ComboBox, "FC"),
            (List, Role::List, "UD"),
            (Scroll, Role::ScrollView, "UD"),
            (TextInput, Role::TextInput, "FV"),
            (Progress, Role::ProgressIndicator, ""),
            (Bar, Role::ProgressIndicator, ""),
            (Radial, Role::ProgressIndicator, ""),
            (Tooltip, Role::Tooltip, ""),
            (Custom, Role::Group, ""),
            (Repeat, Role::List, ""),
        ] {
            let spec = &mut ui.screen_mut(p.screen).doc.nodes[def];
            spec.kind = kind;
            spec.interactive = false;
            spec.accessible_name = "Example".into();
            let tree = ui.accessibility_tree();
            let n = &tree.nodes.iter().find(|(k, _)| *k == key).unwrap().1;
            assert_eq!(n.role(), expected);
            assert_eq!(
                n.label().or(n.value()),
                Some(if matches!(kind, Button | Toggle) {
                    "Example: Cancel"
                } else {
                    "Example"
                })
            );
            assert!(n.bounds().is_some());
            let snapshot: String = [
                (Action::Focus, 'F'),
                (Action::Click, 'C'),
                (Action::Increment, '+'),
                (Action::Decrement, '-'),
                (Action::SetValue, 'V'),
                (Action::ScrollUp, 'U'),
                (Action::ScrollDown, 'D'),
            ]
            .into_iter()
            .filter_map(|(a, c)| n.supports_action(a).then_some(c))
            .collect();
            assert_eq!(snapshot, actions, "{expected:?}");
        }
    }
    #[test]
    fn password_and_named_field() {
        let mut ui = Ui::default();
        ui.load_font(&crate::test_font("Inter-Regular.ttf"))
            .unwrap();
        let screen=ui.load_screen(&DataPath::from_bytes("private.json",&br#"{"screen":"private","layer":"menu","root":{"text_input":{"id":"pin","accessible_name":"Passcode","accessible_description":"Four digits","password":true,"text":"7482","style":{"size":[240,48]}}}}"#[..],0)).unwrap();
        ui.push(screen);
        ui.layout([1920, 1080]);
        let tree = ui.accessibility_tree();
        let n = &tree.nodes[1].1;
        assert_eq!(n.role(), Role::PasswordInput);
        assert_eq!(n.label(), Some("Passcode"));
        assert_eq!(n.description(), Some("Four digits"));
        assert!(n.value().is_none());
        assert!(!format!("{tree:?}").contains("7482"));
    }
    fn dialog() -> Ui {
        let mut ui = Ui::default();
        ui.load_font(&crate::test_font("Inter-Regular.ttf"))
            .unwrap();
        let screen = ui
            .load_screen(&DataPath::from_bytes(
                "dialog.json",
                crate::DIALOG_SCREEN,
                0,
            ))
            .unwrap();
        ui.push(screen);
        ui.layout([1920, 1080]);
        ui
    }
    #[test]
    fn moving_a_control_alone_leaves_its_browser_attributes_unchanged() {
        let mut ui = dialog();
        let before = ui.accessibility_tree();
        let mirror = ui.browser_tree();
        let focused = ui.focused().unwrap();
        let placed = ui
            .placed
            .iter_mut()
            .find(|p| p.screen == focused.screen && p.i == focused.i)
            .unwrap();
        placed.rect.min.x += 1.;

        assert_ne!(ui.accessibility_tree(), before);
        assert_eq!(ui.browser_tree(), mirror);
    }
    #[test]
    fn browser_updates_follow_text_order_state_and_focus() {
        let mut ui = dialog();
        let mut mirror = ui.browser_update(None).unwrap();
        assert!(mirror.inputs.is_some());
        ui.layout([1920, 1080]);
        assert!(ui.browser_update(Some(&mut mirror)).is_none());

        // Each change on its own must deliver the full current tree.
        let mut changed = |ui: &Ui| {
            mirror = ui.browser_update(Some(&mut mirror)).unwrap();
            assert_eq!(mirror.tree, ui.browser_tree());
        };
        let cancel = ui.focused().unwrap();
        let screen = ui.screen_mut(cancel.screen);
        screen.dom.instances[cancel.i].run.text = "Back".into();
        changed(&ui);

        let title = ui
            .placed
            .iter()
            .copied()
            .find(|&p| ui.spec(p).kind == WidgetKind::Text)
            .unwrap();
        let def = ui.instance(title).def;
        ui.screen_mut(title.screen).dom.instances[title.i].run.text = "Continue?".into();
        changed(&ui);
        ui.screen_mut(title.screen).doc.nodes[def].name = "subtitles".into();
        changed(&ui);

        assert!(ui.input(UiInput::Tab { backwards: true }));
        changed(&ui);
        let buttons: Vec<_> = ui
            .placed
            .iter()
            .enumerate()
            .filter_map(|(i, &p)| (ui.spec(p).kind == WidgetKind::Button).then_some(i))
            .collect();
        ui.placed.swap(buttons[0], buttons[1]);
        changed(&ui);
        ui.placed[buttons[0]].enabled = false;
        changed(&ui);
        ui.pop(crate::LayerName::Modal);
        changed(&ui);
    }

    #[test]
    fn the_browser_repairs_a_changed_field_only_after_editing() {
        let mut node = Node::new(Role::TextInput);
        node.set_value("saved");
        let mut writes = Vec::new();
        for (active, page) in [(true, "draft"), (false, "draft"), (false, "saved")] {
            sync_browser_field(
                &node,
                active,
                || page.to_owned(),
                |s| writes.push(s.to_owned()),
            );
            assert_eq!(writes.len(), usize::from(!active));
        }
        assert_eq!(writes, ["saved"]);
    }

    #[test]
    fn focus_order_and_activation() {
        let mut ui = dialog();
        let tree = ui.accessibility_tree();
        let buttons: Vec<_> = tree
            .nodes
            .iter()
            .filter(|(_, n)| n.role() == Role::Button)
            .map(|(k, n)| (*k, n.label()))
            .collect();
        assert_eq!(buttons.len(), 2);
        assert_eq!(buttons[0].1, Some("Apply"));
        assert_eq!(buttons[1].1, Some("Cancel"));
        assert_eq!(tree.focus, buttons[1].0);
        for (event, index) in [
            (UiInput::Tab { backwards: true }, 0),
            (UiInput::Move(Direction::Down), 1),
            (UiInput::Tab { backwards: false }, 0),
        ] {
            assert!(ui.input(event));
            assert_eq!(ui.accessibility_tree().focus, buttons[index].0);
        }
        let click = || ActionRequest {
            target_tree: TreeId::ROOT,
            target_node: buttons[1].0,
            action: Action::Click,
            data: None,
        };
        ui.receive_accessibility(std::iter::once(click()));
        ui.clear_actions();
        assert!(ui.dispatch_accessibility());
        assert_eq!(ui.action_name(ui.actions()[0].name), Some("cancel"));
        ui.pop(crate::LayerName::Modal);
        assert!(!ui.accessibility_action(click()));
    }
    #[test]
    fn a_blocking_transition_takes_no_assistive_action() {
        let mut ui = Ui::default();
        let volume = ui.model().declare("volume", crate::Kind::Float);
        let screen = ui
            .load_screen(&DataPath::from_bytes(
                "shop.json",
                &br#"{"screen":"shop","layer":"menu","enter":{"duration":1,"fade":true},"root":{"box":{"style":{"flex":"column"},"children":[
                    {"button":{"id":"buy","on":{"activate":"buy"},"style":{"size":[200,100]}}},
                    {"slider":{"id":"volume","bind":"volume","style":{"size":[200,40]}}}]}}}"#[..],
                0,
            ))
            .unwrap();
        ui.push(screen);
        let [buy, slider] = ["buy", "volume"].map(|name| id(ui.node(screen, name).unwrap()));
        let request = |target_node, action| ActionRequest {
            target_tree: TreeId::ROOT,
            target_node,
            action,
            data: None,
        };
        let mut fired = |now: f64| {
            ui.update(
                amper_client_core::FrameTime {
                    now,
                    ..Default::default()
                },
                &NoRigs,
                glam::Mat4::IDENTITY,
            );
            ui.layout([1280, 720]);
            ui.clear_actions();
            let clicked = ui.request_click(buy.0);
            ui.receive_accessibility(
                [
                    request(buy, Action::Click),
                    request(slider, Action::Increment),
                    request(buy, Action::Focus),
                ]
                .into_iter(),
            );
            ui.dispatch_accessibility();
            // The focus alone may move: a screen reader or the browser already did.
            assert_eq!(ui.focused().map(|p| id(ui.instance(p).id)), Some(buy));
            (clicked, ui.actions().len(), ui.model().f32(volume))
        };
        assert_eq!(fired(0.5), (false, 0, Some(0.)));
        assert_eq!(fired(1.1), (true, 2, Some(0.05)));
    }

    #[test]
    fn nothing_waits_for_a_blocking_transition_to_end() {
        let mut ui = Ui::default();
        let volume = ui.model().declare("volume", crate::Kind::Float);
        let [menu, news] = [
            r#"{"screen":"menu","layer":"menu","enter":{"duration":1,"fade":true},"root":{"slider":{"id":"volume","bind":"volume","style":{"size":[200,40]}}}}"#,
            r#"{"screen":"news","layer":"toast","enter":{"duration":1,"fade":true},"root":{"box":{}}}"#,
        ]
        .map(|doc| {
            ui.load_screen(&DataPath::from_bytes("menu.json", doc.as_bytes(), 0))
                .unwrap()
        });
        ui.push(menu);
        let target_node = id(ui.node(menu, "volume").unwrap());
        let increment = || {
            std::iter::once(ActionRequest {
                target_tree: TreeId::ROOT,
                target_node,
                action: Action::Increment,
                data: None,
            })
        };
        let at = |ui: &mut Ui, now: f64| {
            let time = amper_client_core::FrameTime {
                now,
                ..Default::default()
            };
            ui.update(time, &NoRigs, glam::Mat4::IDENTITY);
            ui.layout([1280, 720]);
        };
        // Received in the last blocked frame.
        at(&mut ui, 0.9);
        ui.receive_accessibility(increment());
        at(&mut ui, 1.1);
        ui.dispatch_accessibility();
        assert_eq!(ui.model().f32(volume), Some(0.));

        // Received before a transition that is over by the next frame.
        ui.receive_accessibility(increment());
        ui.push(news);
        at(&mut ui, 2.5);
        ui.dispatch_accessibility();
        assert_eq!(ui.model().f32(volume), Some(0.));

        ui.receive_accessibility(increment());
        ui.dispatch_accessibility();
        assert_eq!(ui.model().f32(volume), Some(0.05));
    }

    struct NoRigs;
    impl amper_client_core::Sockets for NoRigs {
        fn socket(
            &self,
            _: amper_client_core::RigId,
            _: amper_client_core::SocketId,
        ) -> Option<glam::Affine3A> {
            None
        }
        fn root(&self, _: amper_client_core::RigId) -> Option<glam::Affine3A> {
            None
        }
    }

    #[test]
    fn a_long_list_of_wrapped_buttons_finds_its_scroll_container_without_a_search() {
        let looked_at = |rows: usize| {
            let row = r#"{"box":{"style":{"size":[400,60],"shrink":0},"children":[{"button":{"style":{"size":[400,60]}}}]}}"#;
            let doc = format!(
                r#"{{"screen":"rows","layer":"menu","root":{{"scroll":{{"style":{{"size":[400,600]}},"children":[{}]}}}}}}"#,
                vec![row; rows].join(",")
            );
            let mut ui = Ui::default();
            let screen = ui
                .load_screen(&DataPath::from_bytes("rows.json", doc.into_bytes(), 0))
                .unwrap();
            ui.push(screen);
            ui.layout([1280, 720]);
            ui.placed_looked_at.set(0);
            assert!(ui.browser_inputs().is_some());
            let work = ui.placed_looked_at.take();
            assert!(work > 0);
            work
        };
        let [small, large] = [512, 1024].map(looked_at);
        println!("placements looked at: {small} for 512 rows, {large} for 1024");
        assert!(large < small * 3, "{small} for 512 rows, {large} for 1024");
    }

    #[test]
    fn only_a_pointer_press_leaves_the_browser_focus_on_the_canvas() {
        let mut ui = dialog();
        let focus = |ui: &Ui| ui.accessibility_tree().focus;
        assert!(!ui.focused_by_pointer(focus(&ui)));

        ui.input(UiInput::Tab { backwards: false });
        let target = ui.focused().unwrap();
        let (node, at) = (id(ui.instance(target).id), target.rect.center());
        ui.input(UiInput::Tab { backwards: true });
        assert_ne!(focus(&ui), node);
        ui.input(UiInput::Pointer(at));
        ui.input(UiInput::Press);
        assert_eq!(focus(&ui), node);
        assert!(ui.focused_by_pointer(node));
        ui.input(UiInput::Release);
        assert!(ui.focused_by_pointer(node));

        // Keys that leave the control and come back announce it again.
        ui.input(UiInput::Tab { backwards: true });
        assert!(!ui.focused_by_pointer(focus(&ui)));
        ui.input(UiInput::Tab { backwards: false });
        assert_eq!(focus(&ui), node);
        assert!(!ui.focused_by_pointer(node));
    }
    #[test]
    fn a_game_that_moves_the_focus_after_a_press_keeps_the_browser_focus_on_the_canvas() {
        let mut ui = dialog();
        ui.input(UiInput::Tab { backwards: false });
        let target = ui.focused().unwrap();
        let (pressed, at) = (ui.instance(target).id, target.rect.center());
        ui.input(UiInput::Tab { backwards: true });
        let rest = ui.instance(ui.focused().unwrap()).id;
        assert_ne!(rest, pressed);

        ui.input(UiInput::Pointer(at));
        ui.input(UiInput::Press);
        ui.focus(rest);
        assert!(ui.focused_by_pointer(id(rest)), "while it is pressed");
        ui.input(UiInput::Release);
        ui.focus(pressed);
        assert!(ui.focused_by_pointer(id(pressed)), "after the release");

        // Keys and a screen reader still announce what they move to.
        ui.input(UiInput::Tab { backwards: true });
        assert!(!ui.focused_by_pointer(id(rest)));
        ui.focus(pressed);
        assert!(!ui.focused_by_pointer(id(pressed)));
        ui.input(UiInput::Pointer(at));
        ui.input(UiInput::Press);
        ui.input(UiInput::Release);
        ui.accessibility_action(ActionRequest {
            target_node: id(rest),
            target_tree: TreeId::ROOT,
            action: Action::Focus,
            data: None,
        });
        assert!(!ui.focused_by_pointer(id(rest)));
    }
    #[test]
    fn prefabs_load_and_seek() {
        use crate::prefabs::*;
        let mut ui = Ui::default();
        ui.load_font(&crate::test_font("Inter-Regular.ttf"))
            .unwrap();
        let mut captions = Captions::load(&mut ui).unwrap();
        ui.push(captions.screen);
        let cues = [Cue {
            start: 1.,
            end: 2.,
            speaker: String::new(),
            text: "bell".into(),
            sound: true,
        }];
        for (t, enabled, visible) in [(1., true, true), (2., true, false), (1., false, false)] {
            captions.update(&mut ui, &cues, t, enabled);
            ui.layout([1920, 1080]);
            assert_eq!(
                ui.accessibility_tree()
                    .nodes
                    .iter()
                    .any(|(_, n)| n.value() == Some("[bell]")),
                visible
            );
        }
        let picker = Remap::load(
            &mut ui,
            "Jump",
            amper_input::ActionId(0),
            0,
            vec![amper_input::Binding {
                device: amper_input::DeviceClass::KeyboardMouse,
                control: "Space".into(),
            }],
        )
        .unwrap();
        ui.push(picker.screen);
        ui.layout([1920, 1080]);
        assert!(
            ui.accessibility_tree()
                .nodes
                .iter()
                .any(|(_, n)| n.label() == Some("Space"))
        );
    }
}

#[cfg(feature = "dev")]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CloseDecision {
    Save,
    Discard,
    Cancel,
}
#[cfg(feature = "dev")]
const CLOSE_ACTIONS: [(&str, CloseDecision); 3] = [
    ("Save all", CloseDecision::Save),
    ("Discard", CloseDecision::Discard),
    ("Cancel", CloseDecision::Cancel),
];

#[cfg(all(test, feature = "dev"))]
#[test]
fn close_dialog_replaces_editor_and_focuses_cancel() {
    let mut ui = Ui::default();
    ui.accessible_close_dialog(Some("Unsaved changes"));
    let tree = ui.accessibility_tree();
    assert_eq!(tree.focus, scene_key("Cancel"));
    assert_eq!(tree.nodes.len(), 5);
    assert!(ui.accessibility_action(ActionRequest {
        action: Action::Click,
        target_tree: TreeId::ROOT,
        target_node: scene_key("Save all"),
        data: None
    }));
    assert_eq!(
        ui.accessible_close_dialog(Some("Unsaved changes")),
        Some(CloseDecision::Save)
    );
    ui.accessible_close_dialog(None);
    assert_eq!(ui.accessibility_tree().focus, ROOT);
}
#[cfg(all(feature = "dev", target_arch = "wasm32"))]
impl Ui {
    fn tree_arrow(&mut self, id: NodeId, key: &str) {
        let e = &mut self.editor_access;
        let Some(i) = e
            .scene
            .iter()
            .position(|n| n.key(SceneAction::Select) == id)
        else {
            return;
        };
        let item = &e.scene[i];
        let next = match key {
            "ArrowUp" => e.scene.get(i.saturating_sub(1)),
            "ArrowDown" => e.scene.get(i + 1),
            "ArrowLeft" if item.open != Some(true) => item
                .name
                .rsplit_once('/')
                .and_then(|(p, _)| e.scene.iter().find(|n| n.name == p)),
            "ArrowRight" if item.open == Some(true) => e
                .scene
                .get(i + 1)
                .filter(|n| n.name.starts_with(&format!("{}/", item.name))),
            _ => {
                if item.open.is_some() {
                    e.pending
                        .push_back(EditorRequest::Scene(item.name.clone(), SceneAction::Expand))
                }
                None
            }
        };
        if let Some(n) = next {
            e.focus = Some(n.key(SceneAction::Select));
            e.reveal = true;
        }
    }
}
