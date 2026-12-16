use super::*;

pub(super) struct Tab {
    pub sources: amper_edit::ParkedPrefabs,
    pub scene: Box<dyn SceneAdapter>,
    pub history: amper_edit::History,
    selection: Vec<String>,
    camera: Camera,
    plane: plane::Plane,
    hidden: BTreeSet<String>,
    locked: BTreeSet<String>,
    pub dirty: bool,
}
impl Workspace {
    pub(super) fn switch(&mut self, d: &mut Desktop, path: &Path) -> Result<(), Error> {
        self.switch_checked(d, path, false)
    }
    pub(super) fn switch_checked(
        &mut self,
        d: &mut Desktop,
        path: &Path,
        discard_resources: bool,
    ) -> Result<(), Error> {
        if path == d.scene.path() {
            return Ok(());
        }
        if d.editor.pending_field()
            || d.editor.transforming()
            || (!discard_resources && d.editor.panels.iter().any(|p| p.unsaved()))
        {
            return Err("Finish editing or save the preview first".into());
        }
        let sources = amper_edit::ParkedPrefabs::capture(d.scene.as_ref(), &d.editor.history)?;
        let next = if let Some(i) = self.tabs.iter().position(|t| t.scene.path() == path) {
            let tab = &mut self.tabs[i];
            tab.sources.refresh(tab.scene.as_mut(), &mut tab.history)?;
            self.tabs.remove(i)
        } else {
            let scene = JsonScene::load_checked(path.to_owned())?;
            Tab {
                sources: Default::default(),
                selection: scene.ids().into_iter().take(1).collect(),
                scene: Box::new(scene),
                history: Default::default(),
                hidden: Default::default(),
                locked: Default::default(),
                plane: Default::default(),
                camera: Camera {
                    target: Vec3::ZERO,
                    distance: 9.,
                    yaw: 0.4,
                    pitch: 0.42,
                    keys: Default::default(),
                },
                dirty: false,
            }
        };
        let dirty = d.scene_changed();
        d.camera.keys.clear();
        self.plane.leave();
        self.tabs.push(Tab {
            sources,
            scene: std::mem::replace(&mut d.scene, next.scene),
            history: std::mem::take(&mut d.editor.history),
            selection: d.editor.selection().cloned().collect(),
            hidden: std::mem::take(&mut d.editor.hidden),
            locked: std::mem::take(&mut d.editor.locked),
            plane: std::mem::replace(&mut self.plane, next.plane),
            camera: std::mem::replace(&mut d.camera, next.camera),
            dirty,
        });
        d.editor.reloaded();
        for panel in &mut d.editor.panels {
            panel.scene_switched(d.scene.path());
        }
        d.editor.history = next.history;
        d.editor.hidden = next.hidden;
        d.editor.locked = next.locked;
        d.editor.select_many(next.selection);
        d.editor.browser_refresh = true;
        d.navigation = Default::default();
        self.revision = None;
        Ok(())
    }
    pub(in crate::editor) fn dirty(&self) -> bool {
        self.tabs.iter().any(|t| t.dirty)
    }
    pub(in crate::editor) fn save_others(&mut self) -> Result<(), Error> {
        self.revision = None;
        for tab in self.tabs.iter_mut().filter(|t| t.dirty) {
            tab.scene
                .save()
                .map_err(|error| format!("{}: {error}", tab.scene.path().display()))?;
            tab.dirty = false;
        }
        Ok(())
    }
    pub(super) fn update_bar(&mut self, d: &Desktop) {
        let stamp = (
            d.scene.edit_revision(),
            fs::metadata(d.scene.path()).and_then(|m| m.modified()).ok(),
        );
        if self.revision != Some(stamp) {
            self.revision = Some(stamp);
            let mut bar = self.bar.borrow_mut();
            let open: Vec<_> = std::iter::once((d.scene.path().to_owned(), d.scene_changed()))
                .chain(
                    self.tabs
                        .iter()
                        .map(|t| (t.scene.path().to_owned(), t.dirty)),
                )
                .collect();
            bar.tabs
                .retain(|(path, _, _)| open.iter().any(|(p, _)| p == path));
            for (path, dirty) in &open {
                let same_name = open
                    .iter()
                    .filter(|(p, _)| p.file_name() == path.file_name())
                    .count()
                    > 1;
                let text = if same_name {
                    format!("{}{}", if *dirty { "* " } else { "" }, self.relative(path))
                } else {
                    label(path, *dirty)
                };
                let active = path == d.scene.path();
                if let Some(tab) = bar.tabs.iter_mut().find(|(p, _, _)| p == path) {
                    tab.1 = text;
                    tab.2 = active;
                } else {
                    bar.tabs.push((path.clone(), text, active));
                }
            }
        }
    }
}
fn label(path: &Path, dirty: bool) -> String {
    format!(
        "{}{}",
        if dirty { "* " } else { "" },
        path.file_stem().unwrap_or_default().to_string_lossy()
    )
}

#[derive(Default)]
pub(super) struct Bar {
    pub request: Option<Op>,
    tabs: Vec<(PathBuf, String, bool)>,
    pub rows: Vec<Row>,
    pub scroll: usize,
    pub dock: Option<Page>,
}
pub(super) struct Strip(pub Rc<RefCell<Bar>>);
impl EditorPanel<PanelCx<'_>> for Strip {
    fn dock(&self) -> Dock {
        Dock::Bottom
    }
    fn extent(&self) -> f32 {
        66.
    }
    fn show(&mut self, cx: &mut PanelCx<'_>, b: Bounds) {
        let mut bar = self.0.borrow_mut();
        let mut ui = Canvas {
            frame: cx.frame,
            cursor: cx.cursor,
            pressed: cx.pressed,
            origin: Vec2::new(b.x, b.y),
        };
        ui.fill(0., 0., b.width, b.height, BG);
        let mut x = 4.;
        for (i, (path, name, active)) in bar.tabs.clone().into_iter().enumerate() {
            let w = (name.chars().count() as f32 * 9. + 28.).clamp(92., 180.);
            if x + w > b.width - 222. {
                if ui.button(x, 2., 40., &format!("+{}", bar.tabs.len() - i), false) {
                    bar.request = Some(Op::Page(Page::Scenes));
                }
                x += 42.;
                break;
            }
            if ui.button(x, 2., w, &name, active) && !active {
                bar.request = Some(Op::Open(path));
            }
            x += w + 2.;
        }
        for (text, op, width) in [
            ("+", Op::Page(Page::Scenes), 32.),
            ("x", Op::Close, 32.),
            ("2D", Op::Page(Page::Two), 48.),
            ("3D", Op::Back, 48.),
        ] {
            if ui.button(x, 2., width, text, text == "3D") {
                bar.request = Some(op);
            }
            x += width + 2.;
        }
        x = 4.;
        for (text, page, width) in [
            ("Commands", Page::Palette, 110.),
            ("Project", Page::Settings, 86.),
            ("Export", Page::Export, 78.),
            ("Import", Page::Import, 78.),
            ("Files", Page::Files, 66.),
            ("History", Page::History, 86.),
        ] {
            if x + width > b.width {
                break;
            }
            if ui.button(x, 35., width, text, bar.dock == Some(page)) {
                bar.request = Some(Op::Page(page));
            }
            x += width + 2.;
        }
    }
}
