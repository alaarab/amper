//! Window, fixed ticks and HUD shared by four local games.
use amper_client::{
    DataPath, Error,
    app::{self, AppConfig, Game, InitCx, PresentCx, SimCx, UiCx},
    glam::{Affine3A, Quat, Vec3, camera::rh},
    input::ActionId,
    render::{Lighting, Look, ModelId, Preset, primitives},
    ui::{Kind, SlotId},
};

#[cfg(not(target_arch = "wasm32"))]
mod replay;

#[derive(Clone, Copy)]
pub enum Key {
    Left,
    Right,
    Up,
    Down,
    Space,
    Reset,
}
pub use Key::*;

pub struct Keys {
    pressed: [bool; 6],
    held: [bool; 6],
}
impl Keys {
    pub fn tap(&self, key: Key) -> bool {
        self.pressed[key as usize]
    }
    pub fn down(&self, key: Key) -> bool {
        self.held[key as usize]
    }
}

pub trait Play: Default + 'static {
    const TITLE: &'static str;
    const HELP: &'static str;
    const GOAL: &'static str;
    // Start frame, action and duration in frames for a reproducible playthrough.
    const DEMO: &'static [(u64, Key, u64)];
    fn tick(&mut self, keys: &Keys) -> Option<&'static str>;
    fn score(&self) -> String;
    fn draw(&self, cx: &mut PresentCx<'_>);
}

fn config<P: Play>() -> AppConfig {
    AppConfig {
        title: P::TITLE,
        settings_key: env!("CARGO_BIN_NAME"),
        ..Default::default()
    }
}

pub fn run<P: Play>() -> Result<(), Error> {
    #[cfg(not(target_arch = "wasm32"))]
    if std::env::args_os().len() > 1 {
        return replay::run::<P>();
    }
    app::run(config::<P>(), Round::<P>::new);
    Ok(())
}

struct Round<P> {
    game: P,
    actions: [ActionId; 6],
    score: SlotId,
    message: SlotId,
    remaining: f32,
    result: Option<&'static str>,
}

const BOX: ModelId = ModelId(1);
const BALL: ModelId = ModelId(2);
const DT: f32 = 1.0 / 60.0;

impl<P: Play> Round<P> {
    fn new(cx: &mut InitCx<'_>) -> Result<Self, Error> {
        cx.input.load_actions(&DataPath::from_bytes(
            "actions.json",
            include_bytes!("actions.json").as_slice(),
            0,
        ))?;
        let actions =
            ["left", "right", "up", "down", "play", "reset"].map(|name| cx.input.action(name));

        cx.ui.load_font(&DataPath::from_bytes(
            "Inter-Regular.ttf",
            include_bytes!("../assets/Inter-Regular.ttf").as_slice(),
            0,
        ))?;
        let model = cx.ui.model();
        let title = model.declare("title", Kind::Text);
        let controls = model.declare("controls", Kind::Text);
        let score = model.declare("score", Kind::Text);
        let message = model.declare("message", Kind::Text);
        model.set_text(title, P::TITLE);
        model.set_text(controls, &format!("{}      /      R  Restart", P::HELP));
        let screen = cx.ui.load_screen(&DataPath::from_bytes(
            "hud.json",
            include_bytes!("hud.json").as_slice(),
            0,
        ))?;
        cx.ui.push(screen);

        cx.render.preset = Preset::Mobile;
        cx.render.set_clear_color([0.006, 0.014, 0.035, 1.0]);
        cx.render.set_lighting(&Lighting {
            sun_direction: Vec3::new(0.45, -1., -0.55).normalize(),
            sun_color: [1.; 3],
            sun_intensity: 0.72,
            ambient: [0.4, 0.44, 0.5],
        });
        cx.render.register_model(BOX, primitives::cuboid());
        cx.render.register_model(BALL, primitives::sphere(20, 12));
        for id in [BOX, BALL] {
            cx.render
                .set_material_module(id, primitives::lit_material([1.; 3]));
        }
        Ok(Self {
            game: P::default(),
            actions,
            score,
            message,
            remaining: 0.,
            result: None,
        })
    }
}

impl<P: Play> Game for Round<P> {
    fn simulate(&mut self, cx: &mut SimCx<'_>) {
        // Bound catch-up after a long stall. Leave presses latched on sub-tick frames.
        self.remaining += cx.time.dt;
        if self.remaining > 0.25 {
            self.remaining = 0.25;
        }
        while self.remaining >= DT {
            self.remaining -= DT;
            let tick = cx.input.tick_latch().consume();
            let keys = Keys {
                pressed: self.actions.map(|id| tick.get(id).pressed != 0),
                held: self.actions.map(|id| tick.state().held(id)),
            };
            if keys.tap(Reset) {
                self.game = P::default();
                self.result = None;
            } else if self.result.is_none() {
                self.result = self.game.tick(&keys);
            }
        }
    }

    fn present(&mut self, cx: &mut PresentCx<'_>) {
        self.game.draw(cx);
    }

    fn ui(&mut self, cx: &mut UiCx<'_>) {
        let model = cx.ui.model();
        model.set_text(self.score, &self.game.score());
        model.set_text(self.message, self.result.unwrap_or(P::GOAL));
    }
}

// Size the view to keep the play area between the two HUD rows.
pub fn camera(cx: &mut PresentCx<'_>, eye: [f32; 3], height: f32, width: f32) {
    let [w, h] = cx.size.map(|n| n.max(1) as f32);
    let half_h = if height * w < width * h {
        width * h / w
    } else {
        height
    } * 0.5;
    let half_w = half_h * w / h;
    cx.camera.set_matrices(
        rh::view::look_at_mat4(eye.into(), Vec3::ZERO, Vec3::Y),
        rh::proj::directx::orthographic(-half_w, half_w, -half_h, half_h, 0.1, 80.),
    );
}

pub type Color = [f32; 3];
pub const GOLD: Color = [1., 0.59, 0.05];
pub const MINT: Color = [0.06, 0.95, 0.68];
pub const CORAL: Color = [1., 0.14, 0.16];
pub const INK: Color = [0.035, 0.077, 0.15];
pub const WHITE: Color = [0.9, 0.96, 1.];

// Positions are at the base of each primitive.
pub fn block(cx: &mut PresentCx<'_>, at: [f32; 3], size: [f32; 3], color: Color) {
    mesh(cx, BOX, at, size, color);
}
pub fn ball(cx: &mut PresentCx<'_>, at: [f32; 3], diameter: f32, color: Color) {
    mesh(cx, BALL, at, [diameter; 3], color);
}
fn mesh(cx: &mut PresentCx<'_>, id: ModelId, at: [f32; 3], size: [f32; 3], color: Color) {
    let transform =
        Affine3A::from_scale_rotation_translation(size.into(), Quat::IDENTITY, at.into());
    cx.scene.mesh(
        id,
        transform,
        &Look {
            color,
            ..Default::default()
        },
    );
}

#[cfg(all(test, not(target_arch = "wasm32")))]
pub fn check_round<P: Play>(moves: &[(u64, Key, u64)], frames: u32, result: &str) {
    use amper_client::{headless::Gpu, input::keyboard::KeyCode, ui::KeyStroke};
    let mut client = replay::scripted::<P>(Gpu::None, moves).unwrap();
    client.step(frames);
    assert_eq!(client.game().result, Some(result));
    // Also exercise the physical binding, including a short press between ticks.
    for down in [true, false] {
        client.key(&KeyStroke::text(KeyCode::KeyR, "r", down));
    }
    client.step(2);
    assert_eq!(client.game().result, None);
    assert_eq!(client.game().game.score(), P::default().score());
}
