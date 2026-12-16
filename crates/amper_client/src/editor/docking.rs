//! Dock sizing, scale and saved panel layout.
use super::*;
use std::path::PathBuf;

#[derive(Default)]
pub(super) struct Docks {
    path: Option<PathBuf>,
    percent: u32,
    pub(super) os: f32,
    widths: [f32; 2],
    bottom: f32,
    pub(super) drag: Option<usize>,
    pub(super) captured: bool,
}

impl Editor {
    /// Restore dock sizes and scale from a file, retaining defaults for missing or unreadable
    /// values.
    pub fn load_layout(&mut self, path: PathBuf) {
        self.docks = Docks::load(path);
    }
    /// Resolve splitter capture before computing projection and pointer rays.
    pub fn prepare_docks(&mut self, cx: &PresentCx<'_>, pointer: ActionId) {
        let scale = self.dock_scale(cx.size);
        let dev = cx.editor_input.as_ref();
        let cursor = dev
            .map_or_else(|| cx.input.cursor_pixels(), |v| v.cursor)
            .map(|p| p / scale);
        let input = dev.map_or(cx.input.state(), |v| &v.actions).get(pointer);
        self.docks.captured = self.splitters(
            Vec2::new(cx.size[0] as f32, cx.size[1] as f32) / scale,
            cursor,
            input.edges.pressed > 0,
            input.held,
        );
    }
    /// Set the operating system scale used for automatic dock sizing.
    pub fn display_scale(&mut self, scale: f32) {
        self.docks.os = scale;
    }
    /// Format the requested dock scale and show the fitted percentage when space reduces it.
    pub fn scale_label(&self) -> String {
        if self.dock_scale > 0. && self.dock_scale + 0.005 < self.docks.scale() {
            let target = if self.docks.percent == 0 {
                "Auto".into()
            } else {
                format!("{}%", self.docks.percent)
            };
            return format!("{target} · fit {:.0}%", self.dock_scale * 100.);
        }
        match self.docks.percent {
            0 => "Editor scale  Auto".into(),
            v => format!("Editor scale  {v}%"),
        }
    }
    /// Advance to the next scale preset, cycling through automatic sizing and 75–200% in
    /// 25-point increments. Try to save the layout if a path is configured.
    pub fn cycle_scale(&mut self) {
        self.docks.percent = match self.docks.percent {
            0 => 75,
            200.. => 0,
            v => (v / 25 + 1) * 25,
        };
        self.save_layout();
    }
    fn save_layout(&mut self) {
        if let Err(e) = self.docks.save() {
            self.status = e.to_string();
        }
    }
    pub(super) fn dock_sides(&self, width: f32) -> [f32; 2] {
        let mut sides = self.docks.sides(width);
        if self.inspector.keying || self.panels.iter().any(|p| p.debugger_remote().is_some()) {
            let base = self.docks.sides(0.);
            let extra = (sides[0] - base[0]) + (sides[1] - base[1]);
            let min = if self.panels.iter().any(|p| p.debugger_remote().is_some()) {
                730.
            } else {
                616.
            };
            let room = (width - base[0] - base[1] - min).max(0.);
            if extra > room {
                for i in 0..2 {
                    sides[i] = base[i] + (sides[i] - base[i]) * room / extra;
                }
            }
        }
        sides
    }
    pub(super) fn splitters(
        &mut self,
        size: Vec2,
        cursor: Option<Vec2>,
        pressed: bool,
        held: bool,
    ) -> bool {
        let [left, right] = self.dock_sides(size.x);
        let bottom = self
            .panels
            .iter()
            .filter(|p| matches!(p.dock(), Dock::Bottom))
            .map(|p| self.docks.extent(p, size.y))
            .sum::<f32>();
        if let Some(p) = cursor {
            if pressed {
                self.docks.drag = if (p.x - left).abs() < 5. {
                    Some(0)
                } else if (size.x - right - p.x).abs() < 5. {
                    Some(1)
                } else if p.x > left
                    && p.x < size.x - right
                    && (size.y - bottom - p.y).abs() < 5.
                    && !self.panels.iter().any(|p| p.debugger_remote().is_some())
                    && self.panels.iter().any(|p| p.asset_grid_height().is_some())
                {
                    Some(2)
                } else {
                    None
                };
            }
            match self.docks.drag {
                Some(0) => {
                    self.docks.widths[0] =
                        p.x.clamp(sidebar::EDGE, (size.x * 0.36).max(WIDTH + 14.))
                }
                Some(1) => {
                    self.docks.widths[1] =
                        (size.x - p.x).clamp(WIDTH + 14., (size.x * 0.36).max(WIDTH + 14.))
                }
                Some(2) => {
                    self.docks.bottom = (size.y - p.y - bottom + self.docks.browser(size.y))
                        .clamp(150., size.y * 0.5)
                }
                _ => {}
            }
        }
        let active = self.docks.drag.is_some();
        if !held && self.docks.drag.take().is_some() {
            self.save_layout();
        }
        active
    }
}

impl Docks {
    fn load(path: PathBuf) -> Self {
        let mut d = Self {
            path: Some(path.clone()),
            ..Default::default()
        };
        if let Ok(text) = std::fs::read_to_string(path) {
            for line in text.lines() {
                let Some((key, value)) = line.split_once('=') else {
                    continue;
                };
                let Ok(n) = value.parse::<u32>() else {
                    continue;
                };
                match key {
                    "scale" if (75..=200).contains(&n) => d.percent = n,
                    "left" => d.widths[0] = n as f32,
                    "right" => d.widths[1] = n as f32,
                    "assets" => d.bottom = n as f32,
                    _ => {}
                }
            }
        }
        d
    }
    fn save(&self) -> io::Result<()> {
        if let Some(path) = &self.path {
            let bytes = format!(
                "assets={:.0}\nleft={:.0}\nright={:.0}\nscale={}\n",
                self.bottom, self.widths[0], self.widths[1], self.percent
            );
            #[cfg(not(target_arch = "wasm32"))]
            amper_edit::replace_file(path, |f| std::io::Write::write_all(f, bytes.as_bytes()))?;
            #[cfg(target_arch = "wasm32")]
            std::fs::write(path, bytes)?;
        }
        Ok(())
    }
    pub(super) fn scale(&self) -> f32 {
        if self.percent == 0 {
            if self.os > 0. { self.os } else { 1. }
        } else {
            self.percent as f32 / 100.
        }
    }
    pub(super) fn sides(&self, w: f32) -> [f32; 2] {
        [
            self.widths[0].min(w * 0.36).max(sidebar::EDGE),
            self.widths[1]
                .min((w * 0.36).max(WIDTH + 14.))
                .max(WIDTH + 14.),
        ]
    }
    fn browser(&self, h: f32) -> f32 {
        if self.bottom == 0. {
            156.
        } else {
            self.bottom.min(h * 0.5).max(150.)
        }
    }
    pub(super) fn extent(&self, panel: &Panel, h: f32) -> f32 {
        let e = panel.extent();
        if let Some(base) = panel.asset_grid_height() {
            // Narrow prefab rows start at 196 and need room for a heading and a value.
            let min_height = if panel.inspects_resource() {
                206.
            } else {
                248.
            };
            let preview = (e - base).min((h - 456.).max(min_height));
            preview + self.browser(h).min((h - 300. - preview).max(156.))
        } else {
            e
        }
    }
}

// Keep text at the theme size while expanding the space between controls.
pub(super) fn widen(frame: &mut DevOverlay, origin: f32, ratio: f32) {
    if ratio == 1. {
        return;
    }
    let map = |p: &mut Vec2| p.x = origin + (p.x - origin) * ratio;
    for r in frame
        .panels
        .iter_mut()
        .chain(frame.images.iter_mut().map(|v| &mut v.0))
    {
        map(&mut r.min);
        if r.size.x != r.size.y || r.size.x > 100. {
            r.size.x *= ratio;
        }
    }
    for (a, b, _, _) in &mut frame.lines {
        map(a);
        map(b);
    }
    for (p, _, _) in &mut frame.labels {
        map(p);
    }
    for (p, _, _, w) in &mut frame.fitted_values {
        map(p);
        *w *= ratio;
    }
}

pub(super) fn ring(images: &mut Vec<(Rect, String)>, r: Rect) {
    let Vec2 { x: w, y: h } = r.size;
    for (x, y, width, height) in [
        (0., 0., w, 2.),
        (0., h - 2., w, 2.),
        (0., 0., 2., h),
        (w - 2., 0., 2., h),
    ] {
        images.push((
            Rect::new(r.min + Vec2::new(x, y), Vec2::new(width, height)),
            "inspector/rgba/63c8ffff".into(),
        ));
    }
}

// Intersect a parametric segment with each pair of parallel viewport edges.
pub(super) fn clip_line(a: Vec2, b: Vec2, min: Vec2, max: Vec2) -> Option<(Vec2, Vec2)> {
    let d = b - a;
    let (mut lo, mut hi) = (0_f32, 1_f32);
    for i in 0..2 {
        if d[i] == 0. {
            if !(min[i]..=max[i]).contains(&a[i]) {
                return None;
            }
        } else {
            let t = (min[i] - a[i]) / d[i];
            let u = (max[i] - a[i]) / d[i];
            lo = lo.max(t.min(u));
            hi = hi.min(t.max(u));
        }
    }
    (lo <= hi).then(|| (a + d * lo, a + d * hi))
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn scale_and_splitters_round_trip() {
        let path = std::env::temp_dir().join(format!("amper-docks-{}", std::process::id()));
        let mut editor = Editor {
            fit_docks: true,
            ..Default::default()
        };
        editor.load_layout(path.clone());
        editor.display_scale(2.);
        let area = editor.viewport_bounds([2880, 1800]);
        assert_eq!(area.x, sidebar::EDGE * 2.);
        let size = Vec2::new(1440., 900.);
        for (start, end) in [(sidebar::EDGE, 405.), (1440. - WIDTH - 14., 1000.)] {
            for (x, pressed, held) in [(start, true, true), (end, false, true), (end, false, false)]
            {
                assert!(editor.splitters(size, Some(Vec2::new(x, 340.)), pressed, held));
            }
        }
        editor.cycle_scale();
        let saved = Docks::load(path.clone());
        std::fs::remove_file(path).unwrap();
        editor.property_keys(true);
        editor.docks.widths = [600., 600.];
        for width in [1260., 1440., 1920.] {
            assert!(width - editor.dock_sides(width).iter().sum::<f32>() >= 615.);
        }
        assert_eq!(saved.scale(), 0.75);
        assert_eq!(saved.sides(1440.), [405., 440.]);
        assert!(saved.sides(1100.).iter().all(|x| (x - 396.).abs() < 0.001));
    }
}
