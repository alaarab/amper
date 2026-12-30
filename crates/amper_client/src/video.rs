//! A themed display settings modal backed by the shell's display trial.
use crate::{
    DataPath, Error,
    app::UiCx,
    render::Ao,
    settings::{DisplaySettings, QualityPreset, Resolution, ScreenShake, WindowSession},
    shell::{DisplayStatus, PresentMode, ShellRequests, WindowMode},
    ui::{Kind, LayerName, ScreenAssets, ScreenId, SlotId, Ui},
};
use serde_json::{Value, json};

/// Default styles. Pass a theme defining the same styles to [Video::load].
pub const THEME: &str = include_str!("video-theme.json");

const DISPLAY: &[&str] = &[
    "window",
    "monitor",
    "resolution",
    "sync",
    "cap",
    "minus",
    "plus",
    "background",
    "latency",
    "shake",
];
/// Shown after the display rows on a phone or tablet.
const PHONE: &[&str] = &["auto_cap"];
const GRAPHICS: &[&str] = &[
    "preset",
    "scale",
    "shadow",
    "aa",
    "ao",
    "bloom",
    "ssgi",
    "particles",
    "lights",
];

#[derive(Default)]
pub(crate) struct Capabilities {
    pub(crate) hdr_msaa: bool,
    pub(crate) recovering: bool,
    pub(crate) deferred: bool,
    pub(crate) starting: bool,
    pub(crate) edge: u32,
    pub(crate) gl: bool,
    /// The Mobile preset draws its scene as large as the settings ask.
    pub(crate) large_mobile: bool,
    pub(crate) modes: Vec<PresentMode>,
}

impl Capabilities {
    pub(crate) fn scale_limit(&self, size: [u32; 2]) -> f32 {
        let edge = if self.edge == 0 { 8192 } else { self.edge };
        let [w, h] = size.map(|v| v.max(1) as f32);
        // Bound transient render targets to the pixel count of a 5120 x 3200 frame.
        let budget = (16_384_000.0 / (w * h)).sqrt();
        let limit = if self.gl { 1.0_f32 } else { 2.0_f32 };
        limit
            .min(edge as f32 / w.max(h))
            .min(budget.max(1.0))
            .max(0.5)
    }
}

struct Row {
    key: &'static str,
    text: SlotId,
    enabled: SlotId,
}

/// Load once per UI. Call [Video::show] each UI frame while the menu is open.
pub struct Video {
    screen: ScreenId,
    rows: Vec<Row>,
    status: SlotId,
    ready: SlotId,
    can_revert: SlotId,
    shake: ScreenShake,
    game_trial: bool,
    starting: bool,
    edit: SlotId,
    apply: SlotId,
    draft: Option<DisplaySettings>,
    handheld: bool,
    gamescope: bool,
    hdr_msaa: bool,
    large_mobile: bool,
    scene: bool,
    particles: bool,
    save_failed: bool,
    bloom: bool,
    recovering: bool,
    deferred: bool,
    max_scale: f32,
    menu: Option<crate::ui::MenuActions>,
    pending: bool,
    submitted: bool,
    edited_monitor: bool,
    edited_mode: bool,
    modes: Vec<PresentMode>,
    last: Option<DisplayStatus>,
    gl: bool,
}

fn cycle<T: Copy + PartialEq>(value: &mut T, choices: &[T]) {
    if !choices.is_empty() {
        let i = choices
            .iter()
            .position(|x| x == value)
            .map_or(0, |i| (i + 1) % choices.len());
        *value = choices[i];
    }
}

fn output(d: &DisplaySettings, s: &DisplayStatus) -> usize {
    if let Some(i) = d.monitor
        && let Some(o) = s.outputs.get(i)
        && o.name == d.monitor_name
    {
        return i;
    }
    d.monitor_name
        .as_ref()
        .and_then(|name| s.outputs.iter().position(|o| o.name.as_ref() == Some(name)))
        .or(d.monitor)
        .or_else(|| s.applied.as_ref()?.monitor)
        .unwrap_or(0)
}

fn resolution(r: Resolution) -> String {
    let mut label = format!("{} x {}", r.width, r.height);
    if let Some(hz) = r.refresh_millihz {
        label.push_str(&format!("  /  {:.3} Hz", hz as f64 / 1000.));
    }
    label
}

impl Video {
    /// Compile the stock screen with an isolated theme after loading a font.
    pub fn load(cx: &mut crate::app::InitCx<'_>, theme: &str) -> Result<Self, Error> {
        let mut page = Self::build_for(
            cx.ui,
            theme,
            cfg!(target_arch = "wasm32"),
            crate::mobile::detect(),
            cfg!(all(target_arch = "wasm32", feature = "webgl2")),
        )?;
        page.handheld = cx.platform.is_steam_deck();
        #[cfg(target_os = "linux")]
        if page.handheld {
            // Gamescope can advertise several virtual modes to a single XWayland window.
            page.gamescope = std::env::var_os("GAMESCOPE_WAYLAND_DISPLAY").is_some()
                || ["XDG_CURRENT_DESKTOP", "XDG_SESSION_DESKTOP"]
                    .iter()
                    .any(|key| {
                        std::env::var(key).is_ok_and(|v| {
                            v.split(':')
                                .any(|part| part.eq_ignore_ascii_case("gamescope"))
                        })
                    });
        }
        page.scene = !cx.render.diagnostic_triangle();
        page.particles = false;
        Ok(page)
    }

    #[cfg(test)]
    pub(crate) fn build(ui: &mut Ui, theme: &str, browser: bool, gl: bool) -> Result<Self, Error> {
        Self::build_for(ui, theme, browser, false, gl)
    }

    fn build_for(
        ui: &mut Ui,
        theme: &str,
        browser: bool,
        mobile: bool,
        gl: bool,
    ) -> Result<Self, Error> {
        let mut assets = ScreenAssets::default();
        assets.load_theme(&DataPath::from_bytes(
            "video/theme.json",
            theme.as_bytes().to_vec(),
            0,
        ))?;
        let mut doc: Value = serde_json::from_str(include_str!("video.json"))?;
        let columns =
            &mut doc["root"]["box"]["children"][0]["box"]["children"][1]["box"]["children"];
        let mut rows = Vec::new();
        for (column, keys) in [DISPLAY, GRAPHICS].into_iter().enumerate() {
            let phone = if column == 0 && crate::mobile::detect() {
                PHONE
            } else {
                &[]
            };
            for &key in keys.iter().chain(phone) {
                if (browser
                    && column == 0
                    && !matches!(key, "cap" | "auto_cap" | "plus" | "minus" | "shake"))
                    || (mobile && matches!(key, "window" | "monitor" | "resolution"))
                {
                    continue;
                }
                let id = format!("video.{key}");
                let enabled = format!("{id}.enabled");
                rows.push(Row {
                    key,
                    text: ui.model().declare(&id, Kind::Text),
                    enabled: ui.model().declare(&enabled, Kind::Bool),
                });
                columns[column]["box"]["children"].as_array_mut().unwrap().push(json!({
                    "button":{"id":key,"bind":id,"enabled":enabled,"style":"$choice","on":{"activate":id}}
                }));
            }
        }
        if browser {
            columns[0]["box"]["children"][0]["text"]["text"] = json!("BROWSER DISPLAY");
            for line in [
                "Your browser controls the window,",
                "monitor, VSync and refresh rate.",
            ] {
                columns[0]["box"]["children"]
                    .as_array_mut()
                    .unwrap()
                    .push(json!({"text":{"text":line,"style":"$line"}}));
            }
        }
        if mobile && !browser {
            columns[0]["box"]["children"][0]["text"]["text"] = json!("MOBILE  /  FRAME PACING");
        }
        let status = ui.model().declare("video.status", Kind::Text);
        let ready = ui.model().declare("video.ready", Kind::Bool);
        let can_revert = ui.model().declare("video.can_revert", Kind::Bool);
        let edit = ui.model().declare("video.edit", Kind::Bool);
        let apply = ui.model().declare("video.apply", Kind::Text);
        let screen = ui.load_screen_with_assets(
            &DataPath::from_bytes("video.json", serde_json::to_vec(&doc)?, 0),
            &assets,
        )?;
        Ok(Self {
            screen,
            rows,
            status,
            ready,
            can_revert,
            shake: ScreenShake::default(),
            game_trial: false,
            starting: false,
            edit,
            apply,
            draft: None,
            handheld: false,
            gamescope: false,
            hdr_msaa: !gl,
            large_mobile: false,
            scene: true,
            particles: true,
            save_failed: false,
            bloom: true,
            recovering: false,
            deferred: false,
            max_scale: if gl { 1.0 } else { 2.0 },
            menu: None,
            pending: false,
            submitted: false,
            edited_monitor: false,
            edited_mode: false,
            modes: vec![PresentMode::Fifo, PresentMode::Immediate],
            last: None,
            gl,
        })
    }

    /// Enable the particle control for a game that reads the saved emitter budget.
    pub fn with_particle_budget(mut self) -> Self {
        self.particles = true;
        self
    }

    /// Open on first use and process this frame's actions. Returns false on Back.
    /// Call before dispatching other menu input. This routes the active menu bindings.
    pub fn show(&mut self, cx: &mut UiCx<'_>) -> bool {
        if self.draft.is_some() && cx.ui.top(LayerName::Modal) == Some(self.screen) {
            cx.ui.recover_focus(self.screen);
            self.menu
                .get_or_insert_with(|| crate::ui::MenuActions::new(cx.input))
                .dispatch(cx.input, cx.ui);
        }
        if !cx.video_caps.modes.is_empty()
            && (self.gl != cx.video_caps.gl
                || self.modes != cx.video_caps.modes
                || self.hdr_msaa != cx.video_caps.hdr_msaa
                || self.large_mobile != cx.video_caps.large_mobile)
        {
            self.gl = cx.video_caps.gl;
            self.hdr_msaa = cx.video_caps.hdr_msaa;
            self.large_mobile = cx.video_caps.large_mobile;
            self.modes.clone_from(&cx.video_caps.modes);
            self.last = None;
        }
        if self.save_failed != cx.video_save_failed || self.bloom != cx.video_bloom {
            self.last = None;
            self.save_failed = cx.video_save_failed;
            self.bloom = cx.video_bloom;
        }
        let live = cx.video_live.as_ref().unwrap_or(&cx.settings.display);
        if self.recovering != cx.video_caps.recovering {
            self.recovering = cx.video_caps.recovering;
            self.last = None;
            if let Some(d) = &mut self.draft {
                d.clone_from(live);
            }
        }
        let game_trial = cx.display.confirm_remaining.is_some() && cx.video_live.is_none();
        self.game_trial = game_trial;
        if self.starting != cx.video_caps.starting {
            // First scene presentation can unlock the page without a status change.
            self.last = None;
            self.starting = cx.video_caps.starting;
        }
        self.deferred = cx.video_caps.deferred || game_trial;
        let d = self.draft.as_ref().unwrap_or(live);
        let desktop = cx
            .display
            .outputs
            .get(output(d, cx.display))
            .map(|o| o.size);
        let current = cx.display.applied.as_ref().map(|a| a.framebuffer);
        let requested = d.resolution.map(|r| [r.width, r.height]);
        let size = match d.window_mode {
            WindowMode::Borderless => desktop,
            WindowMode::Exclusive => requested.or(desktop),
            WindowMode::Windowed => requested.or(current),
        };
        let max = cx
            .video_caps
            .scale_limit(size.or(current).unwrap_or([1, 1]));
        if self.max_scale != max {
            self.last = None;
            self.max_scale = max;
        }
        if self.shake != cx.settings.accessibility.screen_shake {
            self.shake = cx.settings.accessibility.screen_shake;
            self.last = None;
        }
        let open = self.draw(cx.ui, live, cx.display, cx.video_requests);
        cx.settings.accessibility.screen_shake = self.shake;
        cx.shell.save_settings |= std::mem::take(&mut cx.video_requests.save_settings);
        if cx.video_caps.starting {
            cx.ui
                .model()
                .set_text(self.status, "Display changes unlock after the first scene.");
        } else if game_trial {
            cx.ui.model().set_text(
                self.status,
                "Use the game's controls to confirm this display change.",
            );
        }
        if std::mem::take(&mut self.submitted) {
            cx.video_pending.clone_from(&self.draft);
            cx.video_live.clone_from(&self.draft);
        }
        open
    }

    #[cfg(test)]
    pub(crate) fn frame(
        &mut self,
        ui: &mut Ui,
        live: &mut DisplaySettings,
        s: &DisplayStatus,
        shell: &mut ShellRequests,
    ) -> bool {
        let open = self.draw(ui, live, s, shell);
        if std::mem::take(&mut self.submitted) {
            live.clone_from(self.draft.as_ref().unwrap());
        }
        open
    }

    fn draw(
        &mut self,
        ui: &mut Ui,
        live: &DisplaySettings,
        s: &DisplayStatus,
        shell: &mut ShellRequests,
    ) -> bool {
        let trial = s.confirm_remaining.is_some();
        let entering = trial && !self.pending;
        let opening = self.draft.is_none();
        if opening {
            self.menu = None;
            ui.push(self.screen);
        }
        if !opening
            && !trial
            && !self.pending
            && ui.actions().is_empty()
            && self.last.as_ref() == Some(s)
        {
            return true;
        }
        if opening
            || trial
            || self.pending
            || self
                .last
                .as_ref()
                .is_some_and(|prev| s.error.is_some() && prev.error != s.error)
        {
            self.draft = Some(live.clone());
            self.edited_monitor = false;
            self.edited_mode = false;
        }
        if !trial
            && !opening
            && self
                .last
                .as_ref()
                .is_some_and(|prev| prev.outputs != s.outputs)
            && let Some(d) = self.draft.as_mut()
        {
            let gone = d.monitor_name.as_ref().map_or_else(
                || d.monitor.is_some_and(|i| i >= s.outputs.len()),
                |name| !s.outputs.iter().any(|o| o.name.as_ref() == Some(name)),
            );
            if gone {
                d.monitor = None;
                d.monitor_name = None;
                d.resolution = None;
            }
        }
        if !trial && self.last.as_ref() != Some(s) {
            self.last = Some(s.clone());
        }
        self.pending = trial;
        if ui.top(LayerName::Modal) != Some(self.screen) {
            return true;
        }
        let managed = self.handheld && (self.gamescope || handheld_managed(s));
        let ready = !self.starting
            && (!trial
                || !shell.revert_display
                    && !self.deferred
                    && s.applied.as_ref().is_some_and(|a| a.presented));
        let d = self.draft.as_mut().unwrap();
        for action in ui.actions() {
            let Some(key) = ui
                .action_name(action.name)
                .and_then(|a| a.strip_prefix("video."))
            else {
                continue;
            };
            match key {
                "apply" | "revert" if self.starting => continue,
                "back" => {
                    if trial && !self.game_trial {
                        shell.revert_display = true;
                    }
                    ui.pop(LayerName::Modal);
                    self.draft = None;
                    return false;
                }
                "revert" if !self.game_trial => {
                    if trial || self.recovering {
                        shell.revert_display = true;
                    }
                    d.clone_from(live);
                    self.edited_monitor = false;
                    self.edited_mode = false;
                }
                "apply" | "reset" if self.recovering => {
                    shell.revert_display = true;
                    break;
                }
                "apply" if ready => {
                    if trial {
                        shell.confirm_display = true;
                    } else {
                        self.submitted = *live != *d;
                        if let Some(window) = WindowSession::active() {
                            let mut window = window.borrow_mut();
                            if window.accept(self.edited_monitor, self.edited_mode)
                                && !self.submitted
                            {
                                window.finish(true);
                                shell.save_settings = true;
                            }
                        }
                        shell.save_settings |= self.save_failed && !self.submitted;
                        self.edited_monitor = false;
                        self.edited_mode = false;
                    }
                    break;
                }
                "shake" if !trial => {
                    cycle(
                        &mut self.shake,
                        &[ScreenShake::Off, ScreenShake::Low, ScreenShake::Full],
                    );
                    shell.save_settings = true;
                }
                _ if trial => continue,
                "aa" if !self.hdr_msaa => continue,
                "window" | "monitor" | "resolution" if managed => continue,
                "reset" => {
                    let backend = d.backend;
                    let particles = d.quality.particles;
                    *d = DisplaySettings::default();
                    d.backend = backend;
                    if managed || !self.rows.iter().any(|r| r.key == "window") {
                        d.window_mode = live.window_mode;
                        d.monitor = live.monitor;
                        d.monitor_name.clone_from(&live.monitor_name);
                        d.resolution = live.resolution;
                    } else {
                        self.edited_monitor = true;
                        self.edited_mode = true;
                    }
                    if self.gl || !self.hdr_msaa {
                        d.quality.hdr = false;
                        d.quality.msaa = 1;
                    }
                    if !self.particles {
                        d.quality.particles = particles;
                    }
                }
                "scale" => {
                    let next = d
                        .render_scale
                        .map_or(0.5, |v| ((v * 20.).round() + 1.) / 20.);
                    d.render_scale = (next <= self.max_scale).then_some(next);
                    // Manual scale can exceed the automatic preset ceiling.
                    d.quality.scale_range = if d.render_scale.is_some() {
                        [0.5, 2.]
                    } else {
                        d.preset.quality().scale_range
                    };
                }
                "sync" => cycle(&mut d.present_mode, &self.modes),
                _ => {
                    let particles = d.quality.particles;
                    if !self.particles && key == "preset" {
                        d.quality.particles = d.preset.quality().particles;
                    }
                    self.edited_monitor |= key == "monitor";
                    self.edited_mode |= matches!(key, "window" | "resolution");
                    change(key, d, s, self.gl || (key == "preset" && !self.hdr_msaa));
                    if !self.particles {
                        d.quality.particles = particles;
                    }
                }
            }
        }
        let model = ui.model();
        model.set_bool(self.ready, ready);
        model.set_bool(self.can_revert, !self.game_trial && !self.starting);
        model.set_bool(self.edit, !trial);
        model.set_text(
            self.apply,
            if trial {
                "Keep"
            } else if self.recovering {
                "Retry restore"
            } else if self.save_failed && d == live {
                "Retry save"
            } else if d != live {
                "Apply changes"
            } else {
                "Apply"
            },
        );
        for row in &self.rows {
            if row.key == "shake" {
                model.set_fmt(
                    row.text,
                    format_args!("Screen shake    /    {:?}", self.shake),
                );
                model.set_bool(row.enabled, !trial);
                continue;
            }
            let (mut label, mut enabled) = label(
                row.key,
                d,
                s,
                self.gl || (row.key == "preset" && !self.hdr_msaa),
                self.large_mobile,
            );
            if row.key == "monitor"
                && s.placement
                && s.outputs.len() == 1
                && WindowSession::active().is_some_and(|w| w.borrow().missing_monitor())
            {
                enabled = true;
                if d.monitor.is_none() {
                    label = "Monitor    /    Auto".into();
                }
            }
            if managed && matches!(row.key, "window" | "monitor" | "resolution") {
                model.set_fmt(
                    row.text,
                    format_args!(
                        "{} / Compositor managed",
                        match row.key {
                            "window" => "Window mode",
                            "monitor" => "Monitor",
                            _ => "Resolution",
                        }
                    ),
                );
                model.set_bool(row.enabled, false);
                continue;
            }
            if row.key == "aa" && !self.hdr_msaa {
                model.set_text(row.text, "MSAA 4x + HDR    /    GPU unsupported");
                model.set_bool(row.enabled, false);
                continue;
            }
            if row.key == "preset" && !self.particles {
                let mut visible = d.clone();
                visible.quality.particles = d.preset.quality().particles;
                if preset_matches(&visible, self.gl || !self.hdr_msaa) {
                    label = format!("Quality    /    {:?}", d.preset);
                }
            }
            if !self.scene && GRAPHICS.contains(&row.key) {
                model.set_fmt(
                    row.text,
                    format_args!(
                        "{} / No scene renderer",
                        label.split('/').next().unwrap_or(row.key)
                    ),
                );
                model.set_bool(row.enabled, false);
                continue;
            }
            if row.key == "particles" && !self.particles {
                model.set_text(row.text, "Particle budget    /    Game managed");
                model.set_bool(row.enabled, false);
                continue;
            }
            if row.key == "bloom" && !self.bloom {
                model.set_text(row.text, "Bloom    /    Unavailable in scene");
                model.set_bool(row.enabled, false);
                continue;
            }
            if row.key == "scale" && d.render_scale.is_some_and(|v| v > self.max_scale) {
                label = format!(
                    "Render scale    /    Limited to {:.0}%",
                    self.max_scale * 100.
                );
            }
            if row.key == "sync"
                && d.present_mode == live.present_mode
                && let Some(a) = &s.applied
                && a.present_mode != d.present_mode
            {
                label = format!(
                    "VSync    /    {} (display fallback)",
                    sync_name(a.present_mode)
                );
            }
            if row.key == "sync" && self.modes.len() == 1 {
                model.set_fmt(
                    row.text,
                    format_args!("VSync    /    {} (display only)", sync_name(self.modes[0])),
                );
                model.set_bool(row.enabled, false);
                continue;
            }
            model.set_text(row.text, &label);
            model.set_bool(row.enabled, enabled && !trial && !self.recovering);
        }
        let applied = s.applied.as_ref();
        let note = if trial && self.deferred {
            "Waiting for renderer startup. You can still revert.".into()
        } else if let Some(time) = s.confirm_remaining {
            format!(
                "{}   /   Reverting in {} s   /   {}",
                if ready {
                    "Keep these settings?"
                } else {
                    "Waiting for display"
                },
                time.as_secs_f32().ceil(),
                applied
                    .and_then(|a| a.fallback)
                    .map_or("Preview", fallback_reason)
            )
        } else if let Some(e) = &s.error {
            e.clone()
        } else if self.save_failed {
            "Settings could not be saved. Check storage and retry.".into()
        } else if !self.gl && !s.exclusive && !s.outputs.is_empty() {
            "The window system manages monitor placement and does not support exclusive fullscreen."
                .into()
        } else if self.gl {
            "GL uses single sampling, SDR and SSAO. Scene effects require game support.".into()
        } else {
            format!(
                "Select to cycle   /   Scale limit {:.0}%   /   HDR requires 4x MSAA   /   Particle budget {}",
                self.max_scale * 100.,
                if self.particles {
                    "is editable"
                } else {
                    "is game controlled"
                }
            )
        };
        model.set_text(self.status, &note);
        if (entering || (opening && trial))
            && let Some(node) =
                ui.node(self.screen, if self.game_trial { "back" } else { "revert" })
        {
            // The first trial frame disables the previously focused option.
            ui.focus(node);
        }
        true
    }
}

fn preset_matches(d: &DisplaySettings, gl: bool) -> bool {
    let mut expected = d.preset.quality();
    if gl {
        expected.msaa = 1;
        expected.hdr = false;
    }
    expected.scale_range = d.quality.scale_range;
    expected == d.quality
}

// A handheld session may expose only one virtual display through XWayland. A
// desktop session needs a placeable window and real alternative modes.
fn handheld_managed(status: &DisplayStatus) -> bool {
    !status.placement
        || !status.exclusive
        || !status.outputs.iter().any(|o| {
            o.modes
                .iter()
                .any(|mode| [mode.width, mode.height] != o.size)
        })
}

fn resolution_choices(d: &DisplaySettings, s: &DisplayStatus) -> Vec<Option<Resolution>> {
    use WindowMode::Windowed;
    let output = s.outputs.get(output(d, s));
    let modes = output.map_or(&[][..], |o| o.modes.as_slice());
    let mut choices = vec![None];
    for &mode in modes {
        let mut r = mode;
        if d.window_mode == Windowed {
            if output.is_some_and(|o| {
                !o.size.contains(&0) && (r.width > o.size[0] || r.height > o.size[1])
            }) {
                continue;
            }
            r.refresh_millihz = None;
        }
        if choices.last() != Some(&Some(r)) {
            choices.push(Some(r));
        }
    }
    choices
}

fn change(key: &str, d: &mut DisplaySettings, s: &DisplayStatus, gl: bool) {
    use QualityPreset::*;
    use WindowMode::*;
    let index = output(d, s);
    let modes = s.outputs.get(index).map_or(&[][..], |o| o.modes.as_slice());
    let q = &mut d.quality;
    match key {
        "window" => {
            let choices = &[Windowed, Borderless, Exclusive];
            cycle(
                &mut d.window_mode,
                if s.exclusive && !modes.is_empty() {
                    choices
                } else {
                    &choices[..2]
                },
            );
            d.resolution = None;
        }
        "monitor" if s.placement && !s.outputs.is_empty() => {
            if d.monitor.is_some() && index.saturating_add(1) >= s.outputs.len() {
                d.monitor = None;
                d.monitor_name = None;
                if d.window_mode != Windowed
                    || !WindowSession::active().is_some_and(|w| w.borrow().missing_monitor())
                {
                    d.resolution = None;
                }
                return;
            }
            let next = d
                .monitor
                .map_or(0, |_| index.saturating_add(1) % s.outputs.len());
            let o = &s.outputs[next];
            d.monitor = Some(next);
            d.monitor_name = o.name.clone().filter(|name| {
                s.outputs
                    .iter()
                    .filter(|other| other.name.as_ref() == Some(name))
                    .count()
                    == 1
            });
            if d.window_mode == Exclusive {
                d.resolution = None;
                if o.modes.is_empty() {
                    d.window_mode = Borderless;
                }
            }
        }
        "resolution" if d.window_mode != Borderless => {
            let choices = resolution_choices(d, s);
            cycle(&mut d.resolution, &choices);
        }
        "cap" => cycle(
            &mut d.frame_cap,
            &[
                None,
                Some(30),
                Some(60),
                Some(120),
                Some(144),
                Some(165),
                Some(240),
            ],
        ),
        "auto_cap" => d.frame_cap_auto = !d.frame_cap_auto,
        "minus" => d.frame_cap = Some(d.frame_cap.unwrap_or(60).saturating_sub(1).max(1)),
        "plus" => d.frame_cap = Some((d.frame_cap.unwrap_or(60) + 1).min(1000)),
        "background" => d.cap_unfocused = !d.cap_unfocused,
        "latency" => cycle(&mut d.frame_latency, &[1, 2]),
        "preset" => {
            let manual = (d.quality.scale_range[1] > 1.).then_some(d.render_scale);
            if !preset_matches(d, gl) {
                d.set_preset(d.preset);
            } else {
                let mut p = d.preset;
                cycle(&mut p, &[Low, Medium, High, Mobile]);
                d.set_preset(p);
            }
            if let Some(scale) = manual {
                d.render_scale = scale;
                d.quality.scale_range = [0.5, 2.];
            }

            if gl {
                d.quality.hdr = false;
                d.quality.msaa = 1;
            }
        }
        "shadow" => {
            let mut shadow = (q.shadow_size, q.shadow_filter);
            cycle(&mut shadow, &[(512, 1), (1024, 2), (1024, 3), (2048, 3)]);
            (q.shadow_size, q.shadow_filter) = shadow;
        }
        "aa" if !gl && d.preset != Mobile => {
            q.msaa = if q.msaa == 4 { 1 } else { 4 };
            q.hdr = q.msaa == 4;
        }
        "ao" if d.preset != Mobile => {
            let choices = &[None, Some(Ao::Off), Some(Ao::Ssao), Some(Ao::Gtao)];
            cycle(&mut q.ao, if gl { &choices[..3] } else { choices });
            q.ssgi = false;
        }
        "bloom" if d.preset != Mobile => q.bloom = !q.bloom,
        "ssgi" if !gl && d.preset != Mobile => {
            q.ao = Some(Ao::Gtao);
            q.ssgi = !q.ssgi;
        }
        "particles" => cycle(&mut q.particles, &[4096, 8192, 16384, 32768]),
        "lights" => cycle(&mut q.point_lights, &[4, 8, 16, 32]),
        _ => (),
    }
}

fn sync_name(mode: PresentMode) -> &'static str {
    use PresentMode::*;
    match mode {
        Fifo => "On",
        FifoRelaxed => "Adaptive",
        Mailbox => "Mailbox",
        Immediate => "Off",
        AutoVsync => "Auto on",
        AutoNoVsync => "Auto off",
    }
}

fn fallback_reason(reason: crate::shell::DisplayFallback) -> &'static str {
    use crate::shell::DisplayFallback::*;
    match reason {
        OutputRemoved => "Monitor disconnected",
        ModeUnavailable => "Mode unavailable, using borderless",
        ExclusiveUnsupported => "Exclusive unavailable, using borderless",
        WindowBounded => "Window reduced to fit",
        WindowSizeRefused => "System chose another size",
    }
}

fn label(
    key: &str,
    d: &DisplaySettings,
    s: &DisplayStatus,
    gl: bool,
    large_mobile: bool,
) -> (String, bool) {
    use WindowMode::*;
    let q = d.quality;
    let mobile = d.preset == QualityPreset::Mobile;
    let ceiling = match d.render_profile().0 {
        crate::render::Preset::Mobile if large_mobile => 1.0,
        preset if gl => preset.fallback().scale(),
        preset => preset.scale(),
    };
    let i = output(d, s);
    let o = s.outputs.get(i);
    let modes = o.is_some_and(|o| !o.modes.is_empty());
    let toggle = |v| if v { "On" } else { "Off" };
    let text = match key {
        "window" if s.outputs.is_empty() => {
            return ("Window mode    /    No display detected".into(), false);
        }
        "window" => format!(
            "Window mode    /    {}",
            match d.window_mode {
                Windowed => "Windowed",
                Borderless => "Borderless fullscreen",
                Exclusive => "Exclusive fullscreen",
            }
        ),
        "monitor" if !s.placement => return ("Monitor    /    System managed".into(), false),
        "monitor" => format!(
            "Monitor    /    {}{}   {}",
            if d.monitor.is_none() && s.outputs.len() > 1 {
                "Auto  "
            } else {
                ""
            },
            i.saturating_add(1),
            o.and_then(|o| o.name.as_deref()).unwrap_or("Default")
        ),
        "resolution" if d.window_mode == Windowed && resolution_choices(d, s).len() <= 1 => {
            return ("Resolution    /    Resize the window".into(), false);
        }
        "resolution" if d.window_mode == Borderless || !modes => {
            return (
                o.map_or_else(
                    || "Resolution    /    System managed".into(),
                    |o| {
                        format!(
                            "Desktop    /    {}",
                            resolution(Resolution {
                                width: o.size[0],
                                height: o.size[1],
                                refresh_millihz: o.refresh_millihz
                            })
                        )
                    },
                ),
                false,
            );
        }
        "resolution" => {
            let applied = s
                .applied
                .as_ref()
                .filter(|a| a.window_mode == d.window_mode && a.monitor == Some(i));
            let current = d.resolution.or_else(|| {
                applied.and_then(|a| {
                    a.mode.or(Some(Resolution {
                        width: a.framebuffer[0],
                        height: a.framebuffer[1],
                        refresh_millihz: None,
                    }))
                })
            });
            format!(
                "Resolution    /    {}{}",
                if d.resolution.is_none() { "Auto  " } else { "" },
                current.map_or_else(String::new, resolution)
            )
        }
        "sync" => format!("VSync    /    {}", sync_name(d.present_mode)),
        "cap" => format!(
            "Frame rate cap    /    {}",
            d.frame_cap
                .map_or_else(|| "Off".into(), |v| format!("{v} FPS"))
        ),
        "auto_cap" => format!(
            "Drop to 30 FPS when hot or low on power    /    {}",
            toggle(d.frame_cap_auto)
        ),
        "minus" => "Custom cap    /    -1 FPS".into(),
        "plus" => "Custom cap    /    +1 FPS".into(),
        "background" => format!("Cap when unfocused    /    {}", toggle(d.cap_unfocused)),
        "latency" => format!("Frame latency    /    {}", d.frame_latency),
        "preset" => format!(
            "Quality    /    {}",
            if preset_matches(d, gl) {
                format!("{:?}", d.preset)
            } else {
                format!("Custom ({:?})", d.preset)
            }
        ),
        "scale" if d.render_scale.is_some() && d.quality.scale_range[1] <= 1. => format!(
            "Render scale    /    {:.0}% (preset limit)",
            100. * d.render_scale().min(ceiling)
        ),
        "scale" => format!(
            "Render scale    /    {}{:.0}%",
            if d.render_scale.is_none() {
                "Auto  "
            } else {
                ""
            },
            d.render_scale
                .unwrap_or_else(|| d.render_scale().min(ceiling))
                * 100.
        ),
        "shadow" => format!(
            "Shadows    /    {} px   {}",
            q.shadow_size,
            if q.shadow_filter >= 3 { "Soft" } else { "Hard" }
        ),
        "aa" if gl || mobile => {
            return ("Anti-aliasing + HDR    /    Off on this tier".into(), false);
        }
        "aa" => format!(
            "Anti-aliasing + HDR    /    {}",
            if q.hdr && q.msaa == 4 {
                "MSAA 4x + HDR"
            } else {
                "Off"
            }
        ),
        "ao" if mobile => return ("Ambient occlusion    /    Off on mobile tier".into(), false),
        "ssgi" if mobile => return ("SSGI    /    Off on mobile tier".into(), false),
        "ao" => format!(
            "Ambient occlusion    /    {}",
            match q.ao {
                None => "Scene",
                Some(Ao::Off) => "Off",
                Some(Ao::Ssao) => "SSAO",
                Some(Ao::Gtao) if gl => "SSAO",
                Some(Ao::Gtao) => "GTAO",
            }
        ),
        "bloom" if mobile => return ("Bloom    /    Off on mobile tier".into(), false),
        "bloom" => format!("Bloom    /    {}", toggle(q.bloom)),
        "ssgi" if gl => return ("SSGI    /    Unavailable on GL".into(), false),
        "ssgi" => format!(
            "SSGI (GTAO)    /    {}",
            if q.ao.is_none() {
                "Scene"
            } else {
                toggle(q.ssgi)
            }
        ),
        "particles" => format!("Particle budget    /    {}", q.particles),
        "lights" => format!("Point light budget    /    {}", q.point_lights),
        _ => unreachable!(),
    };
    (text, key != "monitor" || s.outputs.len() > 1)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::shell::DisplayOutput;
    use crate::ui::MenuActions;

    #[test]
    fn manual_scale_survives_quality_changes_and_respects_device_limits() {
        let caps = Capabilities {
            edge: 8192,
            ..Default::default()
        };
        assert_eq!(caps.scale_limit([2560, 1440]), 2.);
        assert!(caps.scale_limit([3840, 2160]) < 1.5);
        let gl = Capabilities { gl: true, ..caps };
        assert_eq!(gl.scale_limit([1280, 720]), 1.);
        let mut d = DisplaySettings {
            render_scale: Some(2.),
            ..Default::default()
        };
        d.quality.scale_range = [0.5, 2.];
        for key in ["preset", "aa", "preset", "shadow"] {
            change(key, &mut d, &DisplayStatus::default(), false);
            assert_eq!(d.render_scale, Some(2.));
            assert_eq!(d.quality.scale_range, [0.5, 2.]);
            assert!(d.validate_submission(true).is_ok());
        }
    }

    #[test]
    fn shake_saves_without_trial() -> Result<(), Error> {
        for browser in [false, true] {
            let mut ui = Ui::default();
            let mut page = Video::build(&mut ui, THEME, browser, false)?;
            let mut live = DisplaySettings::default();
            let mut shell = ShellRequests::default();
            let status = DisplayStatus::default();
            page.frame(&mut ui, &mut live, &status, &mut shell);
            ui.layout([1280, 720]);
            ui.focus(ui.node(page.screen, "shake").unwrap());
            ui.input(crate::ui::UiInput::Accept);
            page.frame(&mut ui, &mut live, &status, &mut shell);
            assert_eq!(page.shake, ScreenShake::Full);
            assert!(shell.save_settings && !shell.confirm_display);
            assert_eq!(live, DisplaySettings::default());
        }
        Ok(())
    }

    #[test]
    fn game_confirmation_focuses_back_and_disables_revert() -> Result<(), Error> {
        let mut ui = Ui::default();
        let mut page = Video::build(&mut ui, THEME, false, false)?;
        let mut live = DisplaySettings::default();
        let mut shell = ShellRequests::default();
        let mut status = DisplayStatus::default();
        page.frame(&mut ui, &mut live, &status, &mut shell);
        ui.layout([1280, 720]);
        page.game_trial = true;
        page.deferred = true;
        status.confirm_remaining = Some(std::time::Duration::from_secs(15));
        page.frame(&mut ui, &mut live, &status, &mut shell);
        ui.layout([1280, 720]);
        for target in [None, Some("revert"), Some("apply")] {
            if let Some(key) = target {
                ui.focus(ui.node(page.screen, key).unwrap());
            }
            ui.input(crate::ui::UiInput::Accept);
            assert_eq!(
                ui.action_name(ui.actions().last().unwrap().name),
                Some("video.back")
            );
            ui.clear_actions();
        }
        ui.input(crate::ui::UiInput::Accept);
        assert!(!page.frame(&mut ui, &mut live, &status, &mut shell));
        assert!(!shell.revert_display && !shell.confirm_display);
        Ok(())
    }

    #[test]
    fn video_waits_for_the_new_frame_and_retries_failed_saves() -> Result<(), Error> {
        use crate::{shell::DisplayApplied, ui::UiInput};
        let mut ui = Ui::default();
        let mut page = Video::build(&mut ui, THEME, false, false)?;
        let mut live = DisplaySettings::default();
        let mut shell = ShellRequests::default();
        let mut status = DisplayStatus::default();
        page.frame(&mut ui, &mut live, &status, &mut shell);
        ui.layout([1280, 720]);
        ui.focus(ui.node(page.screen, "apply").unwrap());
        ui.input(UiInput::Accept);
        status.confirm_remaining = Some(std::time::Duration::from_secs(15));
        status.applied = Some(DisplayApplied {
            window_mode: WindowMode::Windowed,
            monitor: None,
            mode: None,
            framebuffer: [1280, 720],
            present_mode: PresentMode::Fifo,
            render_scale: 1.,
            presented: true,
            fallback: None,
        });
        page.deferred = true;
        page.frame(&mut ui, &mut live, &status, &mut shell);
        assert!(!shell.confirm_display);
        page.deferred = false;
        status.applied.as_mut().unwrap().presented = false;
        page.frame(&mut ui, &mut live, &status, &mut shell);
        assert!(!shell.confirm_display);
        status.confirm_remaining = None;
        page.save_failed = true;
        page.frame(&mut ui, &mut live, &status, &mut shell);
        assert!(shell.save_settings);
        Ok(())
    }

    #[test]
    fn video_does_not_cancel_a_trial_on_one_incomplete_output_list() -> Result<(), Error> {
        let mut ui = Ui::default();
        let mut page = Video::build(&mut ui, THEME, false, false)?;
        let mut live = DisplaySettings {
            monitor: Some(1),
            monitor_name: Some("trial".into()),
            ..Default::default()
        };
        let mut status = DisplayStatus {
            outputs: vec![
                DisplayOutput::default(),
                DisplayOutput {
                    name: Some("trial".into()),
                    ..Default::default()
                },
            ],
            ..Default::default()
        };
        let mut shell = ShellRequests::default();
        page.frame(&mut ui, &mut live, &status, &mut shell);
        status.confirm_remaining = Some(std::time::Duration::from_secs(4));
        status.outputs.pop();
        ui.layout([1280, 720]);
        ui.focus(ui.node(page.screen, "apply").unwrap());
        ui.input(crate::ui::UiInput::Accept);
        page.frame(&mut ui, &mut live, &status, &mut shell);
        assert!(!shell.revert_display);
        assert_eq!(live.monitor, Some(1));
        Ok(())
    }

    #[test]
    fn video_recovery_retries_only_on_explicit_action() -> Result<(), Error> {
        let mut ui = Ui::default();
        let mut page = Video::build(&mut ui, THEME, false, false)?;
        let mut live = DisplaySettings::default();
        let status = DisplayStatus {
            error: Some("Renderer restore failed".into()),
            ..Default::default()
        };
        page.recovering = true;
        page.save_failed = true;
        for key in ["apply", "reset"] {
            let mut shell = ShellRequests::default();
            page.frame(&mut ui, &mut live, &status, &mut shell);
            assert!(!shell.revert_display);
            ui.layout([1280, 720]);
            ui.focus(ui.node(page.screen, key).unwrap());
            ui.input(crate::ui::UiInput::Accept);
            page.frame(&mut ui, &mut live, &status, &mut shell);
            assert!(shell.revert_display);
            assert!(!shell.confirm_display && !shell.save_settings);
            ui.clear_actions();
        }
        Ok(())
    }

    #[test]
    fn mobile_and_compositor_restrictions_follow_the_host() -> Result<(), Error> {
        let mut ui = Ui::default();
        let page = Video::build_for(&mut ui, THEME, false, true, false)?;
        for key in ["window", "monitor", "resolution"] {
            assert!(!page.rows.iter().any(|r| r.key == key));
        }
        for key in ["sync", "background", "latency", "cap"] {
            assert!(page.rows.iter().any(|r| r.key == key));
        }
        let mut status = DisplayStatus {
            placement: true,
            exclusive: true,
            outputs: vec![DisplayOutput {
                size: [1280, 800],
                modes: vec![Resolution {
                    width: 1280,
                    height: 800,
                    refresh_millihz: Some(60000),
                }],
                ..Default::default()
            }],
            ..Default::default()
        };
        assert!(handheld_managed(&status));
        status.outputs[0].modes.push(Resolution {
            width: 1024,
            height: 720,
            refresh_millihz: None,
        });
        assert!(!handheld_managed(&status));
        status.placement = false;
        assert!(handheld_managed(&status));
        Ok(())
    }

    #[test]
    fn focused_resolution_recovers_when_the_output_loses_usable_modes() -> Result<(), Error> {
        use crate::ui::UiInput;
        let mut ui = Ui::default();
        let mut page = Video::build(&mut ui, THEME, false, false)?;
        let mut s = DisplayStatus {
            placement: true,
            exclusive: true,
            outputs: vec![DisplayOutput {
                size: [1280, 800],
                modes: vec![Resolution {
                    width: 1280,
                    height: 720,
                    refresh_millihz: Some(60000),
                }],
                ..Default::default()
            }],
            ..Default::default()
        };
        let mut live = DisplaySettings {
            window_mode: WindowMode::Windowed,
            ..Default::default()
        };
        let mut shell = ShellRequests::default();
        page.frame(&mut ui, &mut live, &s, &mut shell);
        ui.layout([1280, 720]);
        ui.focus(ui.node(page.screen, "resolution").unwrap());
        s.outputs[0].size = [800, 600];
        s.error = Some("Display rejected".into());
        page.save_failed = true;
        page.hdr_msaa = false;
        page.frame(&mut ui, &mut live, &s, &mut shell);
        assert_eq!(ui.model().text(page.status), Some("Display rejected"));
        for key in ["aa", "resolution"] {
            let row = page.rows.iter().find(|r| r.key == key).unwrap();
            assert_eq!(ui.model().bool(row.enabled), Some(false));
        }
        ui.layout([1280, 720]);
        ui.recover_focus(page.screen);
        ui.input(UiInput::Accept);
        assert_eq!(ui.action_name(ui.actions()[0].name), Some("video.sync"));
        Ok(())
    }

    #[test]
    fn applying_auto_and_borderless_can_replace_missing_choices() -> Result<(), Error> {
        let status = DisplayStatus {
            placement: true,
            outputs: vec![DisplayOutput::default()],
            ..Default::default()
        };
        for (key, monitor, mode) in [
            ("monitor", None, WindowMode::Exclusive),
            ("monitor", None, WindowMode::Windowed),
            ("window", Some(1), WindowMode::Borderless),
            ("reset", None, WindowMode::Borderless),
        ] {
            let mut live = DisplaySettings::default();
            if mode == WindowMode::Windowed {
                live.window_mode = mode;
                live.resolution = Some(Resolution::default());
            } else if key != "reset" {
                live.resolution = None;
            }
            let chosen = DisplaySettings {
                monitor: Some(1),
                monitor_name: Some("Desk".into()),
                window_mode: if mode == WindowMode::Windowed {
                    mode
                } else {
                    WindowMode::Exclusive
                },
                ..live.clone()
            };
            let session = WindowSession::open("game", &chosen, &live);
            let mut ui = Ui::default();
            let mut page = Video::build(&mut ui, THEME, false, false)?;
            let mut shell = ShellRequests::default();
            page.frame(&mut ui, &mut live, &status, &mut shell);
            for action in [key, key, "apply"] {
                ui.layout([1280, 720]);
                ui.focus(ui.node(page.screen, action).unwrap());
                ui.input(crate::ui::UiInput::Accept);
                page.frame(&mut ui, &mut live, &status, &mut shell);
                ui.clear_actions();
            }
            assert!(shell.save_settings);
            let saved = session.borrow().confirmed.chosen_display(&live);
            assert_eq!((saved.monitor, saved.window_mode), (monitor, mode));
            assert_eq!(saved.resolution, chosen.resolution);
        }
        Ok(())
    }

    #[test]
    fn video_hotplug_moves_focus_to_nearest_enabled_row() -> Result<(), Error> {
        use crate::ui::UiInput;
        let mut ui = Ui::default();
        let mut page = Video::build(&mut ui, THEME, false, false)?;
        let mut s = DisplayStatus {
            placement: true,
            exclusive: true,
            outputs: vec![DisplayOutput::default(); 2],
            ..Default::default()
        };
        let mut live = DisplaySettings::default();
        let mut shell = ShellRequests::default();
        page.frame(&mut ui, &mut live, &s, &mut shell);
        ui.layout([1280, 720]);
        ui.focus(ui.node(page.screen, "monitor").unwrap());
        s.outputs.pop();
        page.frame(&mut ui, &mut live, &s, &mut shell);
        ui.layout([1280, 720]);
        ui.recover_focus(page.screen);
        ui.input(UiInput::Accept);
        assert_eq!(ui.action_name(ui.actions()[0].name), Some("video.window"));
        Ok(())
    }

    #[test]
    fn video_no_scene_opens_on_enabled_frame_cap() -> Result<(), Error> {
        use crate::ui::UiInput;
        let mut ui = Ui::default();
        let mut page = Video::build(&mut ui, THEME, false, false)?;
        page.scene = false;
        page.frame(
            &mut ui,
            &mut DisplaySettings::default(),
            &DisplayStatus::default(),
            &mut ShellRequests::default(),
        );
        ui.layout([1280, 720]);
        ui.input(UiInput::Accept);
        assert_eq!(ui.action_name(ui.actions()[0].name), Some("video.cap"));
        Ok(())
    }

    #[test]
    fn browser_omits_native_controls() -> Result<(), Error> {
        let mut ui = Ui::default();
        let mut page = Video::build(&mut ui, THEME, true, true)?;
        page.frame(
            &mut ui,
            &mut DisplaySettings::default(),
            &DisplayStatus::default(),
            &mut ShellRequests::default(),
        );
        ui.layout([1280, 720]);
        for key in [
            "window",
            "monitor",
            "resolution",
            "sync",
            "latency",
            "background",
        ] {
            assert!(ui.node(page.screen, key).is_none());
        }
        for key in ["aa", "ssgi"] {
            assert!(
                !label(
                    key,
                    &DisplaySettings::default(),
                    &DisplayStatus::default(),
                    true,
                    false
                )
                .1
            );
        }
        Ok(())
    }

    #[test]
    fn the_scale_row_shows_what_a_phone_draws() {
        let mut display = DisplaySettings::default();
        display.set_preset(QualityPreset::Mobile);
        let status = DisplayStatus::default();
        let shown = |d: &DisplaySettings, gl, large| label("scale", d, &status, gl, large).0;
        assert!(shown(&display, false, true).ends_with("Auto  70%"));
        display.render_scale = Some(0.85);
        assert!(shown(&display, false, true).contains("85%"));
        assert!(shown(&display, false, false).contains("70%"));
        assert!(shown(&display, true, false).contains("70%"), "WebGL2");
    }

    #[test]
    fn keyboard_tab_and_pad_direction_reach_each_control() -> Result<(), Error> {
        let mut ui = Ui::default();
        let mut page = Video::build(&mut ui, THEME, false, false)?;
        let o = DisplayOutput {
            modes: vec![Resolution::default()],
            ..Default::default()
        };
        let s = DisplayStatus {
            outputs: vec![o.clone(), o],
            exclusive: true,
            placement: true,
            ..Default::default()
        };
        let mut live = DisplaySettings {
            window_mode: WindowMode::Exclusive,
            ..Default::default()
        };
        page.frame(&mut ui, &mut live, &s, &mut ShellRequests::default());
        use crate::input::{Input, PadSnapshot};
        use winit::keyboard::KeyCode;
        let mut input = Input::default();
        input.load_actions(&DataPath::from_bytes("video-input.json",br#"{"contexts":{"menu":{"actions":{
            "ui_tab_next":{"kind":"button","bindings":[{"device":"keyboard_mouse","control":"Tab"}]},
            "ui_accept":{"kind":"button","bindings":[{"device":"keyboard_mouse","control":"Enter"},{"device":"gamepad","control":"South"}]},
            "ui_left":{"kind":"button","bindings":[{"device":"gamepad","control":"DPadLeft"}]},
            "ui_right":{"kind":"button","bindings":[{"device":"gamepad","control":"DPadRight"}]},
            "ui_up":{"kind":"button","bindings":[{"device":"gamepad","control":"DPadUp"}]},
            "ui_down":{"kind":"button","bindings":[{"device":"gamepad","control":"DPadDown"}]}
        }}}}"#.to_vec(),0))?;
        let menu = MenuActions::new(&input);
        let mut press = |ui: &mut Ui, tab: bool, button: usize| {
            for held in [true, false] {
                if tab {
                    input.queue_key(
                        if button == 0 {
                            KeyCode::Enter
                        } else {
                            KeyCode::Tab
                        },
                        held,
                    );
                } else {
                    let mut pad = PadSnapshot::default();
                    pad.buttons[button] = held;
                    input.replay_pad_snapshots(&[Some(pad)]);
                }
                input.sample(Default::default());
                menu.dispatch(&input, ui);
            }
        };
        for size in [[1280, 720], [2560, 1440]] {
            ui.layout(size);
            let keys: Vec<_> = DISPLAY
                .iter()
                .chain(GRAPHICS)
                .copied()
                .chain(["apply", "revert", "reset", "back"])
                .collect();
            for &key in &keys {
                let rect = ui.node_rect(ui.node(page.screen, key).unwrap()).unwrap();
                assert!(
                    rect.min.x >= 0.
                        && rect.min.y >= 0.
                        && rect.min.x + rect.size.x <= size[0] as f32
                        && rect.min.y + rect.size.y <= size[1] as f32,
                    "{key}: {rect:?}"
                );
            }
            for tab in [true, false] {
                let mut visited = std::collections::BTreeSet::new();
                let mut stack = vec!["preset".to_string()];
                while let Some(key) = stack.pop() {
                    if !visited.insert(key.clone()) {
                        continue;
                    }
                    for direction in 12..=15 {
                        ui.focus(ui.node(page.screen, &key).unwrap());
                        press(&mut ui, tab, direction);
                        press(&mut ui, tab, 0);
                        let action = ui.action_name(ui.actions().last().unwrap().name).unwrap();
                        stack.push(action.strip_prefix("video.").unwrap().to_owned());
                        ui.clear_actions();
                    }
                }
                for &key in &keys {
                    assert!(visited.contains(key), "{key} tab={tab} {visited:?}");
                }
            }
        }
        Ok(())
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn video_supersampling_resizes_targets_without_steady_growth() -> Result<(), Error> {
        use crate::{
            app::{Game, PresentCx, SimCx},
            headless::{Gpu, Headless, HeadlessConfig},
        };
        struct Probe(f32);
        impl Game for Probe {
            fn simulate(&mut self, _: &mut SimCx<'_>) {}
            fn present(&mut self, _: &mut PresentCx<'_>) {}
            fn ui(&mut self, cx: &mut UiCx<'_>) {
                cx.settings.display.render_scale = Some(self.0);
            }
        }
        let mut client = Headless::new(
            HeadlessConfig {
                size: [320, 180],
                gpu: Gpu::Lavapipe,
                ..Default::default()
            },
            |cx| {
                Video::load(cx, THEME)?;
                cx.settings.display.quality.scale_range = [0.5, 2.];
                Ok(Probe(0.5))
            },
        )?;
        let mut measure = |scale| {
            client.game().0 = scale;
            client.step(3);
            client.wait_gpu()?;
            let before = client.gpu_memory(0).unwrap().allocated_bytes;

            client.step(4);
            client.wait_gpu()?;
            let timings = client.render_timings()?;
            let after = client.gpu_memory(0).unwrap().allocated_bytes;
            assert!(
                after <= before + (1 << 20),
                "steady GPU use grew from {before} to {after}"
            );
            assert!(timings.iter().all(|(_, ms)| ms.is_finite() && *ms >= 0.));
            Ok::<_, Error>(after)
        };
        let small = measure(0.5)?;
        let large = measure(2.)?;
        assert!(
            large > small && large - small < 128 << 20,
            "target allocations {small} to {large}"
        );
        assert!(measure(0.5)? <= small + (1 << 20));
        Ok(())
    }

    #[test]
    #[ignore = "manual GPU captures"]
    fn capture_video() -> Result<(), Error> {
        use crate::{
            app::{Game, PresentCx, SimCx},
            headless::{Gpu, Headless, HeadlessConfig},
        };
        struct Demo(Video);
        impl Game for Demo {
            fn simulate(&mut self, _: &mut SimCx<'_>) {}
            fn present(&mut self, _: &mut PresentCx<'_>) {}
            fn ui(&mut self, cx: &mut UiCx<'_>) {
                let status = DisplayStatus {
                    exclusive: true,
                    placement: true,
                    outputs: vec![DisplayOutput {
                        name: Some("DisplayPort".into()),
                        size: [2560, 1440],
                        refresh_millihz: Some(144000),
                        modes: vec![Resolution::default()],
                        ..Default::default()
                    }],
                    ..Default::default()
                };
                self.0
                    .frame(cx.ui, &mut cx.settings.display, &status, cx.shell);
            }
        }
        for size in [[1280, 720], [2560, 1440]] {
            let mut client = Headless::new(
                HeadlessConfig {
                    gpu: Gpu::Lavapipe,
                    size,
                    ..Default::default()
                },
                |cx| {
                    cx.ui.load_font(&DataPath::from_bytes(
                        "Inter.ttf",
                        include_bytes!("../examples/assets/Inter-Regular.ttf").to_vec(),
                        0,
                    ))?;
                    Ok(Demo(Video::load(cx, THEME)?))
                },
            )?;
            client.step(3);
            client
                .try_screenshot()?
                .save_png(format!("../../.scratch/video-{}x{}.png", size[0], size[1]))?;
        }
        Ok(())
    }
}
