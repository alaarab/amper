//! Selected asset above the browser grid. Edits stay private until Save.
#![allow(
    clippy::disallowed_methods,
    reason = "wall time for desktop double clicks"
)]
use super::*;
use amper_assets::Shading;
use amper_render::Preset;
use glam::Affine3A;
use serde_json::json;
use std::time::Instant;

mod material;
type Row = (String, Vec<String>, f64);

struct BranchView {
    rows: Vec<Row>,
    poses: Vec<Affine3A>,
}
impl BranchView {
    fn new(bytes: &[u8]) -> io::Result<Self> {
        let mut rows = Vec::new();
        let (root, children) = tree::parse_branch(bytes)?;
        let poses = branch_poses(&root, &children)
            .map(|(_, pose)| pose)
            .collect();
        let branch = !children.is_empty() || serde_json::from_slice::<Entity>(bytes).is_err();
        for (id, e) in
            std::iter::once(("", &root)).chain(children.iter().map(|(id, e)| (id.as_str(), e)))
        {
            let prefix = if !branch {
                vec![]
            } else if id.is_empty() {
                vec!["root".to_string()]
            } else {
                rows.push((id.to_owned(), vec![], 0.));
                vec!["children".into(), id.to_string()]
            };
            let start = rows.len();
            for (name, v) in [
                ("scale", e.transform.scale),
                ("translation", e.transform.translation),
            ] {
                for (i, axis) in ["X", "Y", "Z"].into_iter().enumerate() {
                    rows.push((
                        format!("  {name} {axis}"),
                        vec!["transform".into(), name.into(), i.to_string()],
                        v[i] as f64,
                    ));
                }
            }
            let (x, y, z) = e.transform.rotation.to_euler(glam::EulerRot::XYZ);
            for (i, v) in [x, y, z].into_iter().enumerate() {
                rows.push((
                    format!("  rotation {}", ["X", "Y", "Z"][i]),
                    vec!["transform".into(), "rotation".into(), i.to_string()],
                    if v.abs() < 0.00001 {
                        0.
                    } else {
                        v.to_degrees() as f64
                    },
                ));
            }
            for (component, fields) in &e.components {
                rows.push((format!("  {component}"), vec![], 0.));
                for (key, f) in fields {
                    let (path, v) = if let Value::Number(n) = f.value {
                        (
                            vec![
                                "components".into(),
                                component.clone(),
                                key.clone(),
                                "value".into(),
                                "Number".into(),
                            ],
                            n,
                        )
                    } else {
                        (vec![], 0.)
                    };
                    rows.push((format!("    {key}"), path, v));
                }
            }
            for (_, path, _) in &mut rows[start..] {
                if !path.is_empty() {
                    path.splice(0..0, prefix.clone());
                }
            }
        }

        Ok(Self { rows, poses })
    }
}

pub(super) struct Preview {
    branch: Option<BranchView>,
    item: Item,
    original: Vec<u8>,
    draft: Vec<u8>,
    pub(super) controls: material::Controls,
    undo: Vec<Vec<u8>>,
    redo: Vec<Vec<u8>>,
    worker: studio::Worker,
    settings: studio::Settings,
    orbit: Vec2,
    previous: Option<Vec2>,
    editing: bool,
    clicked: Instant,
    scroll: usize,
    ready: bool,
    failed: bool,
    stale: bool,
}

impl Preview {
    fn pending(&self) -> bool {
        self.original != self.draft || self.controls.pending() || self.controls.picker.is_some()
    }
    /// Read the selected asset and prepare a private preview for editing.
    ///
    /// # Errors
    ///
    /// Reports file access or preview initialization failures.
    pub fn open(browser: &AssetBrowser, item: &Item) -> io::Result<Self> {
        let original = fs::read(&item.path)?;
        let mut settings = studio::Settings::default();
        let mut orbit = Vec2::new(0.58, 0.42);
        let mut models = Vec::new();
        let mut controls = material::Controls::new();
        if item.kind == Kind::Material {
            if let Some((saved, angle)) = &browser.material_view {
                settings = saved.clone();
                orbit = *angle;
            }
            settings.material = Some(studio::material(&original)?);
            settings.surface = material::surface(&original, browser, &mut controls)?;
        } else {
            let (root, children) = tree::read_branch(&item.path)?;
            for e in std::iter::once(&root).chain(children.values()) {
                models.push(studio::mesh_path(&browser.project, &browser.roots, e)?);
            }
        }
        Ok(Self {
            branch: (item.kind == Kind::Prefab)
                .then(|| BranchView::new(&tree::preview_branch(&item.path, &original)?))
                .transpose()?,
            item: item.clone(),
            draft: original.clone(),
            original,
            worker: studio::Worker::new(models)?,
            settings,
            orbit,
            previous: None,
            editing: item.kind == Kind::Material,
            controls,
            undo: vec![],
            redo: vec![],
            clicked: Instant::now(),
            scroll: 0,
            ready: false,
            failed: false,
            stale: false,
        })
    }
    fn request(&self) -> studio::Request {
        studio::Request {
            settings: self.settings.clone(),
            poses: self
                .branch
                .as_ref()
                .map_or_else(|| vec![Affine3A::IDENTITY], |b| b.poses.clone()),
            orbit: self.orbit,
        }
    }
    fn save(&mut self, cx: &mut PanelCx<'_>) -> io::Result<()> {
        cx.editor.status = self.persist(cx.scene, &mut cx.editor.history)?;
        Ok(())
    }
    fn persist(
        &mut self,
        scene: &mut dyn SceneAdapter,
        history: &mut History,
    ) -> io::Result<String> {
        self.controls.commit_pending(&mut self.draft)?;
        let message = if self.item.kind == Kind::Prefab {
            let count = amper_edit::save_prefab_with_history(
                scene,
                &self.item.path,
                &self.original,
                &self.draft,
                history,
            )?;
            format!("Updated {count} instances")
        } else {
            save_if_unchanged(&self.item.path, &self.original, &self.draft)?;
            "Material saved".into()
        };
        self.original.clone_from(&self.draft);
        Ok(message)
    }
    pub(super) fn is_material(&self) -> bool {
        self.settings.material.is_some()
    }
    fn show(
        &mut self,
        cx: &mut PanelCx<'_>,
        b: Bounds,
        browser: &AssetBrowser,
    ) -> io::Result<bool> {
        let mut prior = (self.is_material()
            && (cx.pressed
                || !cx.keys.is_empty()
                || cx.released
                || !*cx.focused && self.controls.pending()))
        .then(|| self.draft.clone());
        if (cx.pressed || !*cx.focused) && self.controls.pending() {
            if let Err(error) = self.controls.commit_pending(&mut self.draft) {
                // Consume the attempted focus change, but keep drawing the field
                // and route subsequent correction or cancellation keys to it.
                *cx.focused = true;
                cx.pressed = false;
                cx.editor.status = error.to_string();
            } else if let Some(old) = prior.as_ref()
                && *old != self.draft
            {
                // Record the typed value before dispatching a simultaneous Undo.
                if self.undo.len() >= 64 {
                    self.undo.remove(0);
                }
                self.undo.push(old.clone());
                self.redo.clear();
                prior = Some(self.draft.clone());
            }
            // A click can commit one field and open another in the same frame.
            // Initialize the picker and scrub anchors from that committed draft.
            self.settings.material = Some(studio::material(&self.draft)?);
            self.settings.surface = material::surface(&self.draft, browser, &mut self.controls)?;
        }
        let origin = Vec2::new(b.x, b.y);
        let size = Vec2::new(b.width, b.height);
        cx.frame.panels.push(Rect::new(origin, size));
        let local = cx.cursor.map(|p| p - origin);
        let pressed = local.filter(|p| {
            cx.pressed
                && p.min_element() >= 0.
                && p.cmplt(size).all()
                && (self.controls.picker.is_none() || (p.y > 32. && !(110. ..140.).contains(&p.y)))
        });
        let side = (b.height - 48.)
            .min(b.width * 0.37)
            .min(b.width - 302.)
            .max(0.);
        let image = Vec2::new(12., 35.);
        let mut label = |x, y, text: String, color| {
            cx.frame
                .labels
                .push((origin + Vec2::new(x, y), text, color))
        };
        let file = self.item.path.clone();
        let name = file.file_name().unwrap_or_default().to_string_lossy();
        let dirty = self.original != self.draft;
        label(
            12.,
            7.,
            format!(
                "{:?}   {}{}",
                self.item.kind,
                clipped(&name, ((b.width - 290.) / 9.) as usize),
                if dirty { " *" } else { "" }
            ),
            ACCENT,
        );
        let right = b.width;
        label(
            right - 79.,
            7.,
            if dirty { "Revert" } else { "Close" }.into(),
            INK,
        );
        if self.editing {
            label(
                right - 151.,
                7.,
                "Save".into(),
                if dirty { ACCENT } else { INK },
            )
        }
        let mut save = false;
        if let Some(p) = pressed.filter(|p| p.y < 32. && p.y >= 0.) {
            if p.x >= right - 90. {
                if !dirty {
                    return Ok(true);
                }
                self.draft.clone_from(&self.original);
                if self.item.kind == Kind::Prefab {
                    self.branch = Some(BranchView::new(&tree::preview_branch(
                        &self.item.path,
                        &self.original,
                    )?)?);
                }
                if self.settings.material.is_some() {
                    self.settings.material = Some(studio::material(&self.draft)?)
                }
            } else if p.x >= right - 160. && self.editing && dirty {
                save = true;
            }
        }
        if pressed
            .is_some_and(|p| (p - image).min_element() >= 0. && (p - image).max_element() < side)
        {
            self.previous = pressed
        }
        if cx.held
            && let (Some(p), Some(prev)) = (local, self.previous)
        {
            let d = (p - prev) * 0.014;
            self.orbit.x -= d.x;
            self.orbit.y = if self.settings.shape == 2 {
                (self.orbit.y + d.y).clamp(-1.565, 1.565)
            } else {
                (self.orbit.y + d.y).clamp(-1.48, 1.48)
            };
            self.previous = Some(p);
        } else if !cx.held {
            self.previous = None
        }
        let x = side + 32.;
        let material = self.settings.material.is_some();
        let mut button = |left: f32, y: f32, width: f32, text: &str, active: bool| {
            label(left, y, text.into(), if active { ACCENT } else { INK });
            pressed.is_some_and(|p| {
                (left - 4. ..left + width - 4.).contains(&p.x) && (y - 3. ..y + 20.).contains(&p.y)
            })
        };
        if material {
            for (i, name) in ["Sphere", "Cube", "Plane"].into_iter().enumerate() {
                if button(x + i as f32 * 84., 37., 84., name, self.settings.shape == i)
                    && self.settings.shape != i
                {
                    self.orbit = if i == 2 {
                        Vec2::new(0., 1.565)
                    } else {
                        Vec2::new(0.58, 0.42)
                    };
                    self.settings.shape = i;
                }
            }
        } else if button(
            x,
            37.,
            220.,
            if self.editing {
                "Editing prefab"
            } else {
                "Edit prefab"
            },
            self.editing,
        ) {
            self.editing = true
        }
        for (i, name) in ["Studio", "Sunset", "Rim"].into_iter().enumerate() {
            if button(x + i as f32 * 84., 64., 84., name, self.settings.light == i) {
                self.settings.light = i
            }
        }
        for (i, (name, preset)) in [
            ("Low", Preset::Mobile),
            ("Medium", Preset::Medium),
            ("High", Preset::High),
        ]
        .into_iter()
        .enumerate()
        {
            if button(
                x + i as f32 * 84.,
                91.,
                84.,
                name,
                self.settings.preset == preset,
            ) {
                self.settings.preset = preset
            }
        }
        if let Some(m) = &mut self.settings.material {
            for (i, (name, shading)) in [("Stylized", Shading::Stylized), ("PBR", Shading::Pbr)]
                .into_iter()
                .enumerate()
            {
                if button(x + i as f32 * 100., 118., 100., name, m.shading == shading) {
                    self.draft = patch_json(&self.draft, &["shading"], json!(shading))?;
                    m.shading = shading;
                }
            }
        }
        for (i, (title, flag)) in [
            ("Key", &mut self.settings.key),
            ("Fill", &mut self.settings.fill),
            ("Light BG", &mut self.settings.bright),
        ]
        .into_iter()
        .enumerate()
        {
            if button(x + i as f32 * 78., 145., 78., title, *flag) {
                *flag = !*flag;
            }
        }
        let wide = b.width - x >= 510.;
        let top = if wide { 66. } else { 196. };
        if wide {
            label(x, 191., "Drag to orbit".into(), INK);
            label(
                x,
                216.,
                if material {
                    "Edit in Inspector"
                } else {
                    "Scroll for more fields"
                }
                .into(),
                INK,
            );
        }
        let x = if wide { b.width - 266. } else { x };
        let mut history_step = false;
        if material {
            if let Some(r) = cx.resource_bounds {
                save |= self.inspect_material(cx, r, browser, &mut history_step)?;
            }
            if self.controls.invalidated
                || self.controls.changed
                || prior.as_ref().is_some_and(|old| old != &self.draft)
            {
                self.settings.material = Some(studio::material(&self.draft)?);
                self.settings.surface =
                    material::surface(&self.draft, browser, &mut self.controls)?;
                self.controls.changed = false;
            }
        } else {
            let branch = self.branch.as_ref().unwrap();
            let count = branch.poses.len();
            label(
                x,
                top - 27.,
                if count == 1 {
                    "Root".into()
                } else {
                    let name = branch
                        .rows
                        .iter()
                        .take(self.scroll + 1)
                        .rev()
                        .find(|(title, path, _)| path.is_empty() && !title.starts_with(' '))
                        .map_or("Root", |(name, _, _)| name.as_str());
                    format!("{}   ·   {count} entities", clipped(name, 14))
                },
                ACCENT,
            );
            let rows = &branch.rows;
            let n = ((b.height - top) / 24.) as usize;
            if local.is_some_and(|p| p.x >= x - 5. && p.y >= top - 5. && p.y < b.height)
                && cx.wheel != 0.
            {
                self.scroll = self
                    .scroll
                    .saturating_add_signed(-cx.wheel.signum() as isize);
            }
            self.scroll = self.scroll.min(rows.len().saturating_sub(n));
            for (i, (title, path, v)) in rows.iter().skip(self.scroll).take(n).enumerate() {
                let y = top + i as f32 * 24.;
                let heading = path.is_empty() && !title.starts_with(' ');
                label(
                    x,
                    y,
                    clipped(title, if heading { 27 } else { 17 }),
                    if heading { ACCENT } else { INK },
                );
                if path.is_empty() {
                    continue;
                }
                label(
                    x + 156.,
                    y,
                    if self.editing {
                        format!("-   {v:.3}")
                    } else {
                        format!("    {v:.2}")
                    },
                    if self.editing { ACCENT } else { INK },
                );
                if self.editing {
                    label(x + 243., y, "+".into(), ACCENT);
                }
                if self.editing
                    && let Some(p) = pressed.filter(|p| {
                        (y - 3. ..y + 20.).contains(&p.y)
                            && ((x + 147. ..x + 174.).contains(&p.x)
                                || (x + 236. ..x + 263.).contains(&p.x))
                    })
                {
                    let mut step = if cx.editor.ctrl { 0.01 } else { 0.05 };
                    let mut range = None;
                    let offset = match path[0].as_str() {
                        "root" => 1,
                        "children" => 2,
                        _ => 0,
                    };
                    let local = &path[offset..];
                    if local[0] == "transform" && local[1] == "rotation" {
                        step = if cx.editor.ctrl { 0.1 } else { 5. };
                    }
                    if local[0] == "components" {
                        let (root, children) = tree::parse_branch(&tree::preview_branch(
                            &self.item.path,
                            &self.draft,
                        )?)?;
                        let entity = if offset == 2 {
                            &children[&path[1]]
                        } else {
                            &root
                        };
                        let field = &entity.components[&local[1]][&local[2]];
                        if matches!(
                            field.kind.as_str(),
                            "u8" | "u16" | "u32" | "i8" | "i16" | "i32"
                        ) {
                            step = 1.;
                        }
                        range = field.range;
                    }
                    let mut next = v + if p.x < x + 200. { -step } else { step };
                    next = (next * 1000000.).round() / 1000000.;
                    if let Some([min, max]) = range
                        && min <= max
                    {
                        next = next.clamp(min, max);
                    }

                    if local[0] == "transform" && local[1] == "scale" && next == 0. {
                        continue;
                    }
                    let mut keys = path.iter().map(String::as_str).collect::<Vec<_>>();
                    let value = if local[0] == "transform" && local[1] == "rotation" {
                        let (root, children) = tree::parse_branch(&tree::preview_branch(
                            &self.item.path,
                            &self.draft,
                        )?)?;
                        let entity = if offset == 2 {
                            &children[&path[1]]
                        } else {
                            &root
                        };
                        let order = glam::EulerRot::XYZ;
                        let (x, y, z) = entity.transform.rotation.to_euler(order);
                        let mut angles = [x, y, z];
                        angles[local[2].parse::<usize>().map_err(io::Error::other)?] =
                            (next as f32).to_radians();
                        keys.pop();
                        json!(glam::Quat::from_euler(
                            order, angles[0], angles[1], angles[2]
                        ))
                    } else {
                        json!(next)
                    };
                    let draft = tree::patch_branch(&self.item.path, &self.draft, &keys, value)?;
                    self.branch = Some(BranchView::new(&tree::preview_branch(
                        &self.item.path,
                        &draft,
                    )?)?);
                    self.draft = draft;
                    break;
                }
            }
        }
        if !history_step
            && let Some(old) = self.controls.history.take().or(prior)
            && old != self.draft
        {
            if self.undo.len() >= 64 {
                self.undo.remove(0);
            }
            self.undo.push(old);
            self.redo.clear();
        }
        match self.worker.poll(self.request(), false) {
            Ok(Some(pixels)) => {
                cx.editor.assets.uploads.push((studio::KEY.into(), pixels));
                self.ready = true;
                self.failed = false;
            }
            Err(e) => {
                self.failed = true;
                cx.editor.status = e.to_string();
            }
            Ok(None) => {}
        }
        if self.failed {
            cx.frame.labels.push((
                origin + Vec2::new(20., 72.),
                "Preview unavailable".into(),
                INK,
            ));
        } else if self.ready {
            cx.frame.images.push((
                Rect::new(origin + image, Vec2::splat(side)),
                studio::KEY.into(),
            ));
        } else {
            cx.frame
                .labels
                .push((origin + Vec2::new(20., 72.), "Rendering...".into(), INK))
        }
        if save {
            self.save(cx)?;
        }
        Ok(false)
    }
}

impl AssetBrowser {
    pub(super) fn pending_resource(&self) -> bool {
        self.preview.as_ref().is_some_and(Preview::pending)
    }
    pub(super) fn persist_resource(
        &mut self,
        scene: &mut dyn SceneAdapter,
        history: &mut History,
    ) -> io::Result<()> {
        if self.pending_resource()
            && let Some(p) = &mut self.preview
        {
            if p.controls.picker.is_some() {
                return Err(io::Error::other("Finish the color picker before saving"));
            }
            p.persist(scene, history)?;
        }
        Ok(())
    }
    pub(super) fn dirty_preview(&self) -> Option<Item> {
        self.preview
            .as_ref()
            .filter(|p| p.pending())
            .map(|p| p.item.clone())
    }

    pub(super) fn refresh_preview(&mut self) -> io::Result<()> {
        let Some(current) = &mut self.preview else {
            return Ok(());
        };
        if !self.previews.contains_key(&current.item.path) {
            current.stale = true;
        }
        if !current.stale || current.pending() {
            return Ok(());
        }
        self.reload_preview()
    }
    fn reload_preview(&mut self) -> io::Result<()> {
        let Some(current) = &self.preview else {
            return Ok(());
        };
        if !self.items.contains(&current.item) {
            self.preview = None;
            return Ok(());
        }
        // Watcher notifications from our own save must not replace the
        // active controls, undo stack or in-flight renderer.
        if current.is_material() && fs::read(&current.item.path)? == current.original {
            self.preview.as_mut().unwrap().stale = false;
            return Ok(());
        }
        let mut next = Preview::open(self, &current.item)?;
        next.orbit = current.orbit;
        next.editing = current.editing;
        next.scroll = current.scroll;
        let material = next.settings.material.take();
        let surface = std::mem::take(&mut next.settings.surface);
        next.settings = current.settings.clone();
        next.settings.material = material;
        next.settings.surface = surface;
        self.preview = Some(next);
        Ok(())
    }

    pub(super) fn select_preview(&mut self, item: Option<Item>) -> io::Result<()> {
        let item = item.filter(|item| matches!(item.kind, Kind::Prefab | Kind::Material));
        if let Some(current) = &mut self.preview {
            if Some(&current.item) == item.as_ref() {
                if current.clicked.elapsed().as_millis() < 450 {
                    current.editing = true
                }
                current.clicked = Instant::now();
                return Ok(());
            }
            if current.pending() {
                return Err(io::Error::other("Save or revert the preview first"));
            }
        }
        self.preview = None;
        if let Some(item) = item {
            self.preview = Some(Preview::open(self, &item)?)
        }
        Ok(())
    }
    /// Select the first matching catalogue item and wait for the capture frame.
    pub fn capture_preview(&mut self, kind: &str) -> io::Result<()> {
        let plane = kind == "plane";
        let compact = kind == "prefab-small";
        let kind = match kind {
            "prefab" | "prefab-small" => Kind::Prefab,
            "material" | "plane" => Kind::Material,
            _ => return Err(io::Error::other("Unknown preview")),
        };
        let item = self
            .items
            .iter()
            .find(|i| i.kind == kind)
            .cloned()
            .ok_or_else(|| io::Error::other(format!("No {kind:?} in project")))?;
        for (i, entry) in self
            .items
            .iter()
            .filter(|i| matches!(i.kind, Kind::Material | Kind::Prefab))
            .take(4)
            .enumerate()
        {
            if let Ok((_, pixels)) = cache::load(&self.project, &self.roots, entry) {
                let key = format!("editor/browser/{i}");
                self.previews.insert(entry.path.clone(), Some(key.clone()));
                self.warm.push((key, pixels));
            }
        }
        self.selected = Some(item.clone());
        let mut preview = Preview::open(self, &item)?;
        preview.editing |= compact;
        if plane {
            preview.settings.shape = 2;
            preview.orbit = Vec2::new(0., 1.565);
        }
        self.capture = preview.worker.poll(preview.request(), true)?;
        preview.ready = true;
        self.preview = Some(preview);
        Ok(())
    }
    pub(super) fn show_preview(&mut self, cx: &mut PanelCx<'_>, b: Bounds) {
        if self
            .preview
            .as_ref()
            .is_some_and(|p| p.stale && !p.pending())
            && let Err(e) = self.reload_preview()
        {
            cx.editor.status = e.to_string();
            if let Some(p) = &mut self.preview {
                p.stale = false;
                p.failed = true;
            }
        }
        if let Some(pixels) = self.capture.take() {
            cx.editor.assets.uploads.push((studio::KEY.into(), pixels))
        }
        if let Some(mut preview) = self.preview.take() {
            let shown = preview.show(cx, b, self);
            if preview.settings.material.is_some() {
                let mut settings = preview.settings.clone();
                settings.material = None;
                self.material_view = Some((settings, preview.orbit));
            }
            self.preview = Some(preview);
            match shown {
                Ok(true) => {
                    self.preview = None;
                    self.selected = None;
                }
                Err(e) => cx.editor.status = e.to_string(),
                _ => {}
            }
        }
    }
}

impl Drop for AssetBrowser {
    fn drop(&mut self) {
        // Headless hosts can exit while the first preview is still initializing the GPU.
        if let Some(preview) = self.preview.take() {
            preview.worker.shutdown();
        }
    }
}

#[cfg(test)]
#[test]
fn preview_branch_rows_patch_the_named_child_only() -> io::Result<()> {
    let source = serde_json::to_vec(
        &json!({"root":Entity::default(),"children":{"a":Entity::default(),"b/beam":Entity::default()}}),
    )?;
    let view = BranchView::new(&source)?;
    let (_, path, _) = view
        .rows
        .iter()
        .find(|(title, path, _)| {
            title.trim() == "scale Y" && path.get(1).is_some_and(|name| name == "b/beam")
        })
        .unwrap();
    let edited = patch_json(
        &source,
        &path.iter().map(String::as_str).collect::<Vec<_>>(),
        json!(2.0),
    )?;
    let view = BranchView::new(&edited)?;
    assert_eq!(view.poses[0], Affine3A::IDENTITY);
    assert_eq!(view.poses[1], Affine3A::IDENTITY);
    assert_eq!(view.poses[2], Affine3A::from_scale(Vec3::new(1., 2., 1.)));
    Ok(())
}

#[test]
fn local_preview_inherits_root_pose() -> io::Result<()> {
    let mut root = Entity::default();
    root.transform.rotation = glam::Quat::from_rotation_z(std::f32::consts::FRAC_PI_2);
    root.transform.scale.x = 2.;
    let mut child = Entity {
        local: true,
        ..Default::default()
    };
    child.transform.translation.x = 1.;
    let source = serde_json::to_vec(&json!({"root":root,"children":{"folder/c":child}}))?;
    let view = BranchView::new(&source)?;
    assert!(
        view.poses[1]
            .transform_point3(glam::Vec3::ZERO)
            .abs_diff_eq(glam::Vec3::Y * 2., 0.00001)
    );
    assert!(
        view.rows
            .iter()
            .any(|(label, _, angle)| label.trim() == "rotation Z" && (angle - 90.).abs() < 0.001)
    );
    Ok(())
}
