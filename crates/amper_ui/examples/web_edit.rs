//! Browser regression fixture. Build for wasm32-unknown-unknown with webgpu,
//! run wasm-bindgen --target web, then serve tests/web_edit.html beside the output.
fn main() {}

#[cfg(target_arch = "wasm32")]
mod browser {
    use amper_client_core::DataPath;
    use amper_input::Input;
    use amper_ui::{Kind, Ui, WebIme};
    use wasm_bindgen::prelude::*;
    use web_sys::{Event, HtmlInputElement};

    #[wasm_bindgen]
    pub fn check_edit(case: &str) -> Result<(), JsValue> {
        let document = web_sys::window().unwrap().document().unwrap();
        let canvas = document.create_element("canvas")?.dyn_into()?;
        let mut ime = WebIme::new(canvas)?;
        let mut input = Input::default();
        let mut ui = Ui::default();
        ui.load_font(&DataPath::from_bytes(
            "Inter-Regular.ttf",
            &include_bytes!("../../../tests/golden/ui-kit/fonts/Inter-Regular.ttf")[..],
            0,
        ))
        .unwrap();
        if case == "password" {
            let slot = ui.model().declare("entry", Kind::Text);
            let form = br#"{"screen":"form","layer":"menu","root":{"text_input":{
                "id":"field","bind":"entry","password":true,"style":{"size":[300,50]}
            }}}"#;
            let screen = ui
                .load_screen(&DataPath::from_bytes("form.json", &form[..], 0))
                .unwrap();
            ui.push(screen);
            ui.layout([800, 600]);
            let node = ui.node(screen, "field").unwrap();
            ui.focus(node);
            ime.sync(&mut ui, &mut input)?;
            let field = ime.element().clone();
            let control: web_sys::HtmlElement = document.create_element("button")?.dyn_into()?;
            control.set_attribute("data-amper-control", "true")?;
            document.body().unwrap().append_child(&control)?;
            // A temporary loss of DOM focus must allow a fill to reach the live field.
            control.focus()?;
            field.set_value("sample");
            field.dispatch_event(&Event::new("input")?)?;
            ime.sync(&mut ui, &mut input)?;
            if field.type_() != "password"
                || field.value() != "sample"
                || ui.model().text(slot) != Some("sample")
            {
                return Err("a fill was lost while the field was active".into());
            }
            ui.pop(amper_ui::LayerName::Menu);
            ime.sync(&mut ui, &mut input)?;
            if !field.value().is_empty()
                || document.active_element().as_ref() != Some(control.as_ref())
            {
                return Err("closing the form retained its value or stole focus".into());
            }
            control.remove();
            ui.push(screen);
            ui.layout([800, 600]);
            ui.focus(node);
            ime.sync(&mut ui, &mut input)?;
            if field.value() != "sample" {
                return Err("clearing the browser input changed the model".into());
            }
            ime.discard_edits();
            if !field.value().is_empty() {
                return Err("the covered field retained the value".into());
            }
            ime.sync(&mut ui, &mut input)?;
            if field.value() != "sample" {
                return Err("uncovering the field lost its value".into());
            }
            ui.end_editing();
            ime.sync(&mut ui, &mut input)?;
            if !field.value().is_empty() {
                return Err("ending editing retained the value".into());
            }
            ui.focus(node);
            ime.sync(&mut ui, &mut input)?;
            field.dispatch_event(&Event::new("compositionstart")?)?;
            ui.model().reset_text(slot, "");
            ui.layout([800, 600]);
            ime.sync(&mut ui, &mut input)?;
            if !field.value().is_empty() {
                return Err("a form reset retained the value during composition".into());
            }
            field.set_value("sample");
            drop(ime);
            if !field.value().is_empty() {
                return Err("the detached input retained the value".into());
            }
            return Ok(());
        }
        if matches!(case, "click" | "composition" | "change") {
            use amper_ui::MenuActions;
            use glam::Vec2;

            let items = ui.model().declare("items", Kind::List);
            ui.declare_item_field("items", "label", Kind::Text);
            ui.model().set_len(items, 2);

            for i in 0..2 {
                ui.model().item(items, i).declare("label", Kind::Text);
            }
            let screen = ui
                .load_screen(&DataPath::from_bytes(
                    "rows.json",
                    &include_bytes!("../tests/edit_rows.json")[..],
                    0,
                ))
                .unwrap();
            ui.push(screen);
            ui.layout([2560, 1440]);
            let origin = ui.node_rect(ui.node(screen, "rows").unwrap()).unwrap().min;
            let save = ui.node(screen, "save").unwrap();
            let button = ui.node_rect(save).unwrap().min + Vec2::new(10., 10.);
            let second = ui.hit(origin + Vec2::new(20., 70.)).unwrap();
            ui.focus(second);
            input.load_actions(&DataPath::from_bytes("actions.json",
                &br#"{"contexts":{"menu":{"actions":{"ui_pointer":{"kind":"button","bindings":[{"device":"keyboard_mouse","control":"MouseLeft"}]}}}}}"#[..],0)).unwrap();
            let menu = MenuActions::new(&input);
            ime.sync(&mut ui, &mut input)?;
            let field: HtmlInputElement = document.active_element().unwrap().dyn_into()?;
            if case == "composition" {
                field.dispatch_event(&Event::new("compositionstart")?)?;
            }
            field.dispatch_event(&Event::new("beforeinput")?)?;
            field.set_value("字");
            field.dispatch_event(&Event::new("input")?)?;
            if case == "composition" {
                field.dispatch_event(&Event::new("compositionend")?)?;
            }
            let click = case != "change";
            if click {
                input.queue_cursor(button);
            }
            let mut changes = vec![];
            for frame in 0..2 {
                ime.begin_frame(&mut ui, &mut input);
                input.sample(Default::default());
                if frame == 0 && click {
                    let pointer = input.action("ui_pointer");
                    input.set_action(pointer, true, Vec2::ZERO);
                    input.set_action(pointer, false, Vec2::ZERO);
                }
                ui.clear_actions();
                menu.dispatch(&input, &mut ui);
                for action in ui.actions() {
                    if ui.action_name(action.name) == Some("rename") {
                        changes.push((frame, action.index, action.node));
                    }
                }
                if click && frame == 0 {
                    if ui.is_editing()
                        || !ui
                            .actions()
                            .iter()
                            .any(|a| a.node == save && ui.action_name(a.name) == Some("save"))
                    {
                        return Err("pointer did not move focus".into());
                    }
                    if ui.action_name(ui.actions()[0].name) != Some("rename") {
                        return Err("Save arrived before the change".into());
                    }
                    let mut row = ui.model().item(items, 1);
                    let label = row.declare("label", Kind::Text);
                    if row.text(label) != Some("字") {
                        return Err("last edit missing at submission".into());
                    }
                }
                ime.sync(&mut ui, &mut input)?;
            }
            if changes != [(0, Some(1), second)] {
                return Err("missing, late or duplicate row change".into());
            }
            return Ok(());
        }
        let slot = ui.model().declare("label", Kind::Text);
        let full = format!("{}ABCD", "界".repeat(340));
        let almost = "a".repeat(1023);
        let original = match case {
            "insert" | "replace" => &full,
            "queued" => &almost,
            "separator" => "",
            "space" => "a\nb",
            "breaks" => "a\r\n😀\nbc",
            _ => return Err("unknown case".into()),
        };
        ui.model().set_text(slot, original);
        let screen = ui.load_screen(&DataPath::from_bytes("edit.json",
            &br#"{"screen":"edit","layer":"menu","root":{"text_input":{"id":"field","bind":"label","style":{"size":[300,50]}}}}"#[..],0)).unwrap();
        ui.push(screen);
        ui.layout([800, 600]);
        ui.focus(ui.node(screen, "field").unwrap());
        ime.sync(&mut ui, &mut input)?;
        let field: HtmlInputElement = document.active_element().unwrap().dyn_into()?;
        let (start, end, text, expected, caret) = match case {
            "separator" => (0, 0, "\u{2028}", "\u{2028}a".to_string(), 2),
            "queued" => (1023, 1023, "😀", format!("{almost}a"), 1024),
            "space" => (1, 2, " ", "a b".to_string(), 2),
            "insert" => (0, 0, "新", full, 0),
            "replace" => (0, 2, "😀界", format!("😀{}ABCD", "界".repeat(338)), 2),
            _ => {
                if field.value() != "a  😀 bc" || field.selection_start()? != Some(8) {
                    return Err("browser stripped breaks or shifted caret".into());
                }
                (6, 7, "字", "a\r\n😀\n字c".to_string(), 7)
            }
        };
        field.set_selection_range(start, end)?;
        field.dispatch_event(&Event::new("select")?)?;
        ime.sync(&mut ui, &mut input)?;
        if matches!(case, "replace" | "breaks" | "queued") {
            field.dispatch_event(&Event::new("compositionstart")?)?;
        }
        field.dispatch_event(&Event::new("beforeinput")?)?;
        field.set_range_text(text)?;
        let pos = start + text.encode_utf16().count() as u32;
        field.set_selection_range(pos, pos)?;
        field.dispatch_event(&Event::new("input")?)?;
        if matches!(case, "replace" | "breaks" | "queued") {
            field.dispatch_event(&web_sys::CompositionEvent::new("compositionupdate")?.into())?;
            ime.sync(&mut ui, &mut input)?;
            field.dispatch_event(&Event::new("compositionend")?)?;
        }
        if matches!(case, "queued" | "separator") {
            field.dispatch_event(&Event::new("beforeinput")?)?;
            field.set_range_text("a")?;
            field.set_selection_range(pos + 1, pos + 1)?;
            field.dispatch_event(&Event::new("input")?)?;
        }
        ime.sync(&mut ui, &mut input)?;
        if ui.model().text(slot) != Some(expected.as_str())
            || ui.take_edit_rejected() != matches!(case, "insert" | "replace" | "queued")
            || ui.take_edit_rejected()
            || field.selection_start()? != Some(caret)
            || field.value()
                != expected
                    .replace(['\r', '\n'], " ")
                    .replace('\u{2028}', "\u{2002}")
        {
            return Err("model, mirror or selection mismatch".into());
        }
        Ok(())
    }
}
