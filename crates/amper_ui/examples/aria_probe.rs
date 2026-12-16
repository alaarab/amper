//! Browser regression probe. See the accessibility chapter for build and run steps.
fn main() {
    #[cfg(all(target_arch = "wasm32", feature = "dev"))]
    browser::run();
    #[cfg(not(all(target_arch = "wasm32", feature = "dev")))]
    eprintln!("Run this probe in a browser with the dev feature.");
}
#[cfg(all(target_arch = "wasm32", feature = "dev"))]
mod browser {
    use amper_client_core::DataPath;
    use amper_ui::{Ui, UiInput, accessibility::Bridge};
    use web_sys::KeyboardEvent;
    pub fn run() {
        let mut ui = Ui::default();
        ui.load_font(&DataPath::from_bytes(
            "Inter.ttf",
            &include_bytes!("../../../tests/golden/ui-kit/fonts/Inter-Regular.ttf")[..],
            0,
        ))
        .unwrap();
        let screen = ui
            .load_screen(&DataPath::from_bytes(
                "dialog.json",
                amper_ui::DIALOG_SCREEN,
                0,
            ))
            .unwrap();
        ui.push(screen);
        ui.layout([800, 600]);
        let mut bridge = Bridge::default();
        let doc = web_sys::window().unwrap().document().unwrap();
        let active = || doc.active_element().unwrap();
        let mut log = String::new();
        bridge.sync(&mut ui);
        log.push_str(&active().get_attribute("aria-label").unwrap());
        ui.input(UiInput::Tab { backwards: false });
        bridge.sync(&mut ui);
        log.push_str(&active().get_attribute("aria-label").unwrap());
        let event = KeyboardEvent::new("keydown").unwrap();
        js_key(&event, "Tab");
        active().dispatch_event(&event).unwrap();
        bridge.sync(&mut ui);
        log.push_str(&active().get_attribute("aria-label").unwrap());
        let event = KeyboardEvent::new("keydown").unwrap();
        js_key(&event, "ArrowUp");
        active().dispatch_event(&event).unwrap();
        bridge.sync(&mut ui);
        log.push_str(&active().get_attribute("aria-label").unwrap());
        let outside = doc.create_element("button").unwrap();
        doc.body().unwrap().append_child(&outside).unwrap();
        use wasm_bindgen::JsCast;
        outside
            .unchecked_ref::<web_sys::HtmlElement>()
            .focus()
            .unwrap();
        ui.input(UiInput::Tab { backwards: false });
        bridge.sync(&mut ui);
        if active() == outside {
            log.push_str("Outside")
        }
        outside.remove();
        ui.pop(amper_ui::LayerName::Modal);
        ui.register_widget("dial", Box::new(Dial(0)));
        let dial=ui.load_screen(&DataPath::from_bytes("dial.json",&br#"{"screen":"dial","layer":"menu","default_focus":"volume","root":{"custom":{"id":"volume","interactive":true,"widget":"dial","style":{"size":[100,100]}}}}"#[..],0)).unwrap();
        ui.push(dial);
        ui.layout([800, 600]);
        bridge.sync(&mut ui);
        for key in ["ArrowRight", "ArrowLeft"] {
            let event = KeyboardEvent::new("keydown").unwrap();
            js_key(&event, key);
            active().dispatch_event(&event).unwrap();
            bridge.sync(&mut ui);
            ui.dispatch_accessibility();
            bridge.sync(&mut ui);
            log.push_str(&active().get_attribute("aria-valuenow").unwrap());
        }
        use amper_ui::accessibility::{FieldKind, InspectorField};
        let mut field = InspectorField {
            bounds: Rect::new(1., 1., 150., 30.),
            selection: 1,
            revision: Some(1),
            disabled: false,
            owner: "Light".into(),
            index: 0,
            axis: 0,
            cell: 0,
            name: "Levels item 0".into(),
            value: "10".into(),
            kind: FieldKind::Edit,
        };
        ui.accessible_fields(vec![field.clone()]);
        ui.publish_editor_focus(Some(&field), None);
        bridge.sync(&mut ui);
        let old = active().dyn_into::<web_sys::HtmlInputElement>().unwrap();
        old.set_value("99");
        old.dispatch_event(&web_sys::Event::new("change").unwrap())
            .unwrap();
        field.revision = Some(2);
        field.value = "20".into();
        ui.accessible_fields(vec![field.clone()]);
        ui.publish_editor_focus(Some(&field), None);
        bridge.sync(&mut ui);
        if !old.is_connected()
            && active()
                .dyn_into::<web_sys::HtmlInputElement>()
                .unwrap()
                .value()
                == "20"
            && ui.accessible_fields(vec![field.clone()]).is_none()
        {
            log.push_str("Fresh")
        }
        // Simulate the history restoration published by the editor integration test.
        field.value = "11".into();
        ui.accessible_fields(vec![field.clone()]);
        bridge.sync(&mut ui);
        let draft = active().dyn_into::<web_sys::HtmlInputElement>().unwrap();
        draft.set_value("88");
        field.selection = 2;
        field.value = "10".into();
        ui.accessible_fields(vec![field.clone()]);
        ui.publish_editor_focus(Some(&field), None);
        bridge.sync(&mut ui);
        if !draft.is_connected()
            && active()
                .dyn_into::<web_sys::HtmlInputElement>()
                .unwrap()
                .value()
                == "10"
            && ui.accessible_fields(vec![field]).is_none()
        {
            log.push_str("Undo")
        }
        assert_eq!(log, "CancelApplyCancelApplyOutside10FreshUndo");
        doc.body()
            .unwrap()
            .set_attribute("data-test", &log)
            .unwrap();
    }
    use wasm_bindgen::prelude::*;
    #[wasm_bindgen(
        inline_js = "export function js_key(e,key) { Object.defineProperty(e, 'key', {value: key}); }"
    )]
    extern "C" {
        fn js_key(e: &KeyboardEvent, key: &str);
    }

    struct Dial(i32);
    use amper_ui::{Draw2d, Model, NodeRef, NodeView, Widget, accesskit::*};
    impl Widget for Dial {
        fn measure(&self, _: &NodeView<'_>, avail: glam::Vec2) -> glam::Vec2 {
            avail
        }
        fn draw(&self, _: &NodeView<'_>, _: &Model, _: &mut Draw2d<'_>) {}
        fn accessibility(&self, _: NodeRef, _: &Model, n: &mut Node) {
            n.set_role(Role::Slider);
            n.set_numeric_value(self.0 as f64);
            n.set_min_numeric_value(0.);
            n.set_max_numeric_value(10.);
            n.set_numeric_value_step(1.);
            n.add_action(Action::Increment);
            n.add_action(Action::Decrement);
        }
        fn accessibility_action(&mut self, _: NodeRef, r: &ActionRequest) -> bool {
            match r.action {
                Action::Increment => self.0 = (self.0 + 1).min(10),
                Action::Decrement => self.0 = (self.0 - 1).max(0),
                _ => return false,
            }
            true
        }
    }
}
