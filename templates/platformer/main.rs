mod layout;
use amper_2d::tilemap::TileMap;
use amper_physics::dim2::{World, rapier::prelude::*};
use eframe::egui::{self, Color32, Key, Rect, pos2, vec2};

const FINISH: u32 = 4;

struct Game {
    images: Option<[(&'static str, egui::ColorImage); 4]>,
    art: Option<[egui::TextureHandle; 4]>,
    pickup: [f32; 2],
    hazard: [f32; 2],
    collected: bool,
    celebration: u8,
    result: Option<(&'static str, u32)>,
    grace: u8,
    buffer: u8,
    ticks: u32,
    left: bool,
    spawn: [f32; 2],
    world: World,
    player: RigidBodyHandle,
    map: TileMap,
    flags: Vec<[f32; 2]>,
    elapsed: f32,
    pending_jump: bool,
}

fn decode(bytes: &[u8]) -> Result<egui::ColorImage, String> {
    let mut decoder = png::Decoder::new(std::io::Cursor::new(bytes));
    decoder.set_transformations(png::Transformations::normalize_to_color8());
    let mut reader = decoder.read_info().map_err(|e| e.to_string())?;
    // Stay within the portable texture limit, including headless egui.
    if reader.info().width.max(reader.info().height) > 2048 {
        return Err("maximum texture size is 2048 × 2048".into());
    }
    let size = reader.output_buffer_size().ok_or("image too large")?;
    let mut data = vec![0; size];
    let info = reader.next_frame(&mut data).map_err(|e| e.to_string())?;
    reader.finish().map_err(|e| e.to_string())?;
    let dims = [info.width as usize, info.height as usize];
    let pixels = &data[..info.buffer_size()];
    use png::ColorType::*;
    Ok(match info.color_type {
        Rgba => egui::ColorImage::from_rgba_unmultiplied(dims, pixels),
        Rgb => egui::ColorImage::from_rgb(dims, pixels),
        Grayscale => egui::ColorImage::from_gray(dims, pixels),
        GrayscaleAlpha => egui::ColorImage::new(
            dims,
            pixels
                .as_chunks::<2>()
                .0
                .iter()
                .map(|p| Color32::from_rgba_unmultiplied(p[0], p[0], p[0], p[1]))
                .collect(),
        ),
        Indexed => return Err("unsupported indexed image".into()),
    })
}

impl Game {
    fn new() -> Result<Self, String> {
        Self::with_map(
            serde_json::from_str(include_str!("../tilemap.json"))
                .map_err(|e| format!("tilemap.json: {e}"))?,
        )
    }

    fn with_map(map: TileMap) -> Result<Self, String> {
        let ground = map
            .layers
            .first()
            .ok_or("tilemap.json: add a ground layer")?;
        let mut flags = Vec::new();
        ground.visit([0, 0], [18, 11], |[x, y], id| {
            if id == FINISH && ground.get([x - 1, y]) != Some(FINISH) {
                let end = (x + 1..18)
                    .find(|&next| ground.get([next, y]) != Some(FINISH))
                    .unwrap_or(18);
                flags.push([(x + end) as f32 * 0.5, y as f32]);
            }
        });
        let mut world = World::new();
        world.gravity.y = 24.;
        world
            .attach_tiles(ground, &map.set, [-10, -10], [30, 20], 16.)
            .map_err(|e| format!("tilemap.json: {e:?}"))?;
        let [x, y, _] = layout::position("spawn")?;
        let player = world.bodies.insert(
            RigidBodyBuilder::dynamic()
                .translation(vector![x, -y])
                .lock_rotations(),
        );
        world.attach(player, ColliderBuilder::cuboid(0.35, 0.45).friction(0.));
        let point = |name| -> Result<_, String> {
            let [x, y, _] = layout::position(name)?;
            Ok([x, -y])
        };
        let image = |name, bytes: &[u8]| {
            decode(bytes)
                .map(|pixels| (name, pixels))
                .map_err(|e| format!("assets/{name}.png: invalid PNG: {e}"))
        };
        Ok(Self {
            images: Some([
                image("sky", include_bytes!("../assets/sky.png"))?,
                image("forest", include_bytes!("../assets/forest.png"))?,
                image("tiles", include_bytes!("../assets/tiles.png"))?,
                image("pip", include_bytes!("../assets/pip.png"))?,
            ]),
            art: None,
            pickup: point("pickup")?,
            hazard: point("hazard")?,
            collected: false,
            celebration: 0,
            result: None,
            grace: 0,
            buffer: 0,
            ticks: 0,
            left: false,
            spawn: [x, -y],
            world,
            player,
            map,
            flags,
            elapsed: 0.,
            pending_jump: false,
        })
    }
    fn tick(&mut self, x: f32, jump: bool) {
        self.ticks = self.ticks.wrapping_add(1);
        if self.celebration > 0 {
            self.celebration -= 1;
            if self.celebration == 0 {
                let player = &mut self.world.bodies[self.player];
                player.set_translation(vector![self.spawn[0], self.spawn[1]], true);
                player.set_linvel(vector![0., 0.], true);
                self.result = None;
                self.collected = false;
                self.grace = 0;
            }
            return;
        }
        if x != 0. {
            self.left = x < 0.;
        }
        let center = self.world.bodies[self.player].translation();
        let grounded = self
            .world
            .raycast(
                &Ray::new(point![center.x, center.y], vector![0., 1.]),
                0.51,
                QueryFilter::only_fixed(),
            )
            .is_some();
        self.grace = if grounded {
            5
        } else {
            self.grace.saturating_sub(1)
        };
        self.buffer = if jump {
            6
        } else {
            self.buffer.saturating_sub(1)
        };
        let launch = self.grace > 0 && self.buffer > 0;
        if launch {
            self.grace = 0;
            self.buffer = 0;
        }
        let body = &mut self.world.bodies[self.player];
        let y = body.linvel().y;
        body.set_linvel(vector![x * 5., if launch { -10. } else { y }], true);
        let p = body.translation();
        let dx = p.x - self.pickup[0];
        let dy = p.y - self.pickup[1];
        self.collected |= dx * dx + dy * dy < 0.78 * 0.78;
        let hit = (p.x - self.hazard[0]).abs() < 0.61 && (p.y - self.hazard[1]).abs() < 0.69;
        let cell = self.map.set.grid.pick([p.x, p.y + 0.95]);
        if self.collected
            && grounded
            && !launch
            && self.map.layers[0].get(cell) == Some(FINISH)
            && (p.y + 0.95 - cell[1] as f32).abs() < 0.07
        {
            self.result = Some(("DELIVERED!", self.ticks));
            self.celebration = 90;
            body.set_linvel(vector![0., 0.], true);
            return;
        }
        if hit || p.y > 12. || !(0.0..=17.5).contains(&p.x) {
            self.result = Some(("Try again", self.ticks));
            self.collected = false;
            body.set_translation(vector![self.spawn[0], self.spawn[1]], true);
            body.set_linvel(vector![0., 0.], true);
        }
        self.world.step(&mut Vec::new());
    }
    #[allow(clippy::disallowed_methods, reason = "presentation only")]
    fn draw(&mut self, ctx: &egui::Context) {
        let [sky, forest, tiles, pip] = self.art.get_or_insert_with(|| {
            self.images
                .take()
                .expect("first upload")
                .map(|(name, image)| ctx.load_texture(name, image, egui::TextureOptions::NEAREST))
        });
        egui::CentralPanel::default()
            .frame(egui::Frame::NONE.fill(Color32::from_rgb(18, 32, 62)))
            .show(ctx, |ui| {
                let scale = (ui.available_width() / 18.).min(ui.available_height() / 11.);
                let view = Rect::from_center_size(ui.max_rect().center(), vec2(18., 11.) * scale);
                let draw = ui.painter_at(view);
                let body = &self.world.bodies[self.player];
                let p = body.translation();
                let image =
                    |tex: &egui::TextureHandle, x, y, w, h, frame: f32, count: f32, flip| {
                        let u = frame / count;
                        let v = (frame + 1.) / count;
                        let uv = Rect {
                            min: pos2(if flip { v } else { u }, 0.),
                            max: pos2(if flip { u } else { v }, 1.),
                        };
                        let rect = Rect::from_center_size(
                            view.min + vec2(x + 0.5, y + 0.5) * scale,
                            vec2(w, h) * scale,
                        );
                        draw.image(tex.id(), rect, uv, Color32::WHITE);
                    };
                image(sky, 11.5 - p.x * 0.1, 5., 24., 11., 0., 1., false);
                image(forest, 11.5 - p.x * 0.32, 5., 24., 11., 0., 1., false);
                let pit = view.left_bottom() + vec2(10., -1.25) * scale;
                draw.rect_filled(
                    Rect::from_min_size(pit, vec2(4., 1.25) * scale),
                    0.,
                    Color32::from_rgb(28, 57, 87),
                );
                for &[x, y] in &self.flags {
                    let flag = view.min + vec2(x, y - 1.9) * scale;
                    draw.rect_filled(
                        Rect::from_min_size(flag, vec2(0.08, 1.9) * scale),
                        0.,
                        Color32::from_rgb(18, 32, 62),
                    );
                    draw.rect_filled(
                        Rect::from_min_size(flag, vec2(0.9, 0.58) * scale),
                        1.,
                        if self.collected {
                            Color32::LIGHT_GREEN
                        } else {
                            Color32::GOLD
                        },
                    );
                }
                self.map.layers[0].visit([0, 0], [18, 11], |cell, id| {
                    let [x, y] = self.map.set.grid.center(cell);
                    image(tiles, x, y, 1.01, 1.01, id as f32, 7., false);
                });
                if !self.collected {
                    image(
                        tiles,
                        self.pickup[0],
                        self.pickup[1] + 0.09 * (self.ticks as f32 * 0.07).sin(),
                        1.,
                        1.,
                        5.,
                        7.,
                        false,
                    );
                }
                image(tiles, self.hazard[0], self.hazard[1], 1., 1., 6., 7., false);
                let v = body.linvel();
                let frame = if v.y < -0.3 {
                    4
                } else if v.y > 0.3 {
                    5
                } else if v.x.abs() > 0.1 {
                    2 + self.ticks / 7 % 2
                } else {
                    u32::from(self.ticks % 120 < 7)
                };
                image(
                    pip,
                    p.x,
                    p.y - 0.11,
                    1.24,
                    1.24,
                    frame as f32,
                    6.,
                    self.left,
                );
                let message = match self.result {
                    Some((text, time)) if self.ticks.wrapping_sub(time) < 100 => text,
                    _ if self.collected => "Diamond secured    Reach the gold ledge",
                    _ => "A / D   Move      Space   Jump      Collect the diamond",
                };
                let bar = Rect::from_center_size(
                    view.center_top() + vec2(0., scale * 0.62),
                    vec2(10., 0.83) * scale,
                );
                draw.rect_filled(bar, 6., Color32::from_rgb(18, 32, 62));
                draw.text(
                    bar.center(),
                    egui::Align2::CENTER_CENTER,
                    message,
                    egui::FontId::proportional(scale * 0.34),
                    Color32::from_rgb(255, 221, 119),
                );
            });
    }
}
impl eframe::App for Game {
    #[allow(clippy::disallowed_methods, reason = "frame pacing only")]
    fn update(&mut self, ctx: &egui::Context, _: &mut eframe::Frame) {
        let (dt, x, jump) = ctx.input(|i| {
            (
                i.stable_dt,
                i.key_down(Key::D) as i32 - i.key_down(Key::A) as i32,
                i.key_pressed(Key::Space),
            )
        });
        self.elapsed += dt.min(0.1);
        self.pending_jump |= jump;
        while self.elapsed >= 1. / 60. {
            self.tick(x as f32, self.pending_jump);
            self.pending_jump = false;
            self.elapsed -= 1. / 60.;
        }
        self.draw(ctx);
        ctx.request_repaint();
    }
}
#[cfg(target_arch = "wasm32")]
fn main() {
    use web_sys::wasm_bindgen::JsCast;
    wasm_bindgen_futures::spawn_local(async {
        let game = match Game::new() {
            Ok(game) => game,
            Err(message) => {
                if let Some(body) = web_sys::window()
                    .and_then(|w| w.document())
                    .and_then(|d| d.body())
                {
                    body.set_text_content(Some(&message));
                }
                return;
            }
        };
        let canvas = web_sys::window()
            .unwrap()
            .document()
            .unwrap()
            .get_element_by_id("amper")
            .unwrap()
            .dyn_into()
            .unwrap();
        eframe::WebRunner::new()
            .start(canvas, Default::default(), Box::new(|_| Ok(Box::new(game))))
            .await
            .expect("Start platformer");
    });
}

#[cfg(not(target_arch = "wasm32"))]
fn main() -> Result<(), Box<dyn std::error::Error>> {
    let mut game = Game::new()?;
    if std::env::args().any(|s| s == "--headless") {
        game.tick(1., false);
        let frame = egui::Context::default().run(Default::default(), |ctx| game.draw(ctx));
        assert!(!frame.shapes.is_empty());
        println!("First frame");
        return Ok(());
    }
    let project: serde_json::Value =
        serde_json::from_str(include_str!("../project.json")).expect("Invalid project settings");
    let settings = &project["editor_settings"];
    let display = &settings["display"];
    let mut viewport = egui::ViewportBuilder::default();
    if let (Some(width), Some(height)) = (display["width"].as_str(), display["height"].as_str()) {
        viewport = viewport.with_inner_size([
            width.parse().unwrap_or(1280.0_f32),
            height.parse().unwrap_or(720.0_f32),
        ]);
    }
    viewport = match display["mode"].as_str() {
        Some("fullscreen") => viewport.with_fullscreen(true),
        Some("borderless") => viewport.with_decorations(false),
        _ => viewport,
    };
    eframe::run_native(
        TITLE,
        eframe::NativeOptions {
            viewport,
            vsync: settings["rendering"]["vsync"] != "off",
            multisampling: match settings["rendering"]["quality"].as_str().unwrap_or(TIER) {
                "low" => 0,
                "high" => 4,
                _ => 2,
            },
            ..Default::default()
        },
        Box::new(|_| Ok(Box::new(game))),
    )?;
    Ok(())
}

#[test]
fn delivery_requires_the_diamond_and_differs_from_a_hit() {
    let mut game = Game::new().unwrap();
    let place = |game: &mut Game, x, y| {
        game.world.bodies[game.player].set_translation(vector![x, y], true);
        game.tick(0., false);
    };
    place(&mut game, 16., 5.);
    assert!(game.result.is_none());
    place(&mut game, 11., -layout::position("pickup").unwrap()[1]);
    assert!(game.collected);
    place(&mut game, 16., 4.);
    assert!(game.result.is_none());
    place(&mut game, 16., 5.05);
    assert_eq!(game.celebration, 90);
    assert!(game.result.unwrap().0.starts_with("DELIVERED"));
    for _ in 0..90 {
        game.tick(0., false);
    }
    assert!(!game.collected);
    place(&mut game, 8., 7.);
    assert_eq!(game.result.unwrap().0, "Try again");
}

#[test]
fn delivery_follows_the_edited_ground() {
    for (finish, x, y, wins) in [
        (true, 2., 8.05, true),
        (true, 16., 5.05, false),
        (false, 16., 5.05, false),
    ] {
        let mut map = Game::new().unwrap().map;
        for column in 14..=17 {
            map.layers[0].set([column, 6], Some(0));
        }
        if finish {
            map.layers[0].set([2, 9], Some(4));
        }
        let mut game = Game::with_map(map).unwrap();
        assert_eq!(game.flags, if finish { vec![[2.5, 9.]] } else { vec![] });
        game.tick(0., false);
        game.collected = true;
        game.world.bodies[game.player].set_translation(vector![x, y], true);
        game.tick(0., false);
        assert_eq!(game.celebration > 0, wins);
    }
}
