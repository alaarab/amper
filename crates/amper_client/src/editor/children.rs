//! Child entity choices and creation from component templates.
use super::*;
use winit::keyboard::KeyCode::*;
impl Editor {
    /// Cancel the current operation and open the chooser for an empty child or component
    /// template.
    pub fn choose_child(&mut self) {
        self.cancel();
        self.chooser = Some(Default::default());
    }
    fn choices(&self) -> Vec<Option<&str>> {
        let q = self.chooser.as_ref().unwrap().0.to_lowercase();
        std::iter::once(None)
            .chain(self.templates.keys().map(|k| Some(k.as_str())))
            .filter(|n| n.unwrap_or("Empty entity").to_lowercase().contains(&q))
            .collect()
    }
    fn create_choice(&mut self, s: &mut dyn SceneAdapter, i: usize) -> io::Result<()> {
        let Some(name) = self.choices().get(i).cloned() else {
            return Ok(());
        };
        let mut e = Entity::default();
        if let Some(name) = name {
            e.components
                .insert(name.into(), self.templates[name].clone());
        }
        if self.accept.is_some_and(|f| !f(&e)) {
            return Err(io::Error::other(
                self.rejection_reason
                    .map_or_else(|| "Incompatible entity".into(), |why| why(&e)),
            ));
        }
        let leaf = name
            .unwrap_or("node")
            .trim()
            .to_lowercase()
            .replace(['/', '\\'], "-");
        if matches!(leaf.as_str(), "" | "." | "..") || leaf.chars().any(char::is_control) {
            return Err(io::Error::other("Invalid template name"));
        }
        let id = tree::available(&s.ids(), self.selected.as_deref(), &leaf);
        self.history.set(s, &id, Some(e))?;
        self.chooser = None;
        self.sidebar.query.clear();
        self.sidebar.reveal(&id);
        self.select_many([id]);
        Ok(())
    }
    pub(super) fn child_key(
        &mut self,
        s: &mut dyn SceneAdapter,
        key: KeyStroke,
        ctrl: bool,
    ) -> io::Result<()> {
        let max = self.choices().len().saturating_sub(1);
        let (q, i) = self.chooser.as_mut().unwrap();
        match key.physical {
            PhysicalKey::Code(Enter | NumpadEnter) => {
                let index = *i;
                return self.create_choice(s, index);
            }
            PhysicalKey::Code(ArrowDown) => *i = (*i + 1).min(max),
            PhysicalKey::Code(ArrowUp) => *i = i.saturating_sub(1),
            code => {
                *i = 0;
                if code == PhysicalKey::Code(Backspace) {
                    q.pop();
                } else if ctrl && code == PhysicalKey::Code(KeyA) {
                    q.clear()
                } else if let Some(t) = key.text {
                    q.extend(t.chars().filter(|c| !c.is_control()))
                }
            }
        }
        Ok(())
    }
    pub(super) fn wheel_choices(&mut self, wheel: f32) {
        if wheel == 0. {
            return;
        }
        let last = self.choices().len().saturating_sub(1);
        if let Some((_, i)) = &mut self.chooser {
            *i = i.saturating_add_signed(-wheel.signum() as isize).min(last);
        }
    }
    fn choice_window(&self, size: Vec2) -> std::ops::Range<usize> {
        let count = ((size.y * 0.59 - 110.) / 28.) as usize;
        let start = (self.chooser.as_ref().unwrap().1 + 1).saturating_sub(count);
        start..start + count
    }
    pub(super) fn child_press(
        &mut self,
        s: &mut dyn SceneAdapter,
        p: Vec2,
        size: Vec2,
    ) -> io::Result<bool> {
        if self.chooser.is_none() {
            return Ok(false);
        }
        if p.x > sidebar::EDGE || p.y < 52. {
            self.chooser = None
        } else if p.y >= 94. {
            let i = ((p.y - 94.) / 28.) as usize;
            if let Some(index) = self.choice_window(size).nth(i) {
                self.create_choice(s, index)?
            }
        }
        Ok(true)
    }
    fn child_list_row(frame: &mut DevOverlay, y: f32, text: String, selected: bool) {
        frame.images.push((
            Rect::new(Vec2::new(22., y), Vec2::new(264., 27.)),
            format!(
                "editor/tree/{}",
                if selected { "selected" } else { "field" }
            ),
        ));
        frame
            .labels
            .push((Vec2::new(32., y + 2.), sidebar::tail(&text, 235.), INK));
    }
    pub(super) fn child_list(&self, frame: &mut DevOverlay, size: Vec2) {
        let (q, i) = self.chooser.as_ref().unwrap();
        frame.labels.push((
            Vec2::new(30., 28.),
            format!(
                "Add to {}",
                sidebar::tail(self.selected.as_deref().unwrap_or("root"), 168.)
            ),
            ACCENT,
        ));
        Self::child_list_row(
            frame,
            54.,
            if q.is_empty() {
                "Search templates…".into()
            } else {
                format!("{q}_")
            },
            false,
        );
        let names = self.choices();
        if names.is_empty() {
            Self::child_list_row(frame, 94., "No matches".into(), false)
        }
        let window = self.choice_window(size);
        if names.len() > window.len() && !window.is_empty() {
            let unit = 28. * window.len() as f32 / names.len() as f32;
            let a = Vec2::new(289., 94. + unit * window.start as f32);
            frame.lines.push((
                a,
                a + Vec2::Y * (unit * window.len() as f32).max(4.),
                3.,
                ACCENT,
            ));
        }
        for (j, k) in window.enumerate() {
            let Some(name) = names.get(k) else { break };
            Self::child_list_row(
                frame,
                94. + j as f32 * 28.,
                match name {
                    Some("Empty entity") => "Empty entity (template)".into(),
                    Some(n) => (*n).into(),
                    None => "Empty entity".into(),
                },
                k == *i,
            )
        }
    }
}

#[test]
fn filtered_child_and_undo() -> io::Result<()> {
    let mut editor = Editor::default();
    editor.register_component("Light", Component::new());
    let mut scene = JsonScene::new(
        "scene.json".into(),
        Document::from([("stage".into(), Entity::default())]),
    );
    editor.select_many(["stage".into()]);
    editor.choose_child();
    editor.child_key(&mut scene, KeyStroke::text(KeyL, "LiG", true), false)?;
    assert_eq!(editor.choices(), [Some("Light")]);
    editor.create_choice(&mut scene, 0)?;
    assert!(
        scene
            .read("stage/light")
            .unwrap()
            .components
            .contains_key("Light")
    );
    editor.history.undo(&mut scene)?;
    assert_eq!(scene.ids(), ["stage"]);
    Ok(())
}
