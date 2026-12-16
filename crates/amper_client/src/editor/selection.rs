//! Selection, picking and inherited scene visibility.
use super::*;
impl Editor {
    /// Refresh authored hidden paths from the scene while preserving editor-only visibility
    /// choices.
    pub fn sync_visibility(&mut self, s: &dyn SceneAdapter) {
        if let Some(doc) = s.reflected_document() {
            self.authored_hidden.clear();
            self.authored_hidden.extend(
                doc.iter()
                    .filter(|(_, e)| e.hidden)
                    .map(|(id, _)| id.clone()),
            );
            return;
        }
        self.authored_hidden = s
            .ids()
            .into_iter()
            .filter(|id| s.inspect(id).is_some_and(|e| e.hidden))
            .collect();
    }
    pub(super) fn set_visibility(&mut self, s: &mut dyn SceneAdapter, id: &str) -> io::Result<()> {
        if self.protected_child(s, id) {
            return Err(io::Error::other("Enable Editable Children"));
        }
        let mut e = s.read(id).ok_or_else(stale)?;
        e.hidden = !e.hidden;
        self.history.set(s, id, Some(e))?;
        self.sync_visibility(s);
        Ok(())
    }
    /// Check that neither the path nor any ancestor is hidden by the scene or editor.
    pub fn visible(&self, id: &str) -> bool {
        if self.hidden.is_empty() && self.authored_hidden.is_empty() {
            return true;
        }
        let hidden = |id: &str| self.hidden.contains(id) || self.authored_hidden.contains(id);
        !hidden(id) && !tree::ancestors(id).any(hidden)
    }
    pub(super) fn pickable(&self, id: &str) -> bool {
        self.visible(id)
            && !self.locked.contains(id)
            && !tree::ancestors(id).any(|p| self.locked.contains(p))
    }
    pub(super) fn update_selection(&mut self, f: impl FnOnce(&mut Selection, &Self)) {
        let mut selection = Selection {
            selected: self.selected.take(),
            others: std::mem::take(&mut self.others),
            ctrl: self.ctrl,
            shift: self.shift,
            active_pivot: self.active_pivot,
        };
        f(&mut selection, self);
        self.selected = selection.selected;
        self.others = selection.others;
    }
    pub(super) fn choose(&mut self, id: Option<String>) {
        self.warning_focus = None;
        self.scroll = 0;
        self.update_selection(|selection, _| selection.choose(id));
    }
    pub(super) fn pivot(&mut self, s: &dyn SceneAdapter, mut pose: Transform) -> Transform {
        self.update_selection(|selection, _| pose = selection.pivot(s, pose));
        pose
    }
    pub(super) fn marquee(&mut self, s: &dyn SceneAdapter, vp: Mat4, size: Vec2, a: Vec2, b: Vec2) {
        self.scroll = 0;
        self.update_selection(|selection, editor| {
            selection.marquee_where(s, vp, size, a, b, |id| editor.pickable(id))
        });
        self.follow_selection(s);
    }
}
#[test]
fn multi_select_pivots_and_group_history() {
    let mut scene = JsonScene::new(Default::default(), Document::new());
    for (id, x) in [("a", -0.5), ("b", 0.5), ("c", 0.95)] {
        let mut e = Entity::default();
        e.transform.translation.x = x;
        scene.spawn(id, e).unwrap();
    }
    let mut editor = Editor::default();
    editor.choose(Some("a".into()));
    editor.shift = true;
    editor.choose(Some("b".into()));
    assert_eq!(editor.selection().count(), 2);
    editor.shift = false;
    editor.ctrl = true;
    editor.choose(Some("a".into()));
    assert_eq!(editor.selection().count(), 1);
    editor.ctrl = false;
    editor.marquee(
        &scene,
        Mat4::IDENTITY,
        Vec2::splat(100.),
        Vec2::splat(80.),
        Vec2::splat(20.),
    );
    assert_eq!(editor.selection().collect::<Vec<_>>(), ["a", "b"]);
    let active = scene.entities["b"].transform;
    let pose = editor.pivot(&scene, active);
    assert_eq!(pose.translation, Vec3::ZERO);
    editor.active_pivot = true;
    assert_eq!(editor.pivot(&scene, active), active);
    let mut drag = Drag {
        id: "b".into(),
        start: Vec2::ZERO,
        direction: Vec2::X,
        pose,
        axis: Vec3::Z,
        original: editor.snapshots(&scene).unwrap(),
    };
    let rotated = drag.sample(Space::World, Tool::Rotate, std::f32::consts::FRAC_PI_2, 0.);
    assert!(
        rotated["b"]
            .as_ref()
            .unwrap()
            .transform
            .translation
            .abs_diff_eq(Vec3::Y * 0.5, 1e-5)
    );
    drag.axis = Vec3::X;
    drag.pose = active;
    let scaled = drag.sample(Space::World, Tool::Scale, 1., 0.);
    assert_eq!(scaled["a"].as_ref().unwrap().transform.translation.x, -1.5);
    let before = scene.encode().unwrap();
    for delta in [0.24, 0.48] {
        editor
            .history
            .batch(
                &mut scene,
                drag.sample(Space::World, Tool::Move, delta, 0.25),
                true,
            )
            .unwrap();
    }
    assert_eq!(scene.entities["a"].transform.translation.x, 0.);
    assert_eq!(scene.entities["b"].transform.translation.x, 1.);
    editor.history.undo(&mut scene).unwrap();
    assert_eq!(scene.encode().unwrap(), before);
}
#[test]
fn nearest_surface_and_ground_snap() {
    let p = Vec3::new(0.14, 3., 0.14);
    for slope in [0., 1.] {
        let m = PickMesh::new(vec![[Vec3::ZERO, Vec3::new(1., slope, 0.), Vec3::Z]]);
        let pose = Transform {
            translation: Vec3::Y * 1.12,
            ..Default::default()
        };
        let hit = m.surface(pose, p, -Vec3::Y, 0.25);
        let at = placement(p, -Vec3::Y, hit.into_iter(), false).unwrap();
        assert!(at.abs_diff_eq(Vec3::new(0.25, 1.12 + 0.25 * slope, 0.25), 1e-5));
    }
    assert_eq!(
        placement(p, -Vec3::Y, std::iter::empty(), false),
        Some(Vec3::new(0.25, 0., 0.25))
    );
}
#[test]
fn scale_is_additive_in_active_local_basis() {
    let mut e = Entity::default();
    e.transform.scale = Vec3::new(-2., 1., 1.);
    e.transform.rotation = Quat::from_rotation_z(std::f32::consts::FRAC_PI_2);
    let drag = Drag {
        id: "a".into(),
        start: Vec2::ZERO,
        direction: Vec2::X,
        pose: e.transform,
        axis: Vec3::X,
        original: [("a".into(), e), ("b".into(), Entity::default())].into(),
    };
    let result = drag.sample(Space::Local, Tool::Scale, 0.25, 0.25);
    assert!(
        result["a"]
            .as_ref()
            .unwrap()
            .transform
            .scale
            .abs_diff_eq(Vec3::new(-2.25, 1., 1.), 1e-5)
    );
    assert!(
        result["b"]
            .as_ref()
            .unwrap()
            .transform
            .scale
            .abs_diff_eq(Vec3::new(1., 1.25, 1.), 1e-5)
    );
}

#[test]
fn marquee_skips_hidden_and_locked_branches() {
    let scene = JsonScene::new(
        Default::default(),
        ["a/b", "c", "ab"]
            .into_iter()
            .map(|id| (id.into(), Entity::default()))
            .collect(),
    );
    let mut editor = Editor::default();
    editor.hidden.insert("a".into());
    editor.locked.insert("c".into());
    editor.marquee(
        &scene,
        Mat4::IDENTITY,
        Vec2::splat(100.),
        Vec2::ZERO,
        Vec2::splat(100.),
    );
    assert_eq!(editor.selection().collect::<Vec<_>>(), ["ab"]);
    assert!(editor.visible("c"));
    editor.choose(Some("c".into()));
    assert!(
        editor
            .layout(&scene, Mat4::IDENTITY, Vec2::splat(1000.), 10)
            .handles
            .is_empty()
    );
    assert_eq!(editor.selected.as_deref(), Some("c"));
}
impl Editor {
    pub(super) fn reveal_pick(&mut self) {
        if let Some(id) = &self.selected {
            self.sidebar.anchor = Some(id.clone());
            self.sidebar.reveal(id);
        }
    }
}

impl Editor {
    pub(super) fn draw_bounds(
        &self,
        frame: &mut DevOverlay,
        (vp, size): (Mat4, Vec2),
        pose: Transform,
        active: bool,
        (min, max): (Vec3, Vec3),
    ) {
        let bounds = self.viewport_bounds(size.as_uvec2().to_array());
        let project = |index: usize| {
            let mut corner = min;
            for i in 0..3 {
                if index & (1 << i) != 0 {
                    corner[i] = max[i]
                }
            }
            let h = vp * pose.affine().transform_point3(corner).extend(1.);
            let p = (h.truncate().truncate() / h.w * Vec2::new(1., -1.) + Vec2::ONE) * size * 0.5;
            (h.w > 0.
                && (bounds.x..bounds.x + bounds.width).contains(&p.x)
                && (bounds.y..bounds.y + bounds.height).contains(&p.y))
            .then_some(p)
        };
        let points: [_; 8] = std::array::from_fn(project);
        for (i, p) in points.iter().enumerate() {
            for axis in [1, 2, 4] {
                if i & axis == 0
                    && let (Some(a), Some(b)) = (*p, points[i | axis])
                {
                    frame.lines.push((
                        a,
                        b,
                        if active { 2. } else { 1.5 },
                        if active {
                            [1., 0.65, 0.08, 1.]
                        } else {
                            [0.15, 0.58, 1., 1.]
                        },
                    ));
                }
            }
        }
    }
}
