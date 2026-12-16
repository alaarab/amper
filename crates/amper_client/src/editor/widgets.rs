//! Persistent, linked editor extensions. No Rust trait objects cross the native package ABI.
use super::*;
use std::{cell::RefCell, rc::Rc};

#[derive(Clone, Copy)]
pub struct Theme {
    pub ink: [f32; 4],
    pub accent: [f32; 4],
    pub axes: [[f32; 4]; 3],
    pub scale: f32,
    pub row_height: f32,
}
pub trait EditorWidget {
    /// Handle input and edit the scene here. Coordinates are logical editor pixels.
    fn update(&mut self, cx: &mut PanelCx<'_>, bounds: Bounds, theme: Theme);
    /// Called with the same region during UI composition.
    fn extent(&self) -> Option<Vec2> {
        None
    }
    fn paint(&mut self, ui: &mut Ui, bounds: Bounds, theme: Theme);
}
type Handle = Rc<RefCell<dyn EditorWidget>>;
#[derive(Default)]
pub(super) struct Widgets {
    package_keys: Vec<(String, String)>,
    pub(super) properties: std::collections::BTreeMap<(String, String), Handle>,
    pub(super) paint: Vec<(Handle, Bounds, Theme)>,
    pub(super) captured: Option<(String, String)>,
    pub(super) focused: Option<(String, String)>,
}
impl Widgets {
    pub(super) fn paint(&mut self, ui: &mut Ui) {
        for (widget, b, t) in self.paint.drain(..) {
            widget.borrow_mut().paint(ui, b, t)
        }
    }
    pub(super) fn owns(&self, c: &str, k: &str) -> bool {
        !self.properties.is_empty() && self.properties.contains_key(&(c.into(), k.into()))
    }
}
struct Region {
    package: bool,
    dock: Dock,
    extent: f32,
    widget: Handle,
}
impl EditorPanel<PanelCx<'_>> for Region {
    fn plugin_panel(&self) -> bool {
        self.package
    }
    fn dock(&self) -> Dock {
        self.dock
    }
    fn extent(&self) -> f32 {
        self.widget
            .borrow()
            .extent()
            .map(|size| match self.dock {
                Dock::Bottom => size.y,
                _ => size.x,
            })
            .filter(|v| v.is_finite() && *v > 0.)
            .map(|v| v.clamp(16., 512.))
            .unwrap_or(self.extent)
    }
    fn show(&mut self, cx: &mut PanelCx<'_>, b: Bounds) {
        let theme = cx.editor.widget_theme();
        self.widget.borrow_mut().update(cx, b, theme);
        cx.editor
            .widgets
            .paint
            .push((self.widget.clone(), b, theme));
    }
}
impl Editor {
    pub fn clear_package_widgets(&mut self) {
        for key in self.widgets.package_keys.drain(..) {
            self.widgets.properties.remove(&key);
        }
        self.widgets.paint.clear();
        self.widgets.captured = None;
        self.widgets.focused = None;
    }
    pub fn package_widget(
        &mut self,
        dock: Dock,
        extent: f32,
        property: Option<[String; 2]>,
        widget: impl EditorWidget + 'static,
    ) {
        if let Some([c, k]) = property {
            self.widgets.package_keys.push((c.clone(), k.clone()));
            self.property_widget(c, k, widget);
        } else {
            self.panels.push(Box::new(Region {
                package: true,
                dock,
                extent,
                widget: Rc::new(RefCell::new(widget)),
            }))
        }
    }
    pub fn widget_theme(&self) -> Theme {
        Theme {
            ink: INK,
            accent: ACCENT,
            axes: AXES,
            scale: self.dock_scale,
            row_height: ROW,
        }
    }
    pub fn add_widget(&mut self, dock: Dock, extent: f32, widget: impl EditorWidget + 'static) {
        self.panels.push(Box::new(Region {
            package: false,
            dock,
            extent,
            widget: Rc::new(RefCell::new(widget)),
        }))
    }
    pub fn property_widget(
        &mut self,
        component: String,
        key: String,
        widget: impl EditorWidget + 'static,
    ) {
        self.widgets
            .properties
            .insert((component, key), Rc::new(RefCell::new(widget)));
    }
}

/// Run a standard amper_ui Widget in a native package's widget callback.
/// The caller owns widget state and may add a JSON "state" to the returned object.
pub fn widget_reply(
    request: &serde_json::Value,
    widget: &mut dyn amper_ui::Widget,
    model: &amper_ui::Model,
) -> Option<serde_json::Value> {
    use amper_ui::{Draw2d, NodeView, UiInput};
    let mut actions = vec![];
    let mut node = NodeView {
        id: Default::default(),
        name: request["widget"].as_str()?,
        size: Vec2::ZERO,
    };
    for event in request["events"].as_array()? {
        node.size = Vec2::from(serde_json::from_value::<[f32; 2]>(event["size"].clone()).ok()?);
        let pointer = serde_json::from_value::<[f32; 2]>(event["cursor"].clone())
            .map_or(UiInput::PointerLeft, |p| UiInput::Pointer(Vec2::from(p)));
        let wheel = event["wheel"].as_f64()? as f32;
        let keys = event["keys"]
            .as_array()
            .into_iter()
            .flatten()
            .filter(|k| k["pressed"] == true)
            .filter_map(|k| {
                use amper_ui::Direction;
                Some(match k["code"].as_str()? {
                    "Enter" | "Space" => UiInput::Accept,
                    "Escape" => UiInput::Back,
                    "Tab" => UiInput::Tab { backwards: false },
                    "ArrowUp" => UiInput::Move(Direction::Up),
                    "ArrowDown" => UiInput::Move(Direction::Down),
                    "ArrowLeft" => UiInput::Move(Direction::Left),
                    "ArrowRight" => UiInput::Move(Direction::Right),
                    _ => return None,
                })
            });
        for input in [
            Some(pointer),
            (event["pressed"] == true).then_some(UiInput::Press),
            (event["released"] == true).then_some(UiInput::Release),
            (wheel != 0.).then_some(UiInput::Scroll(wheel)),
        ]
        .into_iter()
        .flatten()
        .chain(keys)
        {
            if let Some(a) = widget.input(&node, &input) {
                actions.push(serde_json::json!({"name":a.name.0,"index":a.index,"pointer":a.pointer.map(|p|p.to_array()),"node":a.node.0,"value":a.value}));
            }
        }
    }
    let measure = widget.measure(&node, node.size);
    let mut quads = vec![];
    widget.draw(&node, model, &mut Draw2d { quads: &mut quads });
    let output: Vec<_> = quads
        .into_iter()
        .map(|q| (q.at.to_array(), q.size.to_array(), q.color))
        .collect();
    Some(
        serde_json::json!({"quads":output,"activate":!actions.is_empty(),"actions":actions,"measure":measure.to_array()}),
    )
}

#[test]
fn widget_bridge_measures_draws_and_forwards_press() {
    use amper_ui::{Draw2d, Model, NodeView, Quad, UiAction, UiInput, Widget};
    struct Bar(bool);
    impl Widget for Bar {
        fn measure(&self, _: &NodeView<'_>, size: Vec2) -> Vec2 {
            size
        }
        fn input(&mut self, _: &NodeView<'_>, event: &UiInput) -> Option<UiAction> {
            self.0 |= matches!(event, UiInput::Press);
            None
        }
        fn draw(&self, node: &NodeView<'_>, _: &Model, d: &mut Draw2d<'_>) {
            if self.0 {
                d.quads.push(Quad {
                    at: Vec2::ZERO,
                    size: node.size,
                    color: [1.; 3],
                })
            }
        }
    }
    let request =
        serde_json::json!({"widget":"bar","events":[{"size":[32,16],"wheel":0,"pressed":true}]});
    let reply = widget_reply(&request, &mut Bar(false), &Model::default()).unwrap();
    assert_eq!(reply["measure"], serde_json::json!([32., 16.]));
    assert_eq!(reply["quads"][0][1], reply["measure"]);
}
