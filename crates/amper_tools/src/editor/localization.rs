use super::*;
use amper_ui::{StringTable, pseudo_localize};
use std::path::PathBuf;

#[derive(Default, Clone)]
pub(super) struct Input(std::rc::Rc<std::cell::RefCell<Option<(amper_ui::PanelDraft, Rect)>>>);
impl Input {
    // The engine calls dev_key before NativeIme. During composition even Enter
    // and Escape belong to the IME, never to the row's save/cancel shortcuts.
    pub(super) fn route(&self, key: PhysicalKey) -> Option<bool> {
        let input = self.0.borrow();
        let (draft, _) = input.as_ref()?;
        Some(
            matches!(key, PhysicalKey::Code(Enter | NumpadEnter | Escape))
                && !draft.lock().unwrap().composing,
        )
    }
    fn focus(&self, draft: Option<&amper_ui::PanelDraft>, area: Rect) {
        *self.0.borrow_mut() = draft.map(|d| (d.clone(), area));
    }
    pub(super) fn sync(&self, ui: &mut amper_ui::Ui) {
        ui.panel_edit(self.0.borrow().clone());
    }
}
pub(super) struct Localization {
    pub(super) input: Input,
    path: PathBuf,
    original: Vec<u8>,
    table: StringTable,
    locales: Vec<String>,
    locale: usize,
    first: usize,
    edit: Option<String>,
    draft: amper_ui::PanelDraft,
    status: String,
    collapsed: bool,
}
impl Localization {
    pub(super) fn open(path: PathBuf) -> Result<Self, Error> {
        let original = std::fs::read(&path)?;
        let table: StringTable = serde_json::from_slice(&original)?;
        let locales = table
            .0
            .values()
            .flat_map(|row| row.keys().cloned())
            .chain(["en".into()])
            .collect::<BTreeSet<_>>()
            .into_iter()
            .collect();
        Ok(Self {
            path,
            original,
            table,
            locales,
            locale: 0,
            first: 0,
            edit: None,
            draft: Default::default(),
            input: Default::default(),
            status: String::new(),
            collapsed: false,
        })
    }
    fn row_at(
        &self,
        y: f32,
        count: usize,
    ) -> Option<(&String, &std::collections::BTreeMap<String, String>)> {
        if y < 34. || self.collapsed {
            return None;
        }
        self.table
            .0
            .iter()
            .skip(self.first)
            .take(count)
            .nth(((y - 34.) / 27.) as usize)
    }
    fn commit(&mut self, id: &str, value: String) -> Result<(), Error> {
        let mut table = self.table.clone();
        table
            .0
            .entry(id.into())
            .or_default()
            .insert(self.locales[self.locale].clone(), value);
        let mut bytes = serde_json::to_vec_pretty(&table)?;
        bytes.push(b'\n');
        amper_edit::save_if_unchanged(&self.path, &self.original, &bytes)?;
        self.table = table;
        self.original = bytes;
        Ok(())
    }
}
impl EditorPanel<PanelCx<'_>> for Localization {
    fn unsaved(&self) -> bool {
        self.edit.as_ref().is_some_and(|id| {
            let draft = self.draft.lock().unwrap();
            draft.composing
                || self.table.0[id].get(&self.locales[self.locale]) != Some(&draft.value)
        })
    }
    fn save_resource(
        &mut self,
        _: &mut dyn SceneAdapter,
        _: &mut amper_edit::History,
    ) -> std::io::Result<()> {
        if let Some(id) = self.edit.clone() {
            let draft = self.draft.lock().unwrap().clone();
            if draft.composing {
                return Err(std::io::Error::other(
                    "Finish composing the translation before saving",
                ));
            }
            if self.unsaved() {
                self.commit(&id, draft.value)
                    .map_err(|e| std::io::Error::other(e.to_string()))?;
            }
            self.edit = None;
            self.input.focus(None, Rect::default());
            self.status = "Saved".into();
        }
        Ok(())
    }
    fn dock(&self) -> Dock {
        Dock::Bottom
    }
    fn extent(&self) -> f32 {
        if self.collapsed { 34. } else { 176. }
    }
    fn show(&mut self, cx: &mut PanelCx<'_>, b: Bounds) {
        let origin = Vec2::new(b.x, b.y);
        let panel = Rect::new(origin, Vec2::new(b.width, b.height));
        cx.frame.panels.push(panel);
        let mouse = cx.cursor.filter(|&p| panel.contains(p)).map(|p| p - origin);
        let column = b.width * 0.31;
        let count = ((b.height - 34.) / 27.).floor().max(0.) as usize;
        let was_editing = self.edit.is_some();
        if self.edit.is_none() {
            let change = cx
                .editor
                .dock_control(
                    "translations",
                    "Change translation language".into(),
                    self.locales[self.locale].clone(),
                    true,
                )
                .is_some();
            if change {
                self.locale = (self.locale + 1) % self.locales.len();
            }
            let mut activate = None;
            for key in cx.keys.iter().filter(|k| k.pressed) {
                match key.physical {
                    PhysicalKey::Code(ArrowDown) => {
                        self.first = (self.first + 1).min(self.table.0.len().saturating_sub(1))
                    }
                    PhysicalKey::Code(ArrowUp) => self.first = self.first.saturating_sub(1),
                    PhysicalKey::Code(ArrowLeft | ArrowRight) => {
                        self.locale = (self.locale + 1) % self.locales.len()
                    }
                    PhysicalKey::Code(Enter | NumpadEnter) => activate = Some(self.first),
                    PhysicalKey::Code(Escape) => *cx.focused = false,
                    _ => {}
                }
            }
            for (i, (id, row)) in self.table.0.iter().enumerate() {
                let lang = &self.locales[self.locale];
                if cx
                    .editor
                    .dock_control(
                        "translations",
                        format!("Translate {id} ({lang})"),
                        row.get(lang).cloned().unwrap_or_default(),
                        true,
                    )
                    .is_some()
                {
                    activate = Some(i);
                }
            }
            if let Some(i) = activate
                && let Some((key, row)) = self.table.0.iter().nth(i)
            {
                self.first = i;
                self.collapsed = false;
                let value = row
                    .get(&self.locales[self.locale])
                    .cloned()
                    .unwrap_or_default();
                self.edit = Some(key.clone());
                self.draft = std::sync::Arc::new(std::sync::Mutex::new(amper_ui::PanelText {
                    display: format!("{value}|"),
                    value,
                    composing: false,
                }));
                self.status.clear();
                *cx.focused = true;
            }
        } else if let Some(id) = self.edit.clone() {
            let active = self.draft.lock().unwrap().clone();
            if !active.composing {
                if let Some(Some(value)) = cx.editor.dock_control(
                    "translations",
                    format!("Draft {id}"),
                    active.value.clone(),
                    false,
                ) {
                    self.draft = std::sync::Arc::new(std::sync::Mutex::new(amper_ui::PanelText {
                        display: format!("{value}|"),
                        value,
                        composing: false,
                    }));
                    *cx.focused = true;
                }
                if cx
                    .editor
                    .dock_control("translations", format!("Save {id}"), String::new(), true)
                    .is_some()
                {
                    let value = self.draft.lock().unwrap().value.clone();
                    match self.commit(&id, value) {
                        Ok(()) => {
                            self.edit = None;
                            self.status = "Saved".into();
                        }
                        Err(e) => self.status = e.to_string(),
                    }
                } else if cx
                    .editor
                    .dock_control("translations", format!("Cancel {id}"), String::new(), true)
                    .is_some()
                {
                    self.edit = None;
                    self.status.clear();
                }
            }
        }
        let opening = self.edit.is_some()
            && cx
                .keys
                .iter()
                .any(|k| k.pressed && matches!(k.physical, PhysicalKey::Code(Enter | NumpadEnter)))
            && !was_editing;
        if let Some(p) = mouse {
            if cx.pressed && self.edit.is_some() {
                // A suspended edit keeps its value but releases keyboard ownership.
                *cx.focused = self.row_at(p.y, count).map(|(id, _)| id) == self.edit.as_ref();
            } else if cx.pressed {
                if p.y < 34. {
                    if p.x < column {
                        self.collapsed = !self.collapsed
                    } else {
                        self.locale = (self.locale + 1) % self.locales.len();
                    }
                } else if let Some((key, row)) = self.row_at(p.y, count) {
                    let value = row
                        .get(&self.locales[self.locale])
                        .cloned()
                        .unwrap_or_default();
                    self.edit = Some(key.clone());
                    self.draft = std::sync::Arc::new(std::sync::Mutex::new(amper_ui::PanelText {
                        display: format!("{value}|"),
                        value,
                        composing: false,
                    }));
                    self.status.clear();
                    *cx.focused = true;
                }
            }
            if !self.collapsed && count > 0 && cx.wheel != 0. && self.edit.is_none() {
                self.first = self
                    .first
                    .saturating_add_signed(-cx.wheel.signum() as isize)
                    .min(self.table.0.len().saturating_sub(count));
            }
        }
        let mut draft = self.draft.lock().unwrap().clone();
        if !*cx.focused && self.edit.is_some() {
            draft.composing = false;
            draft.display = format!("{}|", draft.value);
            *self.draft.lock().unwrap() = draft.clone();
        }
        for key in cx
            .keys
            .iter()
            .filter(|k| k.pressed && !draft.composing && !opening)
        {
            let Some(id) = &self.edit else { break };
            match key.physical {
                PhysicalKey::Code(Escape) => self.status.clear(),
                PhysicalKey::Code(Enter | NumpadEnter) => {
                    match self.commit(&id.clone(), draft.value.clone()) {
                        Ok(()) => self.status = "Saved".into(),
                        Err(e) => {
                            self.status = e.to_string();
                            continue;
                        }
                    }
                }
                _ => continue,
            }
            self.edit = None;

            *cx.focused = false;
        }
        self.input.focus(None, Rect::default());
        let accent = [0.49, 0.81, 1., 1.];
        let normal = [0.85, 0.89, 0.94, 1.];
        let muted = [0.63, 0.71, 0.79, 1.];
        let mut cell = |x: f32, y: f32, text: String, colour, width: f32| {
            cx.frame.fitted_values.push((
                origin + Vec2::new(x + 12., y),
                text,
                colour,
                (width - 18.).max(1.),
            ))
        };
        cell(
            0.,
            7.,
            format!(
                "{}  Translations   ({})",
                if self.collapsed { "+" } else { "−" },
                self.table.0.len()
            ),
            accent,
            column,
        );
        if self.collapsed {
            return;
        }
        cell(
            column,
            7.,
            format!("{}   ›   Change language", self.locales[self.locale]),
            accent,
            column,
        );
        cell(
            2. * column,
            7.,
            if !self.status.is_empty() {
                self.status.clone()
            } else if self.edit.is_some() {
                if *cx.focused {
                    "Enter saves    Esc cancels".into()
                } else {
                    "Click draft to resume".into()
                }
            } else {
                "Pseudo-localized preview".into()
            },
            muted,
            b.width - 2. * column,
        );
        for (i, (id, row)) in self.table.0.iter().skip(self.first).take(count).enumerate() {
            let y = 34. + 27. * i as f32;
            if i == 0 && *cx.focused && self.edit.is_none() {
                cx.frame.lines.push((
                    origin + Vec2::new(6., y),
                    origin + Vec2::new(6., y + 24.),
                    3.,
                    accent,
                ));
            }
            cx.frame.lines.push((
                origin + Vec2::new(10., y),
                origin + Vec2::new(b.width - 10., y),
                1.,
                [0.24, 0.29, 0.35, 1.],
            ));
            let active = (self.edit.as_ref() == Some(id)).then_some(&draft);
            if active.is_some() && *cx.focused {
                self.input.focus(
                    Some(&self.draft),
                    Rect::new(
                        origin + Vec2::new(column + 12., y + 4.),
                        Vec2::new(column - 18., 22.),
                    ),
                );
            }
            let value = active
                .map(|v| &v.value)
                .or_else(|| row.get(&self.locales[self.locale]))
                .map_or("", String::as_str);
            cell(0., y + 4., id.clone(), muted, column);
            let (label, ink) = if let Some(active) = active {
                (
                    if *cx.focused {
                        active.display.clone()
                    } else {
                        active.value.clone()
                    },
                    accent,
                )
            } else if value.is_empty() {
                ("Missing".into(), [1., 0.72, 0.35, 1.])
            } else {
                (value.into(), normal)
            };
            cell(column, y + 4., label, ink, column);
            cell(
                column * 2.,
                y + 4.,
                pseudo_localize(value),
                muted,
                b.width - column * 2.,
            );
        }
    }
}
#[test]
fn translation_conflict() -> Result<(), Error> {
    let dir = tempfile::tempdir()?;
    let path = dir.path().join("strings.json");
    std::fs::write(&path, r#"{"play":{"en":"Play"}}"#)?;
    let mut panel = Localization::open(path.clone())?;
    panel.edit = Some("play".into());
    panel.draft.lock().unwrap().value = "Start".into();
    assert!(panel.unsaved());
    panel.commit("play", "Start".into())?;
    assert!(!panel.unsaved());
    assert_eq!(
        Localization::open(path.clone())?.table.0["play"]["en"],
        "Start"
    );
    std::fs::write(&path, "{}")?;
    assert!(panel.commit("play", "Again".into()).is_err());
    assert_eq!(std::fs::read_to_string(path)?, "{}");
    Ok(())
}

/// Exercise the same paragraph API as a game, including fallback and atlas uploads.
pub(super) fn sample(path: &Path) -> Result<(), Error> {
    use amper_client::headless::{Gpu, Headless, HeadlessConfig};
    struct Sample(amper_ui::RichText);
    impl Game for Sample {
        fn simulate(&mut self, _: &mut SimCx<'_>) {}
        fn present(&mut self, _: &mut PresentCx<'_>) {}
        fn ui(&mut self, cx: &mut UiCx<'_>) {
            cx.ui.rich_text(
                &mut self.0,
                Rect::new(Vec2::new(56., 36.), Vec2::new(888., 440.)),
                0.6,
            );
        }
    }
    let mut host = Headless::new(
        HeadlessConfig {
            size: [1000, 512],
            gpu: Gpu::Any,
            ..Default::default()
        },
        |cx| {
            let root = Path::new(env!("CARGO_MANIFEST_DIR"));
            for (name, file) in [
                (
                    "display",
                    "../amper_client/examples/assets/Inter-Regular.ttf",
                ),
                ("ar", "../../tests/golden/ui-kit/fonts/NotoSansArabic.ttf"),
                ("he", "../amper_ui/src/text/fixtures/notosanshebrew.ttf"),
                ("zh", "../amper_ui/src/text/fixtures/notosanssc.ttf"),
                ("emoji", "../amper_ui/src/text/fixtures/notoemoji.ttf"),
            ] {
                cx.ui.load_font_as(name, &DataPath::new(root.join(file)))?;
            }
            cx.ui.set_text_quality(amper_render::Preset::High);
            Ok(Sample(amper_ui::RichText::new(
                "[color=#79ceff][size=22]LANGUAGE PREVIEW[/size][/color]\n[size=94]Welcome[/size] 😀\nسلام    אבג    中文。日本語\n[wave][color=#ffbd66]Hello, traveler![/color][/wave]\n[url=next][size=28]Continue  →[/size][/url]",
                "display",
                46,
            )))
        },
    )?;
    host.step(3);
    host.try_screenshot()?.save_png(path)
}

#[test]
fn translation_focus_and_native_composition() {
    use amper_ui::{ImeEdit, Ui};
    let mut ui = Ui::default();
    let input = Input::default();
    let draft = amper_ui::PanelDraft::default();
    let rect = Rect::new(Vec2::ZERO, Vec2::splat(100.));
    input.focus(Some(&draft), rect);
    input.sync(&mut ui);
    ui.edit(ImeEdit::Commit("One"));
    input.focus(None, rect);
    input.sync(&mut ui);
    assert!(!ui.is_editing());
    assert_eq!(input.route(PhysicalKey::Code(Enter)), None);
    input.focus(Some(&draft), rect);
    input.sync(&mut ui);
    assert_eq!(ui.edit_value().unwrap().0, "One");
    ui.edit(ImeEdit::Preedit("文", Some(3)));
    for key in [Enter, Escape] {
        assert_eq!(input.route(PhysicalKey::Code(key)), Some(false));
    }
    ui.edit(ImeEdit::Preedit("", None));
    ui.edit(ImeEdit::Preedit("中", Some(3)));
    ui.edit(ImeEdit::Commit("中"));
    assert_eq!(draft.lock().unwrap().value, "One中");
    assert_eq!(input.route(PhysicalKey::Code(Enter)), Some(true));
}

#[test]
fn translation_hit_testing_stays_in_the_visible_page() -> Result<(), Error> {
    let dir = tempfile::tempdir()?;
    let path = dir.path().join("strings.json");
    std::fs::write(&path, r#"{"a":{},"b":{},"c":{},"d":{},"e":{},"f":{}}"#)?;
    let mut panel = Localization::open(path)?;
    let count = 5;
    for y in [0., 33., 169., 170., 175.] {
        assert!(panel.row_at(y, count).is_none());
    }
    assert_eq!(panel.row_at(168., count).unwrap().0, "e");
    panel.first = 1;
    let saved = panel.row_at(168., count).unwrap().0.clone();
    assert_eq!(saved, "f");
    panel.edit = Some(saved);
    assert_ne!(
        panel.row_at(170., count).map(|(key, _)| key),
        panel.edit.as_ref()
    );
    assert_eq!(
        panel.row_at(168., count).map(|(key, _)| key),
        panel.edit.as_ref()
    );
    Ok(())
}
