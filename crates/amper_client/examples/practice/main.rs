#![allow(clippy::disallowed_methods)]

mod mesh;
pub mod rules;

#[cfg(all(
    not(target_arch = "wasm32"),
    any(test, not(feature = "example-window-only"))
))]
mod headless;

use amper_client::{
    DataPath, Error,
    app::{self, AppConfig, Game, InitCx, PresentCx, ShellCx, SimCx, UiCx},
    glam::{Affine3A, Quat, Vec2, Vec3, camera::rh},
    input::{ActionId, DeviceClass, Input},
    net::{
        DueSource, LocalAuthority, MatchLink, MatchView, NetsimProfile, Presenter, Sample,
        TickInput,
    },
    render::{Look, ModelId},
    shell::{ShellEvent, SurfaceStatus},
    ui::ScreenId,
};
use amper_core::Rules;
use rules::{ABILITY, BOTS, DODGE, Held, Moves, Replicator, SCALE, SEATS, World};

fn main() {
    run(rules::BUILT_IN);
}

/// Runs the game with these rules.
pub fn run(moves: Moves) {
    #[cfg(all(
        not(target_arch = "wasm32"),
        any(test, not(feature = "example-window-only"))
    ))]
    if let Err(error) = headless::run(moves) {
        eprintln!("{error}");
        std::process::exit(1);
    }
    #[cfg(any(
        target_arch = "wasm32",
        all(feature = "example-window-only", not(test))
    ))]
    app::run(config(), move |cx| Practice::new(cx, None, moves));
}

fn config() -> AppConfig {
    AppConfig {
        title: "Amper Practice",
        settings_key: "amper-practice",
        ..AppConfig::default()
    }
}

type Link = MatchLink<World, Replicator, BOTS, 0>;

#[derive(Clone, Copy)]
struct Actions {
    movement: ActionId,
    aim: ActionId,
    ability: ActionId,
    dodge: ActionId,
}

impl Actions {
    fn new(input: &mut Input) -> Result<Self, Error> {
        input.load_actions(&DataPath::from_bytes(
            "practice/actions.json",
            include_bytes!("actions.json").as_slice(),
            0,
        ))?;
        Ok(Self {
            movement: input.action("move"),
            aim: input.action("aim"),
            ability: input.action("ability"),
            dodge: input.action("dodge"),
        })
    }

    fn sample(self, input: &TickInput<'_>, mut aim: Vec2, origin: Vec2) -> Sample<Held, u8, bool> {
        let movement = input.state.axis(self.movement);
        let stick = input.state.axis(self.aim);
        if input.device == DeviceClass::Gamepad {
            if stick.length_squared() > 0.04 {
                aim = origin + stick * 3.0;
            }
        } else if let Some(cursor) = input.aim_ground {
            aim = cursor;
        }
        let press = u8::from(input.edges.get(self.ability).pressed != 0) * ABILITY
            + u8::from(input.edges.get(self.dodge).pressed != 0) * DODGE;
        Sample {
            held: Held {
                move_x: (movement.x * 127.0).round() as i8,
                move_z: (movement.y * 127.0).round() as i8,
                aim_x: (aim.x * SCALE).round() as i16,
                aim_z: (aim.y * SCALE).round() as i16,
            },
            press: (press != 0).then_some(press),
            request: None,
        }
    }
}

struct Practice {
    link: Link,
    actions: Actions,
    aim: Vec2,
    #[cfg(all(feature = "agent", debug_assertions))]
    moves: Moves,
    /// A move the agent chose, held until its next one.
    #[cfg(all(feature = "agent", debug_assertions))]
    agent_move: Option<Vec2>,
    presenter: Arena,
    overlay: Option<ScreenId>,
    overlay_pushed: bool,
    /// Frames still to draw once the display shows them, then quit: `AMPER_PRACTICE_QUIT_AFTER_FRAMES`,
    /// for an unattended smoke run (ci/windows-gpu-check.sh).
    quit_after: Option<u32>,
    presenting: bool,
    presented: u32,
    #[cfg(test)]
    probe: Probe,
}

/// One HUD button the headless test hovers and clicks with a scripted cursor.
#[cfg(test)]
struct Probe {
    screen: ScreenId,
    pushed: bool,
    /// Where the last layout put the button, in frame pixels.
    rect: Option<amper_client::ui::Rect>,
    hovered: u32,
    clicks: u32,
}

#[cfg(test)]
impl Probe {
    fn new(cx: &mut InitCx<'_>) -> Result<Self, Error> {
        let screen = cx.ui.load_screen(&DataPath::from_bytes(
            "practice/probe.screen.json",
            &br#"{"screen":"probe","layer":"hud","root":{"box":{"style":{"size":["100%","100%"]},"children":[
                {"button":{"id":"probe","on":{"activate":"probe"},
                    "style":{"position":"absolute","left":64,"top":64,"size":[320,120]}}}
            ]}}}"#[..],
            0,
        ))?;
        Ok(Self {
            screen,
            pushed: false,
            rect: None,
            hovered: 0,
            clicks: 0,
        })
    }

    /// Routes the cursor and the ability button to the UI, as a game's menu does.
    fn update(&mut self, cx: &mut UiCx<'_>, press: ActionId) {
        use amper_client::ui::UiInput;
        if !std::mem::replace(&mut self.pushed, true) {
            cx.ui.push(self.screen);
        }
        cx.ui.clear_actions();
        let pointer = cx.input.cursor_pixels();
        cx.ui
            .input(pointer.map_or(UiInput::PointerLeft, UiInput::Pointer));
        let edges = cx.input.state().get(press).edges;
        if edges.pressed > 0 {
            cx.ui.input(UiInput::Press);
        }
        if edges.released > 0 {
            cx.ui.input(UiInput::Release);
        }
        let node = cx.ui.node(self.screen, "probe");
        self.rect = node.and_then(|node| cx.ui.node_rect(node));
        self.hovered += u32::from(node.is_some() && cx.ui.hovered() == node);
        self.clicks += cx
            .ui
            .actions()
            .iter()
            .filter(|action| cx.ui.action_name(action.name) == Some("probe"))
            .count() as u32;
    }
}

fn quit_after_frames() -> Option<u32> {
    #[cfg(target_arch = "wasm32")]
    {
        None
    }
    #[cfg(not(target_arch = "wasm32"))]
    {
        std::env::var("AMPER_PRACTICE_QUIT_AFTER_FRAMES")
            .ok()?
            .parse()
            .ok()
    }
}

fn first_frame_probe() -> bool {
    #[cfg(target_arch = "wasm32")]
    {
        web_sys::window()
            .and_then(|window| window.location().search().ok())
            .is_some_and(|search| search.contains("first-frame-probe"))
    }
    #[cfg(not(target_arch = "wasm32"))]
    {
        std::env::var_os("AMPER_FIRST_FRAME_PROBE").is_some()
    }
}

impl Practice {
    fn new(
        cx: &mut InitCx<'_>,
        netsim: Option<NetsimProfile>,
        moves: Moves,
    ) -> Result<Self, Error> {
        #[cfg(not(target_arch = "wasm32"))]
        if std::env::var_os("AMPER_PRACTICE_MENU_FIRST").is_some() {
            cx.menu_first();
        }
        let actions = Actions::new(cx.input)?;
        mesh::register(cx.render);
        // A known opaque panel proves the stage-A clear+UI frame independently of the scene.
        let overlay = first_frame_probe()
            .then(|| {
                cx.ui.load_screen(&DataPath::from_bytes(
                    "practice/overlay.screen.json",
                    &br#"{"screen":"overlay","layer":"hud","root":{"box":{"style":{"size":["100%","100%"]},"children":[
                        {"box":{"style":{"position":"absolute","left":64,"top":64,"size":[640,360],"background":[1,0,0,1]}}}
                    ]}}}"#[..],
                    0,
                ))
            })
            .transpose()?;
        Ok(Self {
            link: MatchLink::local(
                LocalAuthority {
                    world: World::new(&moves, 1),
                    replicator: Replicator,
                },
                World::new(&moves, 1),
                0,
                SEATS,
                rules::session_config(),
                rules::bounds(),
                netsim,
            ),
            actions,
            aim: Vec2::ZERO,
            #[cfg(all(feature = "agent", debug_assertions))]
            moves,
            #[cfg(all(feature = "agent", debug_assertions))]
            agent_move: None,
            presenter: Arena::default(),
            overlay,
            overlay_pushed: false,
            quit_after: quit_after_frames(),
            presenting: false,
            presented: 0,
            #[cfg(test)]
            probe: Probe::new(cx)?,
        })
    }
}

impl Game for Practice {
    #[cfg(all(feature = "agent", debug_assertions))]
    fn agent_state(&self) -> serde_json::Value {
        let at = self.link.view().local.map(|unit| unit.curr.position());
        serde_json::json!({"position": at.map(|at| [at.x, at.y])})
    }
    #[cfg(all(feature = "agent", debug_assertions))]
    fn agent_goals(&self) -> Vec<(String, bool)> {
        let at = self.link.view().local.map(|unit| unit.curr.position());
        vec![
            ("join the match".into(), at.is_some()),
            (
                "walk 3 m from the middle".into(),
                at.is_some_and(|at| at.x.hypot(at.y) > 3.0),
            ),
        ]
    }
    #[cfg(all(feature = "agent", debug_assertions))]
    fn agent_actions(&self) -> Vec<String> {
        ["north", "south", "east", "west", "stop"]
            .map(String::from)
            .to_vec()
    }
    #[cfg(all(feature = "agent", debug_assertions))]
    fn agent_act(&mut self, action: &str) -> Result<(), String> {
        self.agent_move = Some(match action {
            "north" => Vec2::NEG_Y,
            "south" => Vec2::Y,
            "east" => Vec2::X,
            "west" => Vec2::NEG_X,
            _ => Vec2::ZERO,
        });
        Ok(())
    }
    #[cfg(all(feature = "agent", debug_assertions))]
    fn agent_reload(&mut self) -> Result<String, String> {
        (self.moves.reload)()
    }
    fn simulate(&mut self, cx: &mut SimCx<'_>) {
        #[cfg(all(feature = "agent", debug_assertions))]
        if let Some(axis) = self.agent_move {
            cx.input
                .set_action(self.actions.movement, axis != Vec2::ZERO, axis);
        }
        let origin = self.link.view().local.map_or(Vec2::ZERO, |unit| {
            let pos = unit.curr.position();
            Vec2::new(pos.x, pos.y)
        });
        self.link.simulate(cx, &mut |input| {
            let sample = self.actions.sample(input, self.aim, origin);
            self.aim =
                Vec2::new(f32::from(sample.held.aim_x), f32::from(sample.held.aim_z)) / SCALE;
            sample
        });
    }

    fn present(&mut self, cx: &mut PresentCx<'_>) {
        self.link.present(&mut self.presenter, cx);
    }

    fn ui(&mut self, cx: &mut UiCx<'_>) {
        #[cfg(test)]
        self.probe.update(cx, self.actions.ability);
        if let Some(overlay) = self.overlay
            && !self.overlay_pushed
        {
            cx.ui.push(overlay);
            self.overlay_pushed = true;
        }
        if self.presenting
            && cx.render.pipelines_warm()
            && let Some(left) = &mut self.quit_after
        {
            if *left == 0 && !cx.shell.quit {
                eprintln!("amper:practice-quit frames={}", self.presented);
                cx.shell.quit = true;
            }
            *left = left.saturating_sub(1);
            self.presented += 1;
        }
    }

    fn shell_event(&mut self, event: &ShellEvent, _: &mut ShellCx<'_>) {
        if let ShellEvent::Surface(status) = event {
            self.presenting = *status == SurfaceStatus::Presenting;
        }
    }
}

#[derive(Default)]
struct Arena {
    pulse: [f32; SEATS],
}

impl Presenter<World, Replicator, BOTS, 0> for Arena {
    fn present(
        &mut self,
        view: &MatchView<'_, World, Replicator, BOTS, 0>,
        cx: &mut PresentCx<'_>,
    ) {
        let [width, height] = cx.size.map(|value| value.max(1));
        let aspect = width as f32 / height as f32;
        let half_height = 7.0f32.max(7.0 / aspect);
        let half_width = half_height * aspect;
        let eye = Vec3::new(0.0, 16.0, 11.0);
        let camera = rh::view::look_at_mat4(eye, Vec3::ZERO, Vec3::Y);
        let projection = rh::proj::directx::orthographic(
            -half_width,
            half_width,
            -half_height,
            half_height,
            0.1,
            42.0,
        );
        cx.camera.set_matrices(camera, projection);
        submit(
            cx,
            mesh::ARENA,
            Vec3::ZERO,
            Vec3::splat(13.2),
            Look::default(),
        );

        for pulse in &mut self.pulse {
            *pulse = (*pulse - cx.time.dt * 3.5).max(0.0);
        }
        for event in view
            .predicted
            .iter()
            .chain(view.events)
            .filter(|event| event.source != DueSource::Receipt)
        {
            self.pulse[usize::from(event.event.seat)] = if event.event.press & ABILITY != 0 {
                1.0
            } else {
                0.55
            };
        }
        let colors = [
            [0.14, 0.92, 0.78],
            [0.98, 0.30, 0.29],
            [0.98, 0.56, 0.19],
            [0.69, 0.38, 0.98],
        ];
        for bot in view.remote.units.iter().flatten() {
            if let Some(motion) = bot.motion {
                use amper_net::frame::Entity;
                let seat = bot.entity.net_id() as usize - 1;
                draw_actor(cx, ground(motion.position), colors[seat], self.pulse[seat]);
            }
        }
        if let Some(unit) = &view.local {
            let pos = unit.prev.position() * (1.0 - unit.frac) + unit.curr.position() * unit.frac;
            let position =
                ground(pos) + Vec3::new(unit.render_offset[0], 0.0, unit.render_offset[1]);
            draw_actor(cx, position, colors[0], self.pulse[0]);
            let aim = Vec3::new(
                f32::from(unit.curr.aim_x) / SCALE,
                0.0,
                f32::from(unit.curr.aim_z) / SCALE,
            );
            let facing = (aim - position).normalize_or_zero();
            if facing != Vec3::ZERO {
                for distance in [0.64, 0.85, 1.06] {
                    submit(
                        cx,
                        mesh::MARKER,
                        position + facing * distance + Vec3::Y * 0.015,
                        Vec3::splat(0.076),
                        Look {
                            color: colors[0],
                            ..Look::default()
                        },
                    );
                }
            }
        }
    }
}

fn ground(v: amper_core::Vec2) -> Vec3 {
    Vec3::new(v.x, 0.0, v.y)
}

fn draw_actor(cx: &mut PresentCx<'_>, position: Vec3, color: [f32; 3], flash: f32) {
    submit(
        cx,
        mesh::CAPSULE,
        position,
        Vec3::ONE,
        Look {
            color,
            flash,
            ..Look::default()
        },
    );
}

fn submit(cx: &mut PresentCx<'_>, model: ModelId, position: Vec3, scale: Vec3, look: Look) {
    cx.scene.mesh(
        model,
        Affine3A::from_scale_rotation_translation(scale, Quat::IDENTITY, position),
        &look,
    );
}
