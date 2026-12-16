#[cfg(not(target_arch = "wasm32"))]
use amper_client::headless::{Gpu, Headless, HeadlessConfig};
use amper_client::{
    DataPath, Error,
    anim::{ParamId, RigConfig, RigId},
    app::{self, AppConfig, Game, InitCx, PresentCx, SimCx, UiCx},
    audio::Emit,
    glam::{Affine3A, Quat, Vec3, camera::rh},
    input::ActionId,
    render::{Lighting, Lod, MaterialModule, MaterialPass, MaterialPhase},
    render::{Look, ModelId, primitives},
};
use serde::Deserialize;
use std::collections::BTreeMap;

#[derive(Deserialize)]
struct Node {
    transform: Transform,
}
#[derive(Deserialize)]
struct Transform {
    translation: [f32; 3],
    scale: [f32; 3],
    rotation: [f32; 4],
}
struct Arena {
    nodes: BTreeMap<String, Node>,
    movement: ActionId,
    collected: usize,
    pickup: Option<(Vec3, f32)>,
    rig: Option<(RigId, ParamId)>,
    jump: ActionId,
    fast: ActionId,
    air: f32,
    pace: f32,
    cycle: f32,
    facing: f32,
    step: f32,
    token: [f32; 3],
    status: Option<amper_client::ui::SlotId>,
    trees: Vec<Vec3>,
    cue: Option<&'static str>,
}
fn init(cx: &mut InitCx<'_>) -> Result<Arena, Error> {
    let project: serde_json::Value = serde_json::from_str(include_str!("../project.json"))?;
    let settings = &project["editor_settings"];
    let quality = settings["rendering"]["quality"].as_str().unwrap_or(TIER);
    use amper_client::shell::{PresentMode, WindowMode};
    let display = &mut cx.settings.display;
    let window = &settings["display"];
    display.window_mode = match window["mode"].as_str() {
        Some("windowed") => WindowMode::Windowed,
        Some("fullscreen") => WindowMode::Exclusive,
        Some("borderless") => WindowMode::Borderless,
        _ => display.window_mode,
    };
    display.present_mode = match settings["rendering"]["vsync"].as_str() {
        Some("on") => PresentMode::AutoVsync,
        Some("off") => PresentMode::AutoNoVsync,
        _ => display.present_mode,
    };
    for key in ["width", "height"] {
        if let Some(value) = window[key].as_str() {
            let size = display.resolution.get_or_insert_with(Default::default);
            if key == "width" {
                size.width = value.parse()?;
            } else {
                size.height = value.parse()?;
            }
        }
    }
    let mut actions: serde_json::Value = serde_json::from_str(include_str!("actions.json"))?;
    let map = &mut actions["contexts"]["practice"]["actions"];
    if let Some(inputs) = settings["input"].as_object() {
        if !inputs.is_empty() {
            // Keep movement and the two built-in gameplay buttons when adding project actions.
            map.as_object_mut()
                .expect("Action table")
                .retain(|name, action| {
                    action["kind"] == "axis2" || matches!(name.as_str(), "dodge" | "ability")
                });
        }
        for (name, controls) in inputs {
            if map[name]["kind"] == "axis2" {
                continue;
            }
            let Some(controls) = controls.as_str() else {
                continue;
            };
            let bindings = controls
                .split(',')
                .map(|item| {
                    let control = item.trim();
                    let (device, control) = control
                        .strip_prefix("Gamepad")
                        .map_or(("keyboard_mouse", control), |button| ("gamepad", button));
                    serde_json::json!({"device":device,"control":control})
                })
                .collect::<Vec<_>>();
            map[name] = serde_json::json!({"kind":"button","bindings":bindings});
        }
    }
    cx.input.load_actions(&DataPath::from_bytes(
        "actions.json",
        serde_json::to_vec(&actions)?,
        0,
    ))?;
    sounds(cx)?;
    for (i, model) in [
        primitives::cuboid(),
        primitives::cylinder(32),
        primitives::cone(10),
        primitives::sphere(20, 12),
    ]
    .into_iter()
    .enumerate()
    {
        let id = ModelId(i as u32 + 1);
        cx.render.register_model(id, model);
        cx.render.set_material_module(
            id,
            if quality == "high" {
                primitives::lit_material_shadowed([1.; 3])
            } else if quality == "low" {
                primitives::unlit_material([1.; 3])
            } else {
                primitives::lit_material([1.; 3])
            },
        );
    }
    cx.render.set_lighting(&Lighting {
        sun_direction: Vec3::new(0.5, -1., -0.35).normalize(),
        sun_color: [1., 0.9, 0.74],
        sun_intensity: 0.78,
        ambient: [0.38, 0.46, 0.56],
    });
    cx.render.set_clear_color(if FOLLOW {
        [0.46, 0.82, 0.96, 1.]
    } else {
        [0.018, 0.055, 0.116, 1.]
    });
    let rig = if FOLLOW {
        let model =
            amper_client::assets::import(PIP, None, |_| Err("Expected embedded glTF".into()))?;
        let graph = cx.anim.load_graph(
            &DataPath::from_bytes("motion.json", GRAPH, 0),
            &Default::default(),
        )?;
        cx.register_skinned_model(ModelId(5), model)?;
        cx.anim.validate_graph(ModelId(5), graph)?;
        cx.render.set_material_module(
            ModelId(5),
            MaterialModule {
                label: "Pip".into(),
                textures: vec![],
                passes: vec![MaterialPass::new(
                    MaterialPhase::Opaque,
                    "mesh_vertex",
                    Some("plumage"),
                )],
                source: r#"
@fragment fn plumage(v: Fragment) -> @location(0) vec4f {
    let colors = array(vec3f(.018,.045,.11),vec3f(.004,.32,.39),vec3f(1,.88,.65),
        vec3f(1,.32,.025),vec3f(1,.69,.06),vec3f(.003,.009,.023));
    let n = normalize(v.normal);
    let light = .56 + .56*max(dot(n, normalize(vec3f(-.5,1,.45))),0.);
    let swatch = min(u32(v.uv.x),5u);
    var color = colors[swatch]*light;
    if swatch == 5u {
        let gloss = pow(max(dot(n,normalize(vec3f(-.25,.45,1.))),0.),42.);
        color += vec3f(.62,.87,1.)*gloss;
    }
    if swatch == 4u {
        // Soft diffuse fabric with narrow woven bands.
        color = colors[4]*(.80+.17*n.y+.025*cos(n.y*58.));
    }
    if swatch == 1u {
        color *= .72+.28*smoothstep(-.6,.4,n.y);
    }
    return vec4f(color,1.);
}"#
                .into(),
            },
        );
        Some((
            cx.anim.add_rig(ModelId(5), graph, &RigConfig::default()),
            cx.anim.param(graph, "pace"),
        ))
    } else {
        None
    };
    let nodes: BTreeMap<String, Node> =
        serde_json::from_slice(include_bytes!("../scenes/main.json"))?;
    let trees = nodes
        .iter()
        .filter(|(k, _)| k.starts_with("pine_"))
        .map(|(_, n)| Vec3::from(n.transform.translation))
        .collect();
    let status = if FOLLOW || !TOKENS.is_empty() {
        let slot = cx
            .ui
            .model()
            .declare("status", amper_client::ui::Kind::Text);
        let hint = if FOLLOW {
            "WASD  SPACE JUMP  HOLD LMB RUN"
        } else {
            "WASD OR LEFT STICK"
        };
        let screen = serde_json::json!({"screen":"station","layer":"hud","root":{"box":{
            "style":{"size":["100%","100%"]},"children":[{"box":{
                "style":{"anchor":"top_left","left":28,"top":28,"size":[690,138],"background":[0.01,0.03,0.09,0.92],"padding":16,"gap":8,"radius":16},
                "children":[{"text":{"bind":"status","style":{"font_size":40,"colour":[1.0,0.72,0.16,1.0]}}},
                            {"text":{"text":hint,"style":{"font_size":32,"colour":[0.9,1.0,1.0,1.0]}}}]
            }}]
        }}});
        let id = cx.ui.load_screen(&DataPath::from_bytes(
            "station.screen.json",
            serde_json::to_vec(&screen)?,
            0,
        ))?;
        cx.ui.push(id);
        Some(slot)
    } else {
        None
    };
    Ok(Arena {
        nodes,
        trees,
        status,
        movement: cx.input.action("move"),
        collected: 0,
        pickup: None,
        rig,
        jump: cx.input.action("dodge"),
        fast: cx.input.action("ability"),
        air: 0.,
        pace: 0.,
        cycle: 0.,
        facing: 0.,
        step: 0.,
        token: if TOKENS.is_empty() {
            [0.01, 0.68, 0.87]
        } else {
            let teams: BTreeMap<String, [f32; 3]> = serde_json::from_slice(TOKENS)?;
            teams["mint"]
        },
        cue: None,
    })
}
impl Game for Arena {
    fn simulate(&mut self, cx: &mut SimCx<'_>) {
        let Some(player) = self.nodes.get_mut("player") else {
            return;
        };
        let movement = cx.input.state().axis(self.movement);
        let dt = cx.time.dt;
        self.pickup = self
            .pickup
            .and_then(|(p, t)| (t < 0.65).then_some((p, t + dt)));
        self.air = (self.air - dt).max(0.);
        let previous = self.pace;
        self.pace = if movement.length_squared() < 0.001 {
            0.
        } else if !FOLLOW || cx.input.state().held(self.fast) {
            2.
        } else {
            1.
        };
        let speed = if !FOLLOW {
            5.
        } else if self.pace > 1. {
            3.2
        } else {
            1.4
        };
        let cadence = if self.pace > 1. { 1. / 6. } else { 0.3 };
        if previous != self.pace {
            self.cycle = 0.;
            self.step = 0.;
        }
        if self.pace > 0. {
            self.facing = movement.x.atan2(movement.y);
        }
        if FOLLOW && self.air == 0. && cx.input.state().pressed(self.jump) > 0 {
            self.air = 0.7;
            self.cue = Some("jump");
        }
        let mut p = Vec3::from(player.transform.translation);
        let from = p;
        p += Vec3::new(movement.x, 0., movement.y).clamp_length_max(1.) * dt * speed;
        p = p.clamp(Vec3::splat(-5.6), Vec3::splat(5.6));
        for tree in &self.trees {
            let delta = (p - *tree).with_y(0.);
            if delta.length_squared() < 0.72 * 0.72 {
                p += delta.normalize_or_zero() * (0.72 - delta.length());
            }
        }
        if self.pace > 0. && self.air == 0. {
            let advance = p.distance(from) / speed;
            self.cycle = (self.cycle + advance) % (2. * cadence);
            self.step -= advance;
            if advance > 0. && self.step <= 0. {
                self.step += cadence;
                self.cue = Some("footstep");
            }
        }
        player.transform.translation = p.into();
        if let Some(goal) = self.nodes.get_mut("beacon") {
            let target = Vec3::from(goal.transform.translation);
            if (target - p).with_y(0.).length() < 0.85 {
                self.collected += 1;
                self.pickup = Some((target, 0.));
                self.cue = Some("pickup");
                let [x, z] = [[4., 4.], [-4., 2.], [1., -4.], [-3., -3.]][self.collected % 4];
                goal.transform.translation = [x, target.y, z];
            }
        }
    }
    fn present(&mut self, cx: &mut PresentCx<'_>) {
        if let Some(sound) = self.cue.take().and_then(|name| cx.audio.sound(name)) {
            cx.audio.play_one_shot(sound, Emit::Ui, &Default::default());
        }
        let aspect = cx.size[0] as f32 / cx.size[1].max(1) as f32;
        let target = self
            .nodes
            .get("player")
            .map_or(Vec3::ZERO, |n| Vec3::from(n.transform.translation));
        let (view, proj) = if FOLLOW {
            (
                rh::view::look_at_mat4(target + Vec3::new(0., 3., 5.), target, Vec3::Y),
                rh::proj::directx::perspective(0.95, aspect, 0.1, 60.),
            )
        } else {
            let h = 7.0_f32.max(7. / aspect);
            (
                rh::view::look_at_mat4(Vec3::Y * 16., Vec3::ZERO, -Vec3::Z),
                rh::proj::directx::orthographic(-h * aspect, h * aspect, -h, h, 0.1, 60.),
            )
        };
        cx.camera.set_matrices(view, proj);
        if let Some((p, age)) = self.pickup {
            for i in 0..8 {
                let angle = std::f32::consts::TAU * i as f32 / 8.;
                let offset = Vec3::new(angle.cos(), 1., angle.sin()) * (age * 2.);
                let size = 0.15 * (1. - age / 0.7);
                cx.scene.mesh(
                    ModelId(4),
                    Affine3A::from_scale_rotation_translation(
                        Vec3::splat(size),
                        Quat::IDENTITY,
                        p + offset,
                    ),
                    &Look {
                        color: [1., 0.65, 0.08],
                        ..Default::default()
                    },
                );
            }
        }
        for (name, node) in &self.nodes {
            let t = &node.transform;
            let base = Vec3::from(t.translation);
            let rotation = Quat::from_array(t.rotation);
            let mut part = |id, offset: [f32; 3], scale: [f32; 3], color| {
                cx.scene.mesh(
                    ModelId(id),
                    Affine3A::from_scale_rotation_translation(
                        scale.into(),
                        rotation,
                        base + rotation * Vec3::from(offset),
                    ),
                    &Look {
                        color,
                        ..Default::default()
                    },
                );
            };
            let ink = [0.023, 0.065, 0.14];
            let cream = [1., 0.91, 0.66];
            let gold = [1., 0.49, 0.025];
            let teal = [0.01, 0.54, 0.51];
            let shadow = [0.045, 0.22, 0.26];
            match name.split('_').next().unwrap() {
                "player" => {
                    let shade = 1. - self.air * (0.7 - self.air) * 2.;
                    part(
                        2,
                        [0., -0.49, 0.],
                        [0.95 * shade, 0.01, 0.72 * shade],
                        shadow,
                    );
                    if let Some((id, param)) = self.rig {
                        let mut rig = cx.anim.rig(id);
                        rig.set_param(param, if self.air > 0. { 3. } else { self.pace });
                        if self.air > 0. {
                            rig.set_time(0.7 - self.air);
                        } else if self.pace > 0. {
                            rig.set_time(self.cycle);
                        }
                        let height = 8. * self.air * (0.7 - self.air);
                        rig.set_root(Affine3A::from_rotation_translation(
                            Quat::from_rotation_y(self.facing),
                            base + Vec3::Y * (height - 0.5),
                        ));
                        cx.scene
                            .skinned(ModelId(5), Lod::Lod0, id, &Look::default());
                    } else {
                        part(2, [0., -0.44, 0.], [1., 0.12, 1.], ink);
                        part(2, [0., -0.32, 0.], [0.88, 0.09, 0.88], cream);
                        part(4, [0., -0.24, 0.], [0.77, 0.6, 0.77], self.token);
                        for x in [-0.12, 0.12] {
                            part(2, [x, 0.29, -0.035], [0.1, 0.08, 0.19], ink);
                        }
                    }
                }
                "beacon" => {
                    part(2, [0., -0.57, 0.], [1.1, 0.025, 1.1], ink);
                    part(2, [0., -0.54, 0.], [0.94, 0.025, 0.94], gold);
                    part(2, [0., -0.51, 0.], [0.79, 0.025, 0.79], ink);
                    let bob = 0.08 * (cx.time.now as f32 * 3.).sin();
                    part(
                        2,
                        [0., bob - 0.23, 0.],
                        [0.57, 0.25, 0.57],
                        [1., 0.22, 0.01],
                    );
                    part(3, [0., bob, 0.], [0.69, 0.48, 0.69], gold);
                    part(4, [0., bob + 0.32, 0.], [0.21, 0.2, 0.21], cream);
                }
                "pine" => {
                    part(2, [0., 0., 0.], [1.47, 0.015, 1.47], shadow);
                    // Keep a stump and the full footprint visible when lowering the canopy.
                    let offset = base - target;
                    if FOLLOW && offset.x.abs() < 1.12 && (0.0..3.8).contains(&offset.z) {
                        part(2, [0., 0., 0.], [0.62, 0.2, 0.62], ink);
                        part(2, [0., 0.2, 0.], [0.52, 0.02, 0.52], cream);
                        continue;
                    }
                    part(2, [0., 0., 0.], [0.29, 0.62, 0.29], ink);
                    part(3, [0., 0.33, 0.], [1.32, 1.25, 1.32], [0.016, 0.24, 0.28]);
                    part(3, [0., 0.85, 0.], [1.05, 1., 1.05], teal);
                    part(3, [0., 1.32, 0.], [0.68, 0.78, 0.68], cream);
                }
                "wall" | "rail" => {
                    part(1, [0., -0.22, 0.], t.scale, ink);
                    part(1, [0., 0.26, 0.], [t.scale[0], 0.08, t.scale[2]], cream);
                    part(2, [0., 0.34, 0.], [0.15, 0.04, 0.15], gold);
                }
                "cloud" => part(4, [0.; 3], t.scale, cream),
                "isle" => part(3, [0.; 3], t.scale, [0.23, 0.59, 0.68]),
                kind => part(
                    1,
                    [0., -t.scale[1] * 0.5, 0.],
                    t.scale,
                    match kind {
                        "tile0" => [0.1, 0.49, 0.47],
                        "tile1" => [0.12, 0.54, 0.49],
                        _ => ink,
                    },
                ),
            }
        }
    }
    fn ui(&mut self, cx: &mut UiCx<'_>) {
        if let (Some(slot), Some(player), Some(goal)) = (
            self.status,
            self.nodes.get("player"),
            self.nodes.get("beacon"),
        ) {
            let delta =
                Vec3::from(goal.transform.translation) - Vec3::from(player.transform.translation);
            let horizontal = if delta.x > 0.55 {
                " RIGHT"
            } else if delta.x < -0.55 {
                " LEFT"
            } else {
                ""
            };
            let vertical = if delta.z > 0.55 {
                " DOWN"
            } else if delta.z < -0.55 {
                " UP"
            } else {
                ""
            };
            let text = format!(
                "BEACONS {}  /  GO{}{}",
                self.collected, vertical, horizontal
            );
            let title = if self.pickup.is_some() && self.collected.is_multiple_of(4) {
                "ROUTE COMPLETE"
            } else {
                &text
            };
            cx.ui.model().set_text(slot, title);
        }
    }
}
fn main() -> Result<(), Error> {
    let config = AppConfig {
        title: TITLE,
        settings_key: SETTINGS_KEY,
        ..Default::default()
    };
    #[cfg(not(target_arch = "wasm32"))]
    if let Some(path) = std::env::args().skip_while(|s| s != "--screenshot").nth(1) {
        let mut host = Headless::new(
            HeadlessConfig {
                app: config,
                gpu: Gpu::Any,
                size: [960, 540],
                ..Default::default()
            },
            init,
        )?;
        host.step(6);
        return host.try_screenshot()?.save_png(path);
    }
    #[cfg(not(target_arch = "wasm32"))]
    if std::env::args().any(|a| a == "--headless") {
        let mut host = Headless::new(
            HeadlessConfig {
                app: config,
                gpu: Gpu::None,
                ..Default::default()
            },
            init,
        )?;
        host.step(1);
        println!("First frame");
        return Ok(());
    }
    app::run(config, init);
    Ok(())
}
