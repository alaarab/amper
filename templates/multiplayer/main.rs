mod layout;
mod live;
mod loopback;

use eframe::egui::{self, Color32, Key, Rect, vec2};
use std::sync::{Arc, Mutex};

#[derive(Default)]
struct Race {
    moves: [[i8; 2]; 2],
    players: Option<[[f32; 2]; 2]>,
    end: Option<String>,
    quit: bool,
}
type Link = Arc<Mutex<Race>>;

fn start(goal: [f32; 2]) -> Link {
    let link = Link::default();
    let worker = link.clone();
    std::thread::spawn(move || {
        run_worker(&worker, || loopback::play(false, &worker, goal));
    });
    link
}

fn run_worker(
    link: &Link,
    play: impl FnOnce() -> Result<(), amper_client::Error> + std::panic::UnwindSafe,
) {
    let message = match std::panic::catch_unwind(play) {
        Ok(Ok(())) => return,
        Ok(Err(error)) => error.to_string(),
        Err(_) => "match worker panicked".into(),
    };
    link.lock().unwrap_or_else(|e| e.into_inner()).end =
        Some(format!("Match error: {message}. Enter to retry"));
}

#[test]
fn worker_failure_replaces_joining_message() {
    let link = Link::default();
    run_worker(&link, || Err("missing font".into()));
    assert!(
        link.lock()
            .unwrap()
            .end
            .as_ref()
            .unwrap()
            .contains("missing font")
    );
    run_worker(&link, || panic!("timeout"));
    assert!(
        link.lock()
            .unwrap()
            .end
            .as_ref()
            .unwrap()
            .contains("panicked")
    );
}

use loopback::rules::cell;

#[test]
fn court_cells_clamp_and_round_ties_up() {
    assert_eq!(cell(-10., 9.2), [-8., 8.]);
    assert_eq!(cell(-3.5, 0.5), [-3., 1.]);
    assert_eq!(cell(-3.51, 0.49), [-4., 0.]);
}

struct Court {
    link: Link,
    palette: std::collections::BTreeMap<String, [u8; 3]>,
    goal: [f32; 2],
}
impl Drop for Court {
    fn drop(&mut self) {
        self.link.lock().unwrap_or_else(|e| e.into_inner()).quit = true;
    }
}
impl eframe::App for Court {
    fn update(&mut self, ctx: &egui::Context, _: &mut eframe::Frame) {
        self.draw(ctx);
    }
}

impl Court {
    #[allow(
        clippy::disallowed_methods,
        reason = "court drawing is presentation only"
    )]
    fn draw(&mut self, ctx: &egui::Context) {
        if ctx.input(|i| i.key_pressed(Key::Enter))
            && self
                .link
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .end
                .is_some()
        {
            self.link = start(self.goal);
        }
        let mut race = self.link.lock().unwrap_or_else(|e| e.into_inner());
        race.moves = ctx.input(|i| {
            let axis = |a, b| (i.key_down(a) as i8 - i.key_down(b) as i8) * 127;
            [
                [axis(Key::D, Key::A), axis(Key::S, Key::W)],
                [axis(Key::L, Key::J), axis(Key::K, Key::I)],
            ]
        });
        let color = |name: &str| {
            let [r, g, b] = self.palette[name];
            Color32::from_rgb(r, g, b)
        };
        egui::CentralPanel::default()
            .frame(egui::Frame::NONE.fill(color("water")))
            .show(ctx, |ui| {
                ui.horizontal(|ui| {
                    ui.colored_label(color("rin"), "Rin   WASD");
                    ui.colored_label(
                        Color32::GOLD,
                        race.end.as_deref().unwrap_or(if race.players.is_some() {
                            "Reach the star"
                        } else {
                            "Joining match..."
                        }),
                    );
                    ui.colored_label(color("kai"), "Kai   IJKL");
                });
                let bounds = ui.max_rect();
                let unit = ((bounds.height() - 48.) / 19.)
                    .min(bounds.width() / 19.)
                    .max(1.);
                let center = bounds.center() + vec2(0., 16.);
                let draw = ui.painter();
                for y in -9_i32..=9 {
                    for x in -9_i32..=9 {
                        let tile = if x.abs() == 9 || y.abs() == 9 {
                            "stripe"
                        } else if (x + y) % 2 == 0 {
                            "field"
                        } else {
                            "island"
                        };
                        draw.rect_filled(
                            Rect::from_center_size(
                                center + vec2(x as f32, y as f32) * unit,
                                vec2(unit + 0.5, unit + 0.5),
                            ),
                            0.,
                            color(tile),
                        );
                    }
                }
                let goal = center + vec2(self.goal[0], self.goal[1]) * unit;
                for i in 0..5 {
                    let a = std::f32::consts::TAU * i as f32 / 5.;
                    let dir = vec2(a.sin(), -a.cos());
                    let side = vec2(-dir.y, dir.x) * unit * 0.27;
                    draw.add(egui::Shape::convex_polygon(
                        vec![goal + dir * unit * 0.64, goal + side, goal - side],
                        Color32::GOLD,
                        egui::Stroke::NONE,
                    ));
                }
                if let Some(players) = race.players {
                    for ([x, y], name) in players.into_iter().zip(["rin", "kai"]) {
                        let p = center + vec2(x, y) * unit;
                        draw.circle_filled(p, unit * 0.56, color("water"));
                        draw.circle_filled(p, unit * 0.47, color(name));
                        for s in [-0.14, 0.14] {
                            draw.rect_filled(
                                Rect::from_center_size(
                                    p + vec2(s, 0.) * unit,
                                    vec2(0.12, 0.28) * unit,
                                ),
                                2.,
                                color("water"),
                            );
                        }
                    }
                }
            });
        ctx.request_repaint_after(std::time::Duration::from_millis(match TIER {
            "low" => 33,
            "high" => 8,
            _ => 16,
        }));
    }
}

fn main() -> Result<(), amper_client::Error> {
    let [x, _, z] = layout::position("finish")?;
    let goal = cell(x, z);
    let palette: std::collections::BTreeMap<String, [u8; 3]> =
        serde_json::from_str(include_str!("../assets/court.json"))
            .map_err(|e| format!("assets/court.json: {e}"))?;
    for name in ["water", "rin", "kai", "stripe", "field", "island"] {
        if !palette.contains_key(name) {
            return Err(format!("assets/court.json: missing colour {name}").into());
        }
    }
    let mut court = Court {
        link: Link::default(),
        palette,
        goal,
    };
    if std::env::args().any(|arg| arg == "--headless") {
        loopback::play(true, &court.link, goal)?;
        let frame = egui::Context::default().run(Default::default(), |ctx| court.draw(ctx));
        assert!(!frame.shapes.is_empty());
        return Ok(());
    }
    court.link = start(goal);
    eframe::run_native(
        "Saffron Station",
        Default::default(),
        Box::new(|_| Ok(Box::new(court))),
    )
    .map_err(|e| e.to_string().into())
}
