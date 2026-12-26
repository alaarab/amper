use amper_client::{
    DataPath, Error,
    app::{Game, InitCx, PresentCx, ShellCx, SimCx, UiCx},
    audio::{Bus, Emit, PlayParams, SoundId},
    glam::{Affine3A, Mat4, Vec3, camera::rh},
    input::ActionId,
    render::{
        Look, MaterialModule, MaterialPass, MaterialPhase, ModelId, PointLight, TargetId,
        TargetView, wgpu::Color,
    },
    shell::ShellEvent,
    ui::{Kind, LayerName, MenuActions, ScreenId, SlotId},
};
use serde_json::json;

const BANK: &[u8] = br#"{"tone":{"files":["tone.ogg"],"bus":"ui","limit":4}}"#;
const TONE: &[u8] = include_bytes!("../../../amper_audio/tests/fixtures/tone.ogg");
const FONT: &[u8] = include_bytes!("../../../../tests/golden/ui-kit/fonts/Inter-Regular.ttf");

const TARGET: TargetId = TargetId(0);
const PREVIEW: &[u8] = br#"{
    "screen": "preview", "layer": "hud",
    "root": {"image": {"id": "lit", "image": "lit",
        "style": {"anchor": "top_right", "right": 24, "top": 24, "size": [128, 128]}}}
}"#;

const SCREEN: &[u8] = br#"{
    "screen": "chat", "layer": "menu", "default_focus": "send",
    "sounds": {"press": {"sound": "tone"}},
    "root": {"box": {"children": [
        {"text_input": {"id": "input", "bind": "chat.input", "on": {"submit": "send", "change": "changed"},
            "style": {"size": [300, 40], "font": "Inter", "font_size": 20, "background": [0.1, 0.1, 0.1, 1]}}},
        {"button": {"id": "send", "on": {"activate": "send"},
            "style": {"size": [120, 44], "background": [0.2, 0.2, 0.2, 1]}}},
        {"slider": {"id": "volume", "bind": "chat.volume", "style": {"size": [120, 44]}}}
    ]}}
}"#;

/// A second menu that Send can open over the first.
const CONFIRM: &[u8] = br#"{
    "screen": "confirm", "layer": "menu", "default_focus": "yes",
    "root": {"box": {"children": [
        {"button": {"id": "yes", "on": {"activate": "yes"},
            "style": {"size": [120, 44], "background": [0.2, 0.3, 0.2, 1]}}}
    ]}}
}"#;

/// A menu, the text context that keeps Enter and Escape while a field is edited, and one game key.
const ACTIONS: &[u8] = br#"{"contexts":{
    "pointer":{"actions":{
        "ui_pointer":{"kind":"button","bindings":[{"device":"keyboard_mouse","control":"MouseLeft"}]}
    }},
    "menu":{"actions":{
        "ui_accept":{"kind":"button","bindings":[{"device":"keyboard_mouse","control":"Enter"}]},
        "ui_back":{"kind":"button","bindings":[{"device":"keyboard_mouse","control":"Escape"}]},
        "ui_tab_next":{"kind":"button","bindings":[{"device":"keyboard_mouse","control":"Tab"}]},
        "ui_tab_prev":{"kind":"button","bindings":[{"device":"keyboard_mouse","control":"Shift+Tab"}]}
    }},
    "text":{"priority":20,"active":false,"actions":{
        "ui_text_accept":{"kind":"button","bindings":[{"device":"keyboard_mouse","control":"Enter"}]},
        "ui_text_back":{"kind":"button","bindings":[{"device":"keyboard_mouse","control":"Escape"}]}
    }},
    "match":{"priority":10,"actions":{
        "cast":{"kind":"button","bindings":[{"device":"keyboard_mouse","control":"KeyQ"},{"device":"keyboard_mouse","control":"F7"}]},
        "forward":{"kind":"button","bindings":[{"device":"keyboard_mouse","control":"KeyW"}]}
    }}
}}"#;

pub struct Check {
    canvas: web_sys::Element,
    frames: u64,
    model: ModelId,
    preview: ScreenId,
    show_preview: bool,
    asset: serde_json::Value,
    tone: SoundId,
    plays: [u32; 2],
    menu: MenuActions,
    cast: ActionId,
    casts: u32,
    cast_held: bool,
    slot: SlotId,
    /// Whether the next Send closes the menu, and the menu while it is closed.
    close_on_send: bool,
    hidden: Option<ScreenId>,
    /// Whether the next Send opens the second menu, that menu, and the times it was answered.
    open_on_send: bool,
    confirm: ScreenId,
    confirmed: u32,
    /// How often the page went away while `data-save-away` was set, saved in `suspended`.
    put_away: u32,
    sent: Vec<String>,
    changes: usize,
    /// Times the page was hidden and shown again.
    visibility: [u32; 2],
    resumed_frame: serde_json::Value,
    game_time: f64,
    record_resumed_frame: bool,
    published: String,
    #[cfg(feature = "net")]
    session: Option<crate::session::Session>,
}

impl Check {
    pub fn new(cx: &mut InitCx<'_>) -> Result<Self, Error> {
        let canvas = web_sys::window()
            .and_then(|window| window.document())
            .and_then(|document| document.get_element_by_id("amper"))
            .ok_or("missing the #amper canvas")?;

        cx.audio.enable_output()?;
        cx.audio
            .load_bank_with(&DataPath::from_bytes("audio/bank.json", BANK, 0), |_| {
                Ok(TONE.into())
            })?;
        let tone = cx.audio.sound("tone").ok_or("the bank has no tone")?;

        cx.input
            .load_actions(&DataPath::from_bytes("actions.json", ACTIONS, 0))?;
        cx.ui
            .load_font(&DataPath::from_bytes("Inter-Regular.ttf", FONT, 0))?;
        let slot = cx.ui.model().declare("chat.input", Kind::Text);
        cx.ui.model().declare("chat.volume", Kind::Float);
        cx.ui.register_target_image("lit", TARGET);
        let preview = cx
            .ui
            .load_screen(&DataPath::from_bytes("preview.json", PREVIEW, 0))?;
        let screen = cx
            .ui
            .load_screen(&DataPath::from_bytes("chat.json", SCREEN, 0))?;
        cx.ui.push(screen);
        let confirm = cx
            .ui
            .load_screen(&DataPath::from_bytes("confirm.json", CONFIRM, 0))?;

        // Fetched from next to the page and streamed, as a game's unit packs are.
        let model = cx.assets.request("fixture.zpak")?;
        if canvas.has_attribute("data-warm-pack") {
            cx.render.warm_pack_pipelines(&[model]);
        }
        let mut pass = MaterialPass::new(MaterialPhase::Opaque, "mesh_vertex", Some("pixel"));
        pass.cull = None;
        cx.render.set_clear_color([0.02, 0.02, 0.02, 1.0]);
        cx.render.set_material_module(
            model,
            MaterialModule {
                label: "browser check quad".into(),
                source: r#"
                    @fragment fn pixel(v: Fragment) -> @location(0) vec4<f32> {
                        if frame.point_meta.x > 0u {
                            return vec4(point_illumination(v.world, v.normal), 1.0);
                        }
                        return textureSample(base_map, surface_sampler, v.uv);
                    }
                "#
                .into(),
                passes: vec![pass],
                textures: vec![],
            },
        );
        Ok(Self {
            canvas,
            frames: 0,
            preview,
            show_preview: false,
            model,
            asset: json!(null),
            tone,
            plays: [0; 2],
            menu: MenuActions::new(cx.input),
            cast: cx.input.action("cast"),
            casts: 0,
            cast_held: false,
            slot,
            close_on_send: false,
            hidden: None,
            open_on_send: false,
            confirm,
            confirmed: 0,
            put_away: 0,
            sent: Vec::new(),
            changes: 0,
            visibility: [0; 2],
            resumed_frame: json!(null),
            game_time: 0.0,
            record_resumed_frame: false,
            published: String::new(),
            #[cfg(feature = "net")]
            session: crate::session::Session::new(cx)?,
        })
    }
}

impl Game for Check {
    fn simulate(&mut self, cx: &mut SimCx<'_>) {
        self.casts += cx.input.state().pressed(self.cast);
        self.cast_held = cx.input.state().held(self.cast);
        #[cfg(feature = "net")]
        if let Some(session) = &mut self.session {
            session.simulate(cx);
        }
    }

    fn present(&mut self, cx: &mut PresentCx<'_>) {
        self.frames += 1;
        self.game_time = cx.time.now;
        if std::mem::take(&mut self.record_resumed_frame) {
            self.resumed_frame = json!({
                "shown": self.visibility[1],
                "dt_ms": f64::from(cx.time.dt) * 1000.0,
                "at_ms": web_sys::window().and_then(|window| window.performance()).map(|clock| clock.now()),
            });
        }
        cx.camera.set_view_projection(Mat4::IDENTITY);
        cx.scene
            .mesh(self.model, Affine3A::IDENTITY, &Look::default());
        if self.show_preview {
            let eye = Vec3::Z * 2.0;
            let scene = cx.render_target(
                TARGET,
                [128; 2],
                TargetView {
                    view: rh::view::look_at_mat4(eye, Vec3::ZERO, Vec3::Y),
                    projection: rh::proj::directx::orthographic(-0.5, 0.5, -0.5, 0.5, 0.1, 4.0),
                    eye,
                    clear: Color::TRANSPARENT,
                    lighting: None,
                },
            );
            let centre = Affine3A::from_translation(Vec3::new(0.0, -0.4, 0.0));
            scene.mesh(self.model, centre, &Look::default());
            for (x, intensity) in [(-0.6, 0.3), (0.6, 0.5)] {
                scene.light(PointLight {
                    position: Vec3::new(x, 0.0, 0.8),
                    color: [1.0; 3],
                    intensity,
                    radius: 2.0,
                });
            }
        }
        let progress = cx.assets.progress(self.model);
        self.asset = json!({
            "geometry": cx.assets.model(self.model).is_some_and(|model| !model.meshes.is_empty()),
            "complete": cx.assets.model_complete(self.model),
            "peak_cpu_texture_bytes": cx.assets.peak_cpu_texture_bytes(),
            "error": cx.assets.error(self.model),
            "received": progress.map(|progress| progress.bytes_received),
            "total": progress.and_then(|progress| progress.total_bytes),
            "pixels_released": cx.assets.pixels_released(self.model),
            "cpu_texture_bytes": cx.assets.cpu_texture_bytes(),
        });
    }

    fn ui(&mut self, cx: &mut UiCx<'_>) {
        if let Some(command) = self.canvas.get_attribute("data-cmd") {
            let _ = self.canvas.remove_attribute("data-cmd");
            match command.as_str() {
                "preview" => {
                    self.show_preview = true;
                    cx.ui.push(self.preview);
                }
                "end-preview" => {
                    self.show_preview = false;
                    cx.ui.pop(LayerName::Hud);
                }
                "play" => {
                    let voice = cx.audio.play(self.tone, Emit::Ui, &PlayParams::default());
                    self.plays[usize::from(voice.is_none())] += 1;
                }
                "close-on-send" => self.close_on_send = true,
                "open-on-send" => self.open_on_send = true,
                // Closes every open menu without a press on any of them.
                "hide" => {
                    while let Some(screen) = cx.ui.top(LayerName::Menu) {
                        cx.ui.pop(LayerName::Menu);
                        if screen != self.confirm {
                            self.hidden = Some(screen);
                        }
                    }
                }
                // A screen keeps its focus while it is closed. This one opens on its button.
                "show-send" => {
                    if let Some(screen) = self.hidden.take() {
                        cx.ui.push(screen);
                        if let Some(send) = cx.ui.node(screen, "send") {
                            cx.ui.focus(send);
                        }
                    }
                }
                "show" => {
                    if let Some(screen) = self.hidden.take() {
                        cx.ui.push(screen);
                    }
                }
                #[cfg(feature = "net")]
                "leave" => {
                    if let Some(session) = &mut self.session {
                        session.leave();
                    }
                }
                _ => {}
            }
        }

        cx.ui.clear_actions();
        self.menu.dispatch(cx.input, cx.ui);
        self.changes += cx
            .ui
            .actions()
            .iter()
            .filter(|a| cx.ui.action_name(a.name) == Some("changed"))
            .count();
        let sent = cx
            .ui
            .actions()
            .iter()
            .any(|action| cx.ui.action_name(action.name) == Some("send"));
        if sent {
            self.sent
                .push(cx.ui.model().text(self.slot).unwrap_or_default().to_owned());
            cx.ui.model().replace_text(self.slot, "");
            if std::mem::take(&mut self.close_on_send) {
                self.hidden = cx.ui.top(LayerName::Menu);
                cx.ui.pop(LayerName::Menu);
            }
            if std::mem::take(&mut self.open_on_send) {
                cx.ui.push(self.confirm);
            }
        }
        let confirmed = cx
            .ui
            .actions()
            .iter()
            .any(|action| cx.ui.action_name(action.name) == Some("yes"));
        if confirmed {
            self.confirmed += 1;
            cx.ui.pop(LayerName::Menu);
        }
        let editing = cx.ui.is_editing();
        self.menu.set_contexts(cx.input, editing, &[]);
        let value = cx.ui.model().text(self.slot).unwrap_or_default().to_owned();
        let layer_rect = |layer, id| {
            let screen = cx.ui.top(layer)?;
            let rect = cx.ui.node_rect(cx.ui.node(screen, id)?)?;
            Some([rect.min.x, rect.min.y, rect.size.x, rect.size.y])
        };
        let rect = |id| layer_rect(LayerName::Menu, id);
        let stats = cx.audio.stats();
        #[cfg(feature = "net")]
        let net = self.session.as_ref().map(crate::session::Session::state);
        #[cfg(not(feature = "net"))]
        let net = None::<serde_json::Value>;
        let state = json!({
            "net": net,
            "frames": self.frames,
            "game_time": self.game_time,
            "resumed_frame": self.resumed_frame,
            "asset": self.asset,
            "preview": layer_rect(LayerName::Hud, "lit"),
            "audio": {
                "played": self.plays[0],
                "refused": self.plays[1],
                "voices": cx.audio.active_voices(Bus::Master),
                "expired_before_unlock": stats.expired_before_unlock,
                "backend_errors": stats.backend_errors,
                "decode_errors": stats.decode_errors,
            },
            "text": {
                "editing": editing,
                "value": value,
                "sent": self.sent,
                "changes": self.changes,
                "casts": self.casts,
                "cast_held": self.cast_held,
                "field": rect("input"),
                "button": rect("send"),
                "confirm": rect("yes"),
                "confirmed": self.confirmed,
            },
        })
        .to_string();
        #[cfg(feature = "load-profile")]
        if self.frames == 60 {
            web_sys::console::log_1(&format!("Frame 60 {:?}", amper_client::load_profile()).into());
        }
        if state != self.published {
            let _ = self.canvas.set_attribute("data-check", &state);
            self.published = state;
        }
    }

    /// The browser may never show the page again, so a game saves here.
    fn suspended(&mut self, cx: &mut ShellCx<'_>) {
        if self.canvas.has_attribute("data-save-away") {
            self.put_away += 1;
            cx.settings
                .game
                .insert("put_away".into(), self.put_away.into());
            cx.shell.save_settings = true;
        }
    }

    fn shell_event(&mut self, event: &ShellEvent, cx: &mut ShellCx<'_>) {
        if let ShellEvent::Visibility(visible) = event {
            if !visible && self.canvas.has_attribute("data-save-hidden") {
                cx.settings.game.insert("hidden_save".into(), true.into());
                cx.shell.save_settings = true;
            }
            self.visibility[usize::from(*visible)] += 1;
            self.record_resumed_frame = *visible;
            // No frame runs while the page is hidden, so this cannot wait for `ui`.
            let [hidden, shown] = self.visibility;
            let _ = self
                .canvas
                .set_attribute("data-visibility", &format!("{hidden} {shown}"));
        }
    }
}
