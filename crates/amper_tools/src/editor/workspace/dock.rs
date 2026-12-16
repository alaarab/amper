//! Keep the catalogue and scene interactive while reviewing imports or history.
use super::*;

pub(super) struct Catalogue {
    pub browser: Panel,
    pub bar: Rc<RefCell<tabs::Bar>>,
}

impl EditorPanel<PanelCx<'_>> for Catalogue {
    fn dock(&self) -> Dock {
        self.browser.dock()
    }
    fn extent(&self) -> f32 {
        self.browser.extent()
    }
    fn asset_grid_height(&self) -> Option<f32> {
        self.browser.asset_grid_height()
    }
    fn inspects_resource(&self) -> bool {
        self.browser.inspects_resource()
    }
    fn unsaved(&self) -> bool {
        self.browser.unsaved()
    }
    fn save_resource(
        &mut self,
        scene: &mut dyn SceneAdapter,
        history: &mut amper_edit::History,
    ) -> std::io::Result<()> {
        self.browser.save_resource(scene, history)
    }
    fn show(&mut self, cx: &mut PanelCx<'_>, mut bounds: Bounds) {
        let mut bar = self.bar.borrow_mut();
        let Some(page) = bar.dock else {
            return self.browser.show(cx, bounds);
        };
        let area = bounds.take(Dock::Right, (bounds.width * 0.45).min(382.));
        let cursor = cx.cursor;
        let inside = cursor.is_some_and(|p| {
            p.x >= area.x
                && p.y >= area.y
                && p.x < area.x + area.width
                && p.y < area.y + area.height
        });
        let mut ui = Canvas {
            frame: cx.frame,
            cursor,
            pressed: cx.pressed,
            origin: Vec2::new(area.x, area.y),
        };
        ui.fill(0., 0., area.width, area.height, BG);
        ui.text(12., 6., area.width - 54., page.title(), window::ACCENT);
        if ui.button(area.width - 36., 1., 32., "x", false) {
            bar.dock = None;
        }
        let limit = ((area.height - 32.) / 30.) as usize;
        if inside && cx.wheel != 0. {
            bar.scroll = bar
                .scroll
                .saturating_add_signed(-cx.wheel.signum() as isize);
        }
        bar.scroll = bar.scroll.min(bar.rows.len().saturating_sub(limit));
        if bar.rows.is_empty() {
            ui.text(12., 42., area.width - 24., "Select an asset", window::MUTED);
        }
        let mut click = None;
        for (i, row) in bar.rows.iter().skip(bar.scroll).take(limit).enumerate() {
            let y = 32. + i as f32 * 30.;
            if ui.button(
                6.,
                y,
                area.width - 12.,
                &format!("{}    {}", row.title, row.hint),
                matches!(row.hint.as_str(), "Current" | "Selected"),
            ) {
                click = Some(row.op.clone());
            }
        }
        if let Some(op) = click {
            bar.request = Some(op);
        }
        drop(bar);
        if inside {
            let state = (cx.pressed, cx.held, cx.wheel);
            cx.cursor = None;
            cx.pressed = false;
            cx.held = false;
            cx.wheel = 0.;
            self.browser.show(cx, bounds);
            (cx.pressed, cx.held, cx.wheel) = state;
            cx.cursor = cursor;
        } else {
            self.browser.show(cx, bounds);
        }
    }
}
