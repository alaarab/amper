use super::*;
type Color = [f32; 4];
pub(super) const BG: Color = [0.023, 0.033, 0.049, 1.];
const PANEL: Color = [0.045, 0.061, 0.084, 1.];
const ACTIVE: Color = [0.049, 0.156, 0.274, 1.];
pub(super) const ACCENT: Color = [0.29, 0.76, 1., 1.];
const TEXT: Color = [0.86, 0.91, 0.98, 1.];
pub(super) const MUTED: Color = [0.5, 0.62, 0.75, 1.];
pub(super) struct Canvas<'a> {
    pub frame: &'a mut DevOverlay,
    pub origin: Vec2,
    pub cursor: Option<Vec2>,
    pub pressed: bool,
}
impl Canvas<'_> {
    pub fn fill(&mut self, x: f32, y: f32, w: f32, h: f32, color: Color) {
        let start = self.origin + Vec2::new(x, y + h / 2.);
        for i in 0..(h / 4.).ceil() as usize {
            let a = start + Vec2::new(2., i as f32 * 4. - h / 2. + 2.);
            self.frame
                .lines
                .push((a, a + Vec2::X * (w - 4.).max(0.), 4., color));
        }
    }
    pub fn text(&mut self, x: f32, y: f32, width: f32, s: &str, color: Color) {
        self.frame.fitted_values.push((
            self.origin + Vec2::new(x, y),
            s.to_owned(),
            color,
            width.max(1.),
        ));
    }
    fn hover(&self, x: f32, y: f32, w: f32, h: f32) -> bool {
        self.cursor.is_some_and(|p| {
            let v = p - self.origin - Vec2::new(x, y);
            v.min_element() >= 0. && v.x < w && v.y < h
        })
    }
    pub fn button(&mut self, x: f32, y: f32, w: f32, name: &str, active: bool) -> bool {
        let hover = self.hover(x, y, w, 28.);
        self.fill(x, y, w, 28., if active || hover { ACTIVE } else { PANEL });
        self.text(
            x + 9.,
            y + 4.,
            w - 16.,
            name,
            if active { ACCENT } else { TEXT },
        );
        hover && self.pressed
    }
}
impl Workspace {
    /// Keep the surrounding docks visible. The overlay renderer draws text last,
    /// so remove underlying text runs that cross the dialog before appending it.
    pub(super) fn composite(&mut self, editor: &mut Editor) {
        let Some((frame, base)) = editor.desktop_overlay() else {
            return;
        };
        let Some((dialog, scale, rect)) = self.overlay.take() else {
            return;
        };
        let ratio = scale / base;
        let lo = rect.min * ratio;
        let hi = (rect.min + rect.size) * ratio;
        let separate = |r: &Rect| {
            r.min.x + r.size.x <= lo.x
                || r.min.x >= hi.x
                || r.min.y + r.size.y <= lo.y
                || r.min.y >= hi.y
        };
        frame.panels.retain(separate);
        frame.images.retain(|(r, _)| separate(r));
        let outside =
            |at: Vec2, w: f32| at.y + 22. < lo.y || at.y > hi.y || at.x + w < lo.x || at.x > hi.x;
        frame
            .labels
            .retain(|(at, s, _)| outside(*at, s.chars().count() as f32 * 10.));
        frame.fitted_values.retain(|(at, _, _, w)| outside(*at, *w));
        frame.lines.extend(
            dialog
                .lines
                .into_iter()
                .map(|(a, b, w, c)| (a * ratio, b * ratio, w * ratio, c)),
        );
        frame.fitted_values.extend(
            dialog
                .fitted_values
                .into_iter()
                .map(|(at, s, c, w)| (at * ratio, s, c, w * ratio)),
        );
    }

    pub(super) fn draw(&mut self, d: &mut Desktop, cx: &mut PresentCx<'_>) {
        let page = self.page.unwrap();
        let size = Vec2::new(cx.size[0] as f32, cx.size[1] as f32);
        let scale = cx
            .display_scale()
            .min(size.x / 510.)
            .min(size.y / 320.)
            .max(0.1);
        let size = size / scale;
        let width = (size.x - 36.).min(730.);
        let visible = (((size.y - 196.) / 34.) as usize).clamp(3, 14);
        let visible = visible.min(self.rows.len().max(3));
        let height = 150. + visible as f32 * 34.;
        let mut frame = DevOverlay::default();
        let (cursor, pressed, wheel) = Editor::modal_input(cx, d.pointer);
        let mut ui = Canvas {
            origin: ((size - Vec2::new(width, height)) * 0.5).round(),
            frame: &mut frame,
            cursor: cursor.map(|p| p / scale),
            pressed,
        };
        ui.fill(0., 0., width, height, BG);
        ui.fill(0., 0., width, 4., ACCENT);
        ui.text(20., 18., width - 140., page.title(), TEXT);
        let close = ui.button(width - 88., 12., 72., "Esc   x", false);
        let editing = self.edit.is_some();
        let value = self.edit.as_ref().unwrap_or(&self.query);
        let placeholder = match page {
            Page::Two => "Local XY layout",
            Page::Files => "Search favourites and file types",
            Page::Settings => "Find settings or select a category",
            Page::Palette => "Type a command or shortcut",
            _ => "Filter results",
        };
        let input = if value.is_empty() && !editing {
            placeholder.to_string()
        } else {
            format!("{value}_")
        };
        ui.fill(16., 52., width - 32., 36., PANEL);
        ui.text(
            28.,
            60.,
            width - 165.,
            &input,
            if value.is_empty() { MUTED } else { TEXT },
        );
        let apply = editing && ui.button(width - 120., 56., 98., "Apply", true);
        let rows = self.matches();
        let start = (self.index / visible) * visible;
        let mut action = None;
        for (i, row) in rows.iter().enumerate().skip(start).take(visible) {
            let y = 100. + (i - start) as f32 * 34.;
            let hover = ui.hover(16., y, width - 32., 32.) && !editing;
            if i == self.index || hover {
                ui.fill(16., y, width - 32., 32., if hover { PANEL } else { ACTIVE });
            }
            ui.text(28., y + 6., width * 0.58 - 34., &row.title, TEXT);
            ui.text(
                width * 0.58,
                y + 6.,
                width * 0.42 - 32.,
                &row.hint,
                if i == self.index { ACCENT } else { MUTED },
            );
            if hover && ui.pressed {
                action = Some(row.op.clone());
            }
        }
        if rows.is_empty() {
            ui.text(
                28.,
                112.,
                width - 52.,
                if page == Page::Import {
                    "Select a file in FileSystem first"
                } else {
                    "No matches"
                },
                MUTED,
            );
        }
        let help = if !self.message.is_empty() {
            self.message.clone()
        } else if editing {
            "Enter   Apply       Ctrl+A   Clear       Esc   Cancel".into()
        } else {
            format!(
                "{} of {}      Up / Down   Navigate       Enter   Select",
                if rows.is_empty() { 0 } else { self.index + 1 },
                rows.len()
            )
        };
        ui.text(24., height - 34., width - 48., &help, ACCENT);
        let count = rows.len();

        if wheel != 0. {
            self.index = self
                .index
                .saturating_add_signed(-wheel.signum() as isize)
                .min(count.saturating_sub(1));
        }
        let rect = Rect::new(ui.origin, Vec2::new(width, height));
        self.overlay = Some((frame, scale, rect));
        if close {
            self.page = None;
            self.edit = None;
        } else if apply {
            self.accept(d);
        } else if let Some(op) = action {
            self.dispatch(d, op);
        }
    }
}
