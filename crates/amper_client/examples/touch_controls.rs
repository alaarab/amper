//! Touch on a phone or tablet: a virtual stick moves a marker, a button counts presses and a
//! line of text reports fingers, taps and the safe area. On a desktop the mouse emulates one
//! finger.
//!
//! Run it with `cargo run -p amper_client --example touch_controls`, or package it for the
//! iOS simulator with `scripts/ios-app touch_controls`.

use amper_client::{
    DataPath, Error,
    app::{self, AppConfig, Game, InitCx, PresentCx, ShellCx, SimCx, UiCx},
    glam::Vec2,
    input::{ActionId, ControlArea, DeadZone, Gesture, TouchControls},
    ui::{Kind, SlotId},
};

const FONT: &[u8] = include_bytes!("assets/Inter-Regular.ttf");

/// Two actions with no bindings of their own: the on-screen controls drive them.
const ACTIONS: &[u8] = br#"{"contexts":{"play":{"actions":{
    "move":{"kind":"axis2","bindings":[]},
    "jump":{"kind":"button","bindings":[]}
}}}}"#;

/// One status line, bound to the model, and labels over the two controls.
const SCREEN: &[u8] = br#"{"screen":"touch","layer":"hud","root":{"box":{
    "style":{"size":["100%","100%"]},
    "children":[
        {"text":{"bind":"status","style":{"anchor":"top_left","left":48,"top":48,
            "size":[1400,"auto"],"wrap":true,"font_size":36,"colour":[0.92,0.96,1.0,1.0]}}},
        {"text":{"text":"stick","style":{"anchor":"bottom_left","left":120,"bottom":120,
            "font_size":40,"colour":[0.6,0.7,0.8,1.0]}}},
        {"text":{"text":"jump","style":{"anchor":"bottom_right","right":120,"bottom":120,
            "font_size":40,"colour":[0.6,0.7,0.8,1.0]}}}
    ]}}}"#;

fn main() {
    app::run(config(), Touch::new);
}

fn config() -> AppConfig {
    AppConfig {
        title: "Amper touch controls",
        settings_key: "amper-touch-controls",
        ..AppConfig::default()
    }
}

struct Touch {
    movement: ActionId,
    jump: ActionId,
    status: SlotId,
    /// The marker's position in the unit square, moved by the stick.
    marker: Vec2,
    jumps: u32,
    taps: u32,
    fingers: usize,
    /// How often the app was put in the background, over every start: saved in `suspended`.
    put_away: u64,
    /// The screen size, in logical pixels, the controls were last placed for.
    screen: Vec2,
}

impl Touch {
    fn new(cx: &mut InitCx<'_>) -> Result<Self, Error> {
        cx.input
            .load_actions(&DataPath::from_bytes("actions.json", ACTIONS, 0))?;
        let movement = cx.input.action("move");
        let jump = cx.input.action("jump");

        cx.ui
            .load_font(&DataPath::from_bytes("Inter-Regular.ttf", FONT, 0))?;
        let status = cx.ui.model().declare("status", Kind::Text);
        let screen = cx
            .ui
            .load_screen(&DataPath::from_bytes("touch.screen.json", SCREEN, 0))?;
        cx.ui.push(screen);
        cx.render.set_clear_color([0.07, 0.10, 0.14, 1.0]);
        Ok(Self {
            movement,
            jump,
            status,
            marker: Vec2::splat(0.5),
            jumps: 0,
            taps: 0,
            fingers: 0,
            put_away: cx
                .settings
                .game
                .get("put_away")
                .and_then(serde_json::Value::as_u64)
                .unwrap_or(0),
            screen: Vec2::ZERO,
        })
    }
}

/// A stick in the bottom-left corner and a button in the bottom-right one, 150 logical
/// pixels (points on iOS) in from the edges of a `screen`-sized window.
fn controls(movement: ActionId, jump: ActionId, screen: Vec2) -> TouchControls {
    let mut controls = TouchControls::new();
    controls.set_screen(screen);
    controls.stick(
        movement,
        ControlArea::circle(Vec2::new(150.0, screen.y - 150.0), 110.0),
        90.0,
        DeadZone {
            inner: 0.15,
            outer: 1.0,
        },
    );
    controls.button(jump, ControlArea::circle(screen - Vec2::splat(150.0), 70.0));
    controls
}

impl Game for Touch {
    fn simulate(&mut self, cx: &mut SimCx<'_>) {
        let state = cx.input.state();
        let dt = cx.time.dt;
        self.marker = (self.marker + state.axis(self.movement) * Vec2::new(1.0, -1.0) * dt * 0.5)
            .clamp(Vec2::ZERO, Vec2::ONE);
        self.jumps += state.pressed(self.jump);
        self.taps += cx
            .input
            .gestures()
            .iter()
            .filter(|gesture| matches!(gesture, Gesture::Tap { .. }))
            .count() as u32;
        self.fingers = cx.input.touches().count();
    }

    /// The platform may end a suspended app without another word, so save here.
    fn suspended(&mut self, cx: &mut ShellCx<'_>) {
        self.put_away += 1;
        cx.settings
            .game
            .insert("put_away".into(), self.put_away.into());
        cx.shell.save_settings = true;
    }

    fn present(&mut self, _: &mut PresentCx<'_>) {}

    fn ui(&mut self, cx: &mut UiCx<'_>) {
        let scale = cx.ui.scale_factor();
        let [width, height] = cx.ui.viewport();
        // Place the controls again whenever the window turns or resizes.
        let screen = Vec2::new(width as f32, height as f32) / scale;
        if screen != self.screen {
            if self.screen == Vec2::ZERO {
                // ci/ios-sim.sh waits for this line before it puts the app away.
                println!("touch_controls ready");
            }
            self.screen = screen;
            cx.input
                .set_touch_controls(Some(controls(self.movement, self.jump, screen)));
        }
        let area = cx.ui.safe_area();
        let text = format!(
            "put away {}  fingers {}  taps {}  jumps {}  marker {:.2}, {:.2}\nsafe area {:.0} {:.0} {:.0} {:.0}",
            self.put_away,
            self.fingers,
            self.taps,
            self.jumps,
            self.marker.x,
            self.marker.y,
            area.top,
            area.right,
            area.bottom,
            area.left,
        );
        cx.ui.model().set_text(self.status, &text);
    }
}
