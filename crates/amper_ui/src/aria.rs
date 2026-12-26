use super::*;
use std::{
    cell::{Cell, RefCell},
    rc::Rc,
    sync::Arc,
};
use wasm_bindgen::{JsCast, closure::Closure};
use web_sys::{Event, HtmlElement};
use winit::{event::WindowEvent, event_loop::ActiveEventLoop, window::Window};

struct Entry {
    element: HtmlElement,
    // Position in the last synced tree, so each node is stored only once.
    index: usize,
    _handlers: Vec<Closure<dyn FnMut(Event)>>,
}
impl Entry {
    fn sync_field(&self, key: NodeId, node: &Node, active: Option<&web_sys::Element>) {
        if key.0 >= 1 << 63
            && node.role() == Role::TextInput
            && let Some(input) = self.element.dyn_ref::<web_sys::HtmlInputElement>()
        {
            sync_text(input, node, active);
        }
    }
}

fn sync_text(input: &web_sys::HtmlInputElement, node: &Node, active: Option<&web_sys::Element>) {
    sync_browser_field(
        node,
        active == Some(input.as_ref()),
        || input.value(),
        |value| {
            let selection = input
                .selection_start()
                .ok()
                .flatten()
                .zip(input.selection_end().ok().flatten());
            input.set_value(value);
            if let Some((start, end)) = selection {
                let _ = input.set_selection_range(start, end);
            }
        },
    );
}

impl Drop for Entry {
    fn drop(&mut self) {
        self.element.remove()
    }
}

// The page can move siblings without changing the UI. Watch only direct
// children of the body, where the hidden controls live.
struct OrderWatch {
    observer: web_sys::MutationObserver,
    _callback: Closure<dyn FnMut()>,
    changed: Rc<Cell<bool>>,
}

impl OrderWatch {
    fn new(body: &HtmlElement) -> Option<Self> {
        let changed = Rc::new(Cell::new(false));
        let dirty = changed.clone();
        let callback = Closure::<dyn FnMut()>::new(move || dirty.set(true));
        let observer = web_sys::MutationObserver::new(callback.as_ref().unchecked_ref()).ok()?;
        let options = web_sys::MutationObserverInit::new();
        options.set_child_list(true);
        observer.observe_with_options(body, &options).ok()?;
        Some(Self {
            observer,
            _callback: callback,
            changed,
        })
    }

    fn changed(&self) -> bool {
        self.changed.replace(false) || self.observer.take_records().length() != 0
    }
}

impl Drop for OrderWatch {
    fn drop(&mut self) {
        self.observer.disconnect();
    }
}

/// Whether a hidden button uses this key itself: it moves the focus, presses the button, scrolls,
/// or is a browser or screen reader shortcut.
fn mirror_key(key: &web_sys::KeyboardEvent) -> bool {
    key.ctrl_key()
        || key.alt_key()
        || key.meta_key()
        || matches!(
            key.key().as_str(),
            "Tab"
                | "Enter"
                | " "
                | "ArrowLeft"
                | "ArrowRight"
                | "ArrowUp"
                | "ArrowDown"
                | "Home"
                | "End"
                | "PageUp"
                | "PageDown"
                | "Shift"
                | "Control"
                | "Alt"
                | "AltGraph"
                | "Meta"
                | "CapsLock"
        )
}

/// Gives a key the hidden button has no use for to the game, and the keyboard with it, so the
/// release and the next keys arrive there too.
fn pass_key(canvas: &HtmlElement, event: &Event) {
    let Some(key) = event.dyn_ref::<web_sys::KeyboardEvent>() else {
        return;
    };
    // The browser presses a button again for every repeat of a held Enter, and for the release of
    // a held space bar that was pressed somewhere else. The game asked for one press.
    if key.repeat() && matches!(key.key().as_str(), "Enter" | " ") {
        event.prevent_default();
        return;
    }
    if crate::input::composing(key) || mirror_key(key) {
        return;
    }
    event.prevent_default();
    event.stop_propagation();
    let _ = canvas.focus();
    crate::input::repeat_key(canvas, key);
}

#[derive(Default)]
pub struct Bridge {
    canvas: Option<HtmlElement>,
    entries: BTreeMap<NodeId, Entry>,
    queue: Rc<RefCell<Vec<ActionRequest>>>,
    snapshot: Option<BrowserTree>,
    active: Option<web_sys::Element>,
    order: Option<OrderWatch>,
    navigating: Rc<Cell<bool>>,
    navigation: Rc<RefCell<Vec<crate::UiInput>>>,
    arrows: Rc<RefCell<Vec<(NodeId, String)>>>,
}
impl Bridge {
    pub fn new(_: &ActiveEventLoop, window: &Arc<Window>) -> Self {
        use winit::platform::web::WindowExtWebSys;
        Self {
            canvas: window.canvas().map(|canvas| canvas.unchecked_into()),
            ..Self::default()
        }
    }
    pub fn event(&mut self, _: &Window, _: &WindowEvent) {}
    pub fn sync(&mut self, ui: &mut Ui) {
        // Do not let an old engine snapshot pull focus back from a DOM Tab.
        let requests = std::mem::take(&mut *self.queue.borrow_mut());
        ui.receive_accessibility(requests.into_iter());
        for event in self.navigation.borrow_mut().drain(..) {
            ui.input(event);
        }
        #[cfg(feature = "dev")]
        for (id, key) in self.arrows.borrow_mut().drain(..) {
            ui.tree_arrow(id, &key);
        }
        let Some(doc) = web_sys::window().and_then(|w| w.document()) else {
            return;
        };
        let Some(body) = doc.body() else { return };
        let update = ui.browser_update(self.snapshot.as_mut());
        // The first sync always supplies a tree.
        let current = update.as_ref().or(self.snapshot.as_ref()).unwrap();
        let tree = &current.tree;
        let active = doc.active_element();
        if update.is_none()
            && active == self.active
            && self.order.as_ref().is_some_and(|order| !order.changed())
            && self.entries.len() + 1 == tree.nodes.len()
        {
            // A script can change an input's value without dispatching an event.
            for (&key, entry) in self.entries.range(NodeId(1 << 63)..) {
                entry.sync_field(key, &tree.nodes[entry.index].1, active.as_ref());
            }
            return;
        }
        self.navigating.set(true);
        let prior = self.snapshot.as_ref().unwrap_or(current);
        let old_node = |entry: &Entry| &prior.tree.nodes[entry.index].1;
        let in_mirror = self
            .entries
            .values()
            .any(|e| active.as_ref() == Some(e.element.as_ref()));
        let mut previous: Option<HtmlElement> = None;
        let mut old = std::mem::take(&mut self.entries);
        for (index, (key, node)) in tree.nodes.iter().enumerate() {
            let key = *key;
            if key == ROOT {
                continue;
            }
            let mut reuse = old.remove(&key).filter(|e| {
                old_node(e).role() == node.role()
                    && old_node(e).is_disabled() == node.is_disabled()
                    && [
                        Action::Focus,
                        Action::Click,
                        Action::SetValue,
                        Action::Increment,
                        Action::Decrement,
                        Action::ScrollDown,
                    ]
                    .iter()
                    .all(|&a| old_node(e).supports_action(a) == node.supports_action(a))
            });
            if reuse.as_ref().is_some_and(|e| old_node(e) == node) {
                let mut entry = reuse.take().unwrap();
                entry.index = index;
                entry.sync_field(key, node, active.as_ref());
                if let Some(prev) = &previous
                    && prev.next_sibling().as_ref() != Some(entry.element.as_ref())
                {
                    let _ = body.insert_before(&entry.element, prev.next_sibling().as_ref());
                }
                previous = Some(entry.element.clone());
                self.entries.insert(key, entry);
                continue;
            }
            let role = match node.role() {
                Role::Tab => "tab",
                Role::TabList => "tablist",
                Role::Tree => "tree",
                Role::TreeItem => "treeitem",
                Role::List => "list",
                Role::ListItem => "listitem",
                Role::Button => "button",
                Role::CheckBox => "checkbox",
                Role::Slider => "slider",
                Role::ComboBox => "listbox",
                Role::ListBoxOption => "option",
                Role::TextInput | Role::PasswordInput => "textbox",
                Role::ProgressIndicator => "progressbar",
                Role::Image => "img",
                Role::Tooltip => "tooltip",
                _ => "group",
            };
            let el = if let Some(entry) = &reuse {
                entry.element.clone()
            } else {
                let Ok(raw) = doc.create_element(if role == "textbox" && key.0 < 1 << 63 {
                    "div"
                } else if role == "textbox" || role == "slider" {
                    "input"
                } else if matches!(role, "button" | "checkbox" | "treeitem" | "option" | "tab") {
                    "button"
                } else {
                    "div"
                }) else {
                    continue;
                };
                let Ok(el) = raw.dyn_into::<HtmlElement>() else {
                    continue;
                };
                el
            };
            let attr = |k: &str, v: &str| {
                let _ = el.set_attribute(k, v);
            };
            attr(
                "style",
                "position:fixed;top:0;left:0;width:1px;height:1px;clip-path:inset(50%);overflow:hidden",
            );
            attr("role", role);
            attr("id", &format!("amper-node-{}", key.0));
            if node.children().is_empty() {
                let _ = el.remove_attribute("aria-owns");
            } else {
                attr(
                    "aria-owns",
                    &node
                        .children()
                        .iter()
                        .map(|id| format!("amper-node-{}", id.0))
                        .collect::<Vec<_>>()
                        .join(" "),
                );
            }
            let _ = el.remove_attribute("aria-expanded");
            if node.described_by().is_empty() {
                let _ = el.remove_attribute("aria-describedby");
            } else {
                attr(
                    "aria-describedby",
                    &node
                        .described_by()
                        .iter()
                        .map(|id| format!("amper-node-{}", id.0))
                        .collect::<Vec<_>>()
                        .join(" "),
                );
            }
            if let Some(open) = node.is_expanded() {
                attr("aria-expanded", if open { "true" } else { "false" })
            }
            if !node.supports_action(Action::Focus)
                && !node.supports_action(Action::Click)
                && !node.supports_action(Action::SetValue)
            {
                el.set_tab_index(-1);
                if matches!(
                    role,
                    "button" | "checkbox" | "textbox" | "slider" | "option" | "treeitem"
                ) {
                    attr("disabled", "");
                }
            }
            if role == "textbox" && key.0 < 1 << 63 {
                // WebIme owns the only editable HTML input, including password
                // contents, selection, composition and UTF-16 caret conversion.
                attr("data-amper-field", "true");
            } else {
                attr("data-amper-control", "true");
            }
            for key in [
                "aria-label",
                "aria-description",
                "aria-pressed",
                "aria-live",
            ] {
                if el.has_attribute(key) {
                    let _ = el.remove_attribute(key);
                }
            }
            if let Some(description) = node.description() {
                attr("aria-description", description)
            }
            if let Some(live) = node.live() {
                attr("aria-live", aria_live(live))
            }
            if let Some(selected) = node.is_selected() {
                attr(
                    if matches!(role, "treeitem" | "option" | "tab") {
                        "aria-selected"
                    } else {
                        "aria-pressed"
                    },
                    if selected { "true" } else { "false" },
                )
            }
            if matches!(node.role(), Role::ComboBox | Role::Button) && node.value().is_some() {
                attr(
                    "aria-label",
                    &format!(
                        "{} {}",
                        node.label().unwrap_or_default(),
                        node.value().unwrap_or_default()
                    ),
                );
            } else if let Some(s) = node.label() {
                attr("aria-label", s)
            }
            if node.value() != reuse.as_ref().and_then(|e| old_node(e).value()) {
                el.set_text_content(node.value())
            }
            if node.is_disabled() {
                attr("aria-disabled", "true");
                attr("disabled", "")
            }
            if let Some(t) = node.toggled() {
                attr(
                    "aria-checked",
                    if t == accesskit::Toggled::Mixed {
                        "mixed"
                    } else if t == accesskit::Toggled::True {
                        "true"
                    } else {
                        "false"
                    },
                )
            }
            let min = node
                .min_numeric_value()
                .unwrap_or_else(|| node.numeric_value().unwrap_or(0.).min(0.))
                .to_string();
            let max = node
                .max_numeric_value()
                .unwrap_or_else(|| node.numeric_value().unwrap_or(1.).max(1.))
                .to_string();
            if let Some(v) = node.numeric_value() {
                attr("aria-valuemin", &min);
                attr("aria-valuemax", &max);
                attr("aria-valuenow", &v.to_string())
            }
            if role == "slider" {
                attr("type", "range");
                attr("min", &min);
                attr("max", &max);
                attr(
                    "step",
                    &node
                        .numeric_value_step()
                        .map_or_else(|| "any".into(), |v| v.to_string()),
                )
            }
            if node.role() == Role::PasswordInput {
                attr("type", "password")
            }
            if let Some(input) = el.dyn_ref::<web_sys::HtmlInputElement>() {
                if let Some(v) = node.numeric_value() {
                    input.set_value(&v.to_string())
                } else {
                    sync_text(input, node, active.as_ref());
                }
            }
            if let Some(mut entry) = reuse {
                entry.index = index;
                if let Some(prev) = &previous
                    && prev.next_sibling().as_ref() != Some(el.as_ref())
                {
                    let _ = body.insert_before(&el, prev.next_sibling().as_ref());
                }
                previous = Some(el);
                self.entries.insert(key, entry);
                continue;
            }
            let mut handlers = vec![];
            if node.supports_action(Action::Focus) && (key.0 < 1 << 61 || role == "treeitem") {
                let navigation = self.navigation.clone();
                let queue = self.queue.clone();
                let increment = node.supports_action(Action::Increment);
                let decrement = node.supports_action(Action::Decrement);
                let arrows = self.arrows.clone();
                let handler = Closure::<dyn FnMut(Event)>::new(move |e: Event| {
                    let Some(k) = e.dyn_ref::<web_sys::KeyboardEvent>() else {
                        return;
                    };
                    if k.key() == "Tab" && key.0 < 1 << 61 {
                        navigation.borrow_mut().push(crate::UiInput::Tab {
                            backwards: k.shift_key(),
                        });
                    } else if role == "treeitem"
                        && matches!(
                            k.key().as_str(),
                            "ArrowUp" | "ArrowDown" | "ArrowLeft" | "ArrowRight"
                        )
                    {
                        arrows.borrow_mut().push((key, k.key()));
                    } else if key.0 < 1 << 61 && role != "textbox" {
                        use crate::Direction::*;
                        let direction = match k.key().as_str() {
                            "ArrowLeft" => Left,
                            "ArrowRight" => Right,
                            "ArrowUp" => Up,
                            "ArrowDown" => Down,
                            _ => return,
                        };
                        let plus = matches!(direction, Right | Up);
                        if plus && increment || !plus && decrement {
                            queue.borrow_mut().push(ActionRequest {
                                target_node: key,
                                target_tree: TreeId::ROOT,
                                action: if plus {
                                    Action::Increment
                                } else {
                                    Action::Decrement
                                },
                                data: None,
                            });
                        } else {
                            navigation
                                .borrow_mut()
                                .push(crate::UiInput::Move(direction));
                        }
                    } else {
                        return;
                    }
                    e.prevent_default();
                    e.stop_propagation();
                });
                let _ = el
                    .add_event_listener_with_callback("keydown", handler.as_ref().unchecked_ref());
                handlers.push(handler);
            }
            if node.supports_action(Action::ScrollDown) {
                el.set_tab_index(0);
                let queue = self.queue.clone();
                let handler = Closure::<dyn FnMut(Event)>::new(move |e: Event| {
                    let Some(k) = e.dyn_ref::<web_sys::KeyboardEvent>() else {
                        return;
                    };
                    let action = match k.key().as_str() {
                        "PageUp" => Action::ScrollUp,
                        "PageDown" => Action::ScrollDown,
                        _ => return,
                    };
                    e.prevent_default();
                    queue.borrow_mut().push(ActionRequest {
                        target_node: key,
                        target_tree: TreeId::ROOT,
                        action,
                        data: None,
                    });
                });
                let _ = el
                    .add_event_listener_with_callback("keydown", handler.as_ref().unchecked_ref());
                handlers.push(handler);
            }
            if role != "textbox"
                && let Some(canvas) = self.canvas.clone()
                && [Action::Focus, Action::Click, Action::ScrollDown]
                    .iter()
                    .any(|&action| node.supports_action(action))
            {
                let handler =
                    Closure::<dyn FnMut(Event)>::new(move |e: Event| pass_key(&canvas, &e));
                let _ = el
                    .add_event_listener_with_callback("keydown", handler.as_ref().unchecked_ref());
                handlers.push(handler);
            }
            for (event, action) in [
                ("focus", Action::Focus),
                ("click", Action::Click),
                (
                    if key.0 < 1 << 63 { "input" } else { "change" },
                    Action::SetValue,
                ),
            ] {
                if action == Action::SetValue && role == "textbox" && key.0 < 1 << 63 {
                    continue;
                }
                if !node.supports_action(action) {
                    continue;
                }
                if event == "focus" {
                    el.set_tab_index(0)
                }
                let queue = self.queue.clone();
                let navigating = self.navigating.clone();
                let handler = Closure::<dyn FnMut(Event)>::new(move |e: Event| {
                    if action == Action::Focus && navigating.get() {
                        return;
                    }
                    let data = if action == Action::SetValue {
                        let Some(input) = e
                            .target()
                            .and_then(|t| t.dyn_into::<web_sys::HtmlInputElement>().ok())
                        else {
                            return;
                        };
                        Some(if role == "slider" {
                            ActionData::NumericValue(input.value_as_number())
                        } else {
                            ActionData::Value(input.value().into())
                        })
                    } else {
                        None
                    };
                    queue.borrow_mut().push(ActionRequest {
                        target_node: key,
                        target_tree: TreeId::ROOT,
                        action,
                        data,
                    });
                });
                let _ =
                    el.add_event_listener_with_callback(event, handler.as_ref().unchecked_ref());
                handlers.push(handler);
            }
            if let Some(prev) = &previous {
                let _ = body.insert_before(&el, prev.next_sibling().as_ref());
            } else {
                let _ = body.append_child(&el);
            }
            previous = Some(el.clone());
            self.entries.insert(
                key,
                Entry {
                    element: el,
                    index,
                    _handlers: handlers,
                },
            );
        }
        // Remove the elements left over now, so their records are ignored too.
        drop(old);
        if let Some(order) = &self.order {
            // Ignore our own changes before dispatching focus events.
            order.changed.set(false);
            let _ = order.observer.take_records();
        } else {
            self.order = OrderWatch::new(&body);
        }
        self.active.clone_from(&active);
        if let Some(entry) = self.entries.get(&tree.focus) {
            let changed = self
                .snapshot
                .as_ref()
                .is_none_or(|last| last.tree.focus != tree.focus)
                && !ui.focused_by_pointer(tree.focus);
            // WebIme owns the keyboard until it returns focus to the canvas.
            // Moving focus to a mirror button here would strand gameplay keys there.
            let game = active.as_ref().is_none_or(|a| {
                a == body.unchecked_ref::<web_sys::Element>() || a.tag_name() == "CANVAS"
            });
            if (changed && game || in_mirror)
                && doc.active_element().as_ref() != Some(entry.element.as_ref())
            {
                self.active = Some(entry.element.clone().unchecked_into());
                let _ = entry.element.focus();
            }
        } else if in_mirror && let Some(canvas) = &self.canvas {
            // The menu closed. Without the keyboard on the canvas, the game's keys go nowhere.
            self.active = Some(canvas.clone().unchecked_into());
            let _ = canvas.focus();
        }
        if let Some(next) = update {
            self.snapshot = Some(next);
        }
        self.navigating.set(false);
    }
}
