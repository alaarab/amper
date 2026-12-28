//! A sign-in form: a username field and a password field marked for the platform's password
//! AutoFill. The password field takes focus at launch, so on a phone the keyboard comes up
//! with its QuickType bar; a long press on the field offers Paste. A status line reports
//! what reached the game.
//!
//! Run it with `cargo run -p amper_client --example sign_in`, or package it for the iOS
//! simulator with `scripts/ios-app sign_in`.

use amper_client::{
    DataPath, Error,
    app::{self, AppConfig, Game, InitCx, PresentCx, SimCx, UiCx},
    ui::{Kind, MenuActions, ScreenId, SlotId, UiScale},
};

const FONT: &[u8] = include_bytes!("assets/Inter-Regular.ttf");

const SCREEN: &[u8] = br#"{"screen":"sign_in","layer":"menu","default_focus":"password",
  "root":{"box":{"style":{"size":["100%","100%"],"flex":"column","align":"center","gap":8,"padding":16},
    "children":[
      {"box":{"style":{"size":["100%",48]}}},
      {"text":{"text":"Username","style":{"size":[320,24],"font_size":18}}},
      {"text_input":{"id":"username","bind":"username","autofill":"username",
        "style":{"size":[320,44],"font_size":18,"background":[0.16,0.2,0.26,1.0]}}},
      {"text":{"text":"Password","style":{"size":[320,24],"font_size":18}}},
      {"text_input":{"id":"password","bind":"password","password":true,
        "style":{"size":[320,44],"font_size":18,"background":[0.16,0.2,0.26,1.0]}}},
      {"text":{"bind":"status","style":{"size":[320,60],"wrap":true,"font_size":16,"colour":[0.7,0.85,1.0,1.0]}}}
    ]}}}"#;

const ACTIONS: &[u8] = br#"{"contexts":{"menu":{"actions":{"ui_pointer":{"kind":"button",
  "bindings":[{"device":"keyboard_mouse","control":"MouseLeft"}]}}}}}"#;

fn main() {
    app::run(config(), SignIn::new);
}

fn config() -> AppConfig {
    AppConfig {
        title: "Amper sign-in",
        settings_key: "amper-sign-in",
        ..AppConfig::default()
    }
}

/// The simulator moves away from a filled field and back on successive frames.
enum Refocus {
    Leave,
    Return,
    Check,
}

struct SignIn {
    username: SlotId,
    password: SlotId,
    status: SlotId,
    area: String,
    screen: ScreenId,
    menu: MenuActions,
    fields: String,
    pressed: Option<u32>,
    refocus: Option<Refocus>,
}

impl SignIn {
    fn new(cx: &mut InitCx<'_>) -> Result<Self, Error> {
        cx.ui
            .load_font(&DataPath::from_bytes("Inter-Regular.ttf", FONT, 0))?;
        cx.ui.set_scale_policy(UiScale::Auto);
        let model = cx.ui.model();
        let username = model.declare("username", Kind::Text);
        let password = model.declare("password", Kind::Text);
        let status = model.declare("status", Kind::Text);
        // The AutoFill check (ci/ios-autofill.sh) also starts with an empty form.
        let user = std::env::var("AMPER_SIGN_IN_USER").unwrap_or_else(|_| "player".into());
        model.set_text(username, &user);
        // Set, the password is one being chosen, as on a create-account form.
        let text = String::from_utf8_lossy(SCREEN);
        let text = if std::env::var_os("AMPER_SIGN_IN_NEW").is_some() {
            text.replace(
                r#""password":true"#,
                r#""password":true,"autofill":"new_password""#,
            )
        } else {
            text.into_owned()
        };
        // Set, the form is in the middle, so it moves with the keyboard, and has a button.
        let centred = std::env::var_os("AMPER_SIGN_IN_CENTRED").is_some();
        let text = if centred {
            text.replace(
                r#""align":"center","gap""#,
                r#""align":"center","justify":"center","gap""#,
            )
            .replace(
                r#"      {"text":{"bind":"status""#,
                r#"      {"button":{"id":"go","on":{"activate":"go"},"style":{"size":[320,44]}}},
      {"text":{"bind":"status""#,
            )
        } else {
            text
        };
        let screen = cx.ui.load_screen(&DataPath::from_bytes(
            "sign_in.screen.json",
            text.into_bytes(),
            0,
        ))?;
        cx.ui.push(screen);
        cx.input
            .load_actions(&DataPath::from_bytes("sign_in.actions.json", ACTIONS, 0))?;
        cx.render.set_clear_color([0.07, 0.10, 0.14, 1.0]);
        Ok(Self {
            username,
            password,
            status,
            area: String::new(),
            screen,
            menu: MenuActions::new(cx.input),
            fields: String::new(),
            pressed: centred.then_some(0),
            refocus: std::env::var_os("AMPER_SIGN_IN_REFOCUS").map(|_| Refocus::Leave),
        })
    }
}

impl Game for SignIn {
    fn simulate(&mut self, _: &mut SimCx<'_>) {}

    fn present(&mut self, _: &mut PresentCx<'_>) {}

    fn ui(&mut self, cx: &mut UiCx<'_>) {
        cx.ui.clear_actions();
        self.menu.dispatch(cx.input, cx.ui);
        if let Some(pressed) = &mut self.pressed {
            *pressed += cx.ui.actions().len() as u32;
        }
        // The simulator check (ci/ios-autofill.sh) reads the safe area from this file.
        let area = cx.ui.safe_area();
        let [width, height] = cx.ui.viewport();
        let area = format!(
            "{} {} {} {} {}",
            if width > height {
                "sideways"
            } else {
                "upright"
            },
            area.top,
            area.right,
            area.bottom,
            area.left
        );
        if area != self.area {
            if let Some(path) = std::env::var_os("AMPER_SIGN_IN_AREA") {
                let _ = std::fs::write(path, &area);
            }
            self.area = area;
        }
        // And the middle of each field and the button, as parts of the view, to touch it there.
        let fields: Vec<String> = ["username", "password", "go"]
            .iter()
            .filter_map(|id| cx.ui.node_rect(cx.ui.node(self.screen, id)?))
            .map(|rect| {
                let x = (rect.min.x + rect.size.x / 2.0) / width as f32;
                let y = (rect.min.y + rect.size.y / 2.0) / height as f32;
                format!("{x} {y}")
            })
            .collect();
        let fields = fields.join(" ");
        if fields != self.fields {
            if let Some(path) = std::env::var_os("AMPER_SIGN_IN_FIELDS") {
                let _ = std::fs::write(path, &fields);
            }
            self.fields = fields;
        }
        let editing_password = cx.ui.editing_password();
        let model = cx.ui.model();
        let user = model.text(self.username).unwrap_or_default().to_owned();
        let value = model.text(self.password).unwrap_or_default();
        let mut text = format!(
            "username \"{user}\", password {} characters",
            value.chars().count()
        );
        // The input check types six letters and deletes one. Only report success
        // after seeing both focus changes and the exact result of one more key.
        match (&self.refocus, value) {
            (Some(Refocus::Leave), "amper") => {
                cx.ui.focus(cx.ui.node(self.screen, "username").unwrap());
                self.refocus = Some(Refocus::Return);
            }
            (Some(Refocus::Return), "amper") if !editing_password => {
                cx.ui.focus(cx.ui.node(self.screen, "password").unwrap());
                self.refocus = Some(Refocus::Check);
            }
            (Some(Refocus::Check), "amper" | "amperz") if editing_password => {
                text.push_str(", refocused");
            }
            _ => {}
        }
        if let Some(pressed) = self.pressed {
            text += &format!(", pressed {pressed}");
        }
        if cx.ui.model().text(self.status) != Some(&text) {
            // The AutoFill check (ci/ios-autofill.sh) reads the form from this file.
            if let Some(path) = std::env::var_os("AMPER_SIGN_IN_STATE") {
                let _ = std::fs::write(path, &text);
            }
            cx.ui.model().set_text(self.status, &text);
        }
    }
}
