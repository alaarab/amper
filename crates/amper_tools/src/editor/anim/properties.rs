//! The scene workspace uses an isolated editable pose. Only sidecar commits
//! persist. The original scene and its undo history stay with the host.
use super::*;
use amper_assets::tracks::{Interpolation, Target, ValueKey, ValueTrack};
use amper_edit::{Entity, Value};
use glam::EulerRot;
mod sequencer;
mod timeline;
pub(crate) use sequencer::Sequencer;

const CLIP: &str = "Scene";

pub(crate) fn transparent_material() -> amper_render::MaterialModule {
    use amper_render::{MaterialModule, MaterialPass, MaterialPhase, wgpu};
    let mut pass = MaterialPass::new(
        MaterialPhase::Transparent,
        "mesh_vertex",
        Some("preview_tint"),
    );
    pass.blend = Some(wgpu::BlendState::ALPHA_BLENDING);
    MaterialModule{
        label:"Scene preview tint".into(),
        passes:vec![pass],
        textures:vec![],
        source:r#"@fragment fn preview_tint(v: Fragment) -> @location(0) vec4<f32> {
            if v.payload_b.y > 0.0 { return v.payload_a; }
            let n = normalize(v.normal);
            var light = sample_sh(n) + frame.sun_color.rgb * max(dot(n, frame.sun_direction.xyz), 0.0);
            for (var i = 0u; i < 4u; i += 1u) {
                light += frame.extra_color[i].rgb * max(dot(n, frame.extra_direction[i].xyz), 0.0);
            }
            light += point_illumination(v.world, n) + baked_diffuse(v);
            return vec4(v.payload_a.rgb * light, v.payload_a.w);
        }"#.into(),
    }
}
type Selection = BTreeSet<(usize, usize)>;

fn read(e: &Entity, target: &Target) -> Option<(Vec<f64>, bool)> {
    let t = e.transform;
    let values = if let Some(name) = &target.component {
        match &e.components.get(name)?.get(&target.property)?.value {
            Value::Number(x) => vec![*x],
            Value::Int { value, .. } => vec![*value as f64],
            Value::Bool(x) => return Some((vec![f64::from(*x)], true)),
            Value::Vec2(v) => v.map(f64::from).to_vec(),
            Value::Vec3(v) => v.map(f64::from).to_vec(),
            Value::Color(v) => v.map(f64::from).to_vec(),
            _ => return None,
        }
    } else {
        match target.property.as_str() {
            "Position" => t.translation.as_dvec3().to_array().to_vec(),
            "Scale" => t.scale.as_dvec3().to_array().to_vec(),
            "Rotation" => {
                let (x, y, z) = t.rotation.to_euler(EulerRot::XYZ);
                [x, y, z].map(|v| f64::from(v.to_degrees())).to_vec()
            }
            _ => return None,
        }
    };
    Some((values, false))
}

fn apply(e: &mut Entity, target: &Target, values: &[f64]) -> Option<()> {
    if values.len() != read(e, target)?.0.len() {
        return None;
    }
    let v = |i: usize| values[i] as f32;
    if let Some(name) = &target.component {
        let f = e.components.get_mut(name)?.get_mut(&target.property)?;
        let integer = f.integer();
        let mut n = values[0];
        if let Some([lo, hi]) = f.range {
            n = n.clamp(lo, hi);
        }
        match &mut f.value {
            Value::Number(x) => *x = if integer { n.round() } else { n },
            Value::Int { value, .. } => *value = n.round() as i64,
            Value::Bool(b) => *b = n != 0.,
            Value::Vec2(x) => *x = [v(0), v(1)],
            Value::Vec3(x) => *x = [v(0), v(1), v(2)],
            Value::Color(x) => *x = [v(0), v(1), v(2), v(3)].map(|c| c.clamp(0., 1.)),
            _ => return None,
        }
    } else {
        let a = Vec3::new(v(0), v(1), v(2));
        if !a.is_finite() {
            return None;
        }
        match target.property.as_str() {
            "Position" => e.transform.translation = a,
            // Keep transforms invertible at an exact zero crossing.
            "Scale" => {
                e.transform.scale = Vec3::from_array(a.to_array().map(|v| {
                    if v.abs() < 1e-6 {
                        1e-6f32.copysign(v)
                    } else {
                        v
                    }
                }))
            }
            "Rotation" => {
                e.transform.rotation = Quat::from_euler(
                    EulerRot::XYZ,
                    a.x.to_radians(),
                    a.y.to_radians(),
                    a.z.to_radians(),
                )
            }
            _ => return None,
        }
    }
    Some(())
}

pub(crate) struct Timeline {
    events: Events,
    sequence_draft: Option<amper_edit::tree::AnimationDraft>,
    base: amper_edit::Document,
    applied: BTreeSet<Target>,
    frame: f32,
    playing: bool,
    snap: bool,
    selected: Selection,
    active: Option<usize>,
    clipboard: Vec<ValueTrack>,
    status: String,
    filter: String,
    filtering: bool,
    length: Option<String>,
    ctrl: bool,
    timeline_start: f32,
    zoom: f32,
    scroll: usize,
    channel: usize,
    curve: bool,
    drag: Option<timeline::Gesture>,
    dirty: bool,
    pub dt: std::rc::Rc<std::cell::Cell<f32>>,
}

impl Timeline {
    /// Build a timeline from the scene's entities and pending animation draft or saved sidecar.
    ///
    /// # Errors
    ///
    /// Reports draft or sidecar errors and tracks whose value dimensions disagree with the scene
    /// property. Boolean tracks require nearest interpolation and values of zero or one.
    pub fn open(scene: &dyn SceneAdapter) -> Result<Self, Error> {
        let path = scene.path().with_extension("anim.json");
        let draft = scene.animation_draft();
        let mut events = if let Some(bytes) = draft.map(|d| d.pending()).transpose()?.flatten() {
            Events::open(Some(path), String::from_utf8(bytes)?)?
        } else {
            Events::load(path)?
        };
        events.draft = draft.cloned();
        let base = scene
            .ids()
            .into_iter()
            .filter_map(|id| Some((id.clone(), scene.read(&id)?)))
            .collect();
        let mut timeline = Self::new(events, base);
        timeline.sequence_draft = scene.sequence_draft().cloned();
        if let Some(draft) = &timeline.sequence_draft {
            timeline.events.unsaved_paths = draft.changed_paths()?;
        }
        let mut missing = Vec::new();
        for track in timeline.tracks() {
            let target = &track.target;
            let Some((values, flag)) = timeline
                .base
                .get(&target.node)
                .and_then(|e| read(e, target))
            else {
                missing.push(format!("{} / {}", target.node, target.property));
                continue;
            };
            if track.keys[0].values.len() != values.len()
                || (flag
                    && (track.mode != Interpolation::Nearest
                        || track.keys.iter().any(|k| !matches!(k.values[0], 0. | 1.))))
            {
                return Err(
                    format!("Invalid track for {} / {}", target.node, target.property).into(),
                );
            }
        }
        if !missing.is_empty() {
            timeline.status = format!("Unresolved: {}", missing.join(", "));
        }
        Ok(timeline)
    }
    fn new(events: Events, base: amper_edit::Document) -> Self {
        Self {
            events,
            sequence_draft: None,
            base,
            applied: BTreeSet::new(),
            frame: 0.,
            playing: false,
            snap: true,
            selected: Selection::new(),
            active: None,
            clipboard: vec![],
            status: String::new(),
            filter: String::new(),
            filtering: false,
            length: None,
            ctrl: false,
            timeline_start: 0.,
            zoom: 1.,
            scroll: 0,
            channel: 0,
            curve: false,
            drag: None,
            dirty: true,
            dt: Default::default(),
        }
    }
    /// Copy the base entities into an isolated JSON scene for preview edits.
    pub fn preview(&self) -> JsonScene {
        JsonScene::new(Default::default(), self.base.clone())
    }
    fn tracks(&self) -> &[ValueTrack] {
        self.events.data.clips.get(CLIP).map_or(&[], |c| &c.tracks)
    }
    fn end(&self) -> f32 {
        self.events
            .data
            .clips
            .get(CLIP)
            .map_or(u32::from(self.events.data.fps) * 4, |c| c.frames)
            .max(1) as f32
    }
    fn seek(&mut self, frame: f32) {
        self.playing = false;
        self.frame = if self.snap { frame.round() } else { frame }.clamp(0., self.end());
        self.dirty = true;
    }
    fn sample(&mut self, scene: &mut dyn SceneAdapter) -> Result<(), Error> {
        if !self.dirty {
            return Ok(());
        }
        let current: BTreeSet<_> = self
            .tracks()
            .iter()
            .filter(|t| {
                self.base
                    .get(&t.target.node)
                    .and_then(|e| read(e, &t.target))
                    .is_some()
            })
            .map(|t| t.target.clone())
            .collect();
        let mut changes = std::collections::BTreeMap::new();
        let mut stage = |target: &Target, values: &[f64]| -> Result<(), Error> {
            let node = &target.node;
            let entity = changes
                .entry(node.clone())
                .or_insert_with(|| scene.read(node));
            if entity
                .as_mut()
                .and_then(|e| apply(e, target, values))
                .is_none()
            {
                return Err(format!("Missing or incompatible {node} / {}", target.property).into());
            }
            Ok(())
        };
        for target in self.applied.difference(&current) {
            let original = self
                .base
                .get(&target.node)
                .and_then(|e| read(e, target))
                .ok_or("Missing base property")?;
            stage(target, &original.0)?;
        }
        if let Some(clip) = self.events.data.clips.get(CLIP) {
            amper_anim::properties::sample(clip, self.frame, |target, values| {
                if current.contains(target) {
                    stage(target, values)
                } else {
                    Ok(())
                }
            })?;
        }
        // The editor batch writer rolls back earlier nodes if an adapter refuses a write.
        amper_edit::History::default().batch(scene, changes, false)?;
        self.applied = current;
        self.dirty = false;
        Ok(())
    }
    fn save(&mut self, mut tracks: Vec<ValueTrack>, selection: Selection) -> Result<(), Error> {
        tracks.retain(|t| !t.keys.is_empty());
        self.events.tracks(CLIP, self.end() as u32, &tracks)?;
        self.changed(selection);
        Ok(())
    }
    fn resize(&mut self, frames: u32) -> Result<(), Error> {
        if !(1..=999999).contains(&frames) {
            return Err("Enter 1 to 999999 frames".into());
        }
        let tracks = self.tracks().to_vec();
        self.events.tracks(CLIP, frames, &tracks)?;
        self.changed(self.selected.clone());
        Ok(())
    }
    fn changed(&mut self, selection: Selection) {
        self.frame = self.frame.min(self.end());
        let next = selection.first().map(|p| p.0);
        if self.active != next || selection.iter().any(|&(i, _)| Some(i) != next) {
            self.curve = false;
            self.channel = 0;
        }
        self.active = next;
        self.selected = selection;
        self.playing = false;
        self.dirty = true;
        self.status = if self
            .events
            .draft
            .as_ref()
            .is_some_and(|draft| draft.is_pending())
        {
            "Save scene to keep keys"
        } else {
            "Saved"
        }
        .into();
        if self.active.is_none() {
            self.curve = false;
        }
    }
    fn insert(&mut self, target: Target, e: &Entity) -> Result<(), Error> {
        let (values, flag) = read(e, &target).ok_or("Property unavailable")?;
        if self
            .base
            .get(&target.node)
            .and_then(|e| read(e, &target))
            .is_none()
        {
            return Err("Add this property before opening F8".into());
        }
        let mut tracks = self.tracks().to_vec();
        let i = tracks
            .iter()
            .position(|t| t.target == target)
            .unwrap_or_else(|| {
                tracks.push(ValueTrack {
                    target,
                    mode: if flag {
                        Interpolation::Nearest
                    } else {
                        Interpolation::Linear
                    },
                    keys: vec![],
                });
                tracks.len() - 1
            });
        self.seek(self.frame);
        let t = &mut tracks[i];
        let mut key = ValueKey::new(self.frame, values);
        if let Some(old) = t.keys.iter().find(|k| k.frame == self.frame) {
            key.ease = old.ease;
            key.handles.clone_from(&old.handles);
        }
        let j = t.insert(key);
        self.channel = 0;
        self.curve = false;
        self.save(tracks, [(i, j)].into())?;
        self.filter.clear();
        self.scroll = self
            .tracks()
            .iter()
            .filter(|t| t.target < self.tracks()[i].target)
            .count()
            .saturating_sub(3);
        Ok(())
    }
    fn picked(&self) -> Vec<ValueTrack> {
        self.tracks()
            .iter()
            .enumerate()
            .filter_map(|(i, t)| {
                let keys: Vec<_> = self
                    .selected
                    .range((i, 0)..=(i, usize::MAX))
                    .map(|&(_, j)| t.keys[j].clone())
                    .collect();
                (!keys.is_empty()).then(|| ValueTrack {
                    target: t.target.clone(),
                    mode: t.mode,
                    keys,
                })
            })
            .collect()
    }
    fn edit(&mut self, op: Edit) -> Result<(), Error> {
        let mut tracks = self.tracks().to_vec();
        let mut selection = self.selected.clone();
        match op {
            Edit::Mode(i, mode) => {
                tracks[i].mode = mode;
                self.save(tracks, selection)?;
                self.active = Some(i);
                return Ok(());
            }
            Edit::Ease => {
                for &(i, j) in &selection {
                    let k = &mut tracks[i].keys[j];
                    k.ease = if k.ease == 1. {
                        2.
                    } else if k.ease == 2. {
                        -2.
                    } else {
                        1.
                    };
                }
            }
            Edit::Handle(i, j, side, point) => {
                let t = &mut tracks[i];
                t.mode = Interpolation::Cubic;
                let k = &mut t.keys[j];
                k.handles.resize(k.values.len(), [[1. / 3., 0.]; 2]);
                k.handles[self.channel][side] = point;
            }
            Edit::Move(..) | Edit::Delete | Edit::Paste => {
                let mut incoming = if matches!(op, Edit::Paste) {
                    self.clipboard.clone()
                } else {
                    self.picked()
                };
                let (lo, hi) = incoming
                    .iter()
                    .flat_map(|t| &t.keys)
                    .fold((f32::INFINITY, 0f32), |(a, b), k| {
                        (a.min(k.frame), b.max(k.frame))
                    });
                if !lo.is_finite() {
                    return Err("No keys selected or copied".into());
                }
                if !matches!(op, Edit::Paste) {
                    for &(i, j) in selection.iter().rev() {
                        tracks[i].keys.remove(j);
                    }
                }
                selection.clear();
                if !matches!(op, Edit::Delete) {
                    let delta = if let Edit::Move(d, _) = op {
                        d
                    } else {
                        self.frame - lo
                    };
                    if matches!(op, Edit::Paste) && hi - lo > self.end() - self.frame {
                        return Err("Paste exceeds clip length".into());
                    }
                    let delta = delta.clamp(-lo, self.end() - hi);
                    for mut source in incoming.drain(..) {
                        let i = tracks
                            .iter()
                            .position(|t| t.target == source.target)
                            .unwrap_or_else(|| {
                                tracks.push(ValueTrack {
                                    target: source.target.clone(),
                                    mode: source.mode,
                                    keys: vec![],
                                });
                                tracks.len() - 1
                            });
                        for mut k in source.keys.drain(..) {
                            if let Edit::Move(_, dy) = op
                                && dy != 0.
                            {
                                let value = k
                                    .values
                                    .get_mut(self.channel)
                                    .ok_or("Invalid curve channel")?;
                                *value += dy;
                            }
                            k.frame = (k.frame + delta).clamp(0., self.end());
                            let j = tracks[i].insert(k);
                            selection.insert((i, j));
                        }
                    }
                }
            }
        }
        self.save(tracks, selection)?;
        if matches!(op, Edit::Paste) {
            self.filter.clear();
            self.scroll = 0;
        }
        Ok(())
    }
}

enum Edit {
    Mode(usize, Interpolation),
    Ease,
    Handle(usize, usize, usize, [f64; 2]),
    Move(f32, f64),
    Delete,
    Paste,
}

impl Timeline {
    /// Replace the working timeline with studio sample tracks for a curve or timeline
    /// screenshot.
    ///
    /// # Errors
    ///
    /// Reports missing sample nodes and failures creating the example tracks.
    pub fn capture(&mut self, curve: bool) -> Result<(), Error> {
        self.events = Events::open(None, r#"{"version":2,"fps":30,"clips":{}}"#.into())?;
        for (node, component, property) in [
            ("stage/block", None, "Position"),
            ("stage/block", None, "Rotation"),
            ("stage/block", Some("Appearance"), "tint"),
            ("stage/upright", None, "Scale"),
        ] {
            let target = Target {
                node: node.into(),
                component: component.map(String::from),
                property: property.into(),
            };
            let mut e = self.base.get(node).ok_or("Use the studio sample")?.clone();
            for &f in if property == "Scale" && !curve {
                &[0., 30., 30.25, 30.5, 75., 120.][..]
            } else {
                &[0., 30., 75., 120.][..]
            } {
                self.frame = f;
                e.transform.translation.x = if f == 30. {
                    2.5
                } else if f == 75. {
                    -0.25
                } else {
                    1.
                };
                let weight = if f == 30. {
                    1.
                } else if f == 75. {
                    0.5
                } else {
                    0.
                };
                e.transform.rotation = Quat::from_rotation_y(weight * 0.85);
                e.transform.scale.y = self.base[node].transform.scale.y * (1. + weight * 0.14);
                if let Some(tint) = e
                    .components
                    .get_mut("Appearance")
                    .and_then(|c| c.get_mut("tint"))
                {
                    tint.value = Value::Color([
                        0.96 - 0.8 * weight,
                        0.48 + 0.25 * weight,
                        0.16 + 0.8 * weight,
                        if f == 0. { 0.25 } else { 1. },
                    ]);
                }
                self.insert(target.clone(), &e)?;
            }
        }
        self.active = Some(0);
        self.selected = [(0, 1)].into();
        self.edit(Edit::Mode(0, Interpolation::Cubic))?;
        self.curve = curve;
        self.seek(42.);
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn target(property: &str) -> Target {
        Target {
            node: "node".into(),
            component: None,
            property: property.into(),
        }
    }
    #[test]
    fn edits_persist_as_single_undo_steps() -> Result<(), Error> {
        let dir = tempfile::tempdir()?;
        let path = dir.path().join("studio.anim.json");
        let old = r#"{"version":1,"fps":30,"clips":{"Scene":{"frames":120,"custom":1.000,"events":[{"name":"tick","frame":1}]}}}"#;
        std::fs::write(&path, old)?;
        let mut t = Timeline::new(
            Events::load(path.clone())?,
            [("node".into(), Entity::default())].into(),
        );
        let mut e = Entity::default();
        let mut steps = vec![std::fs::read_to_string(&path)?];
        for (property, frame) in [("Position", 0.), ("Position", 20.), ("Scale", 20.)] {
            t.seek(frame);
            e.transform.translation.x = frame;
            t.insert(target(property), &e)?;
            steps.push(std::fs::read_to_string(&path)?);
        }
        t.selected = [(0, 0)].into();
        for op in [
            Edit::Mode(0, Interpolation::Cubic),
            Edit::Ease,
            Edit::Handle(0, 0, 1, [0.25, 3.]),
        ] {
            t.edit(op)?;
            steps.push(std::fs::read_to_string(&path)?);
        }
        t.selected = [(0, 1), (1, 0)].into();
        t.clipboard = t.picked();
        t.seek(40.);
        for op in [Edit::Paste, Edit::Move(10., 0.), Edit::Delete] {
            t.edit(op)?;
            steps.push(std::fs::read_to_string(&path)?);
            assert_eq!(t.events.data, Events::load(path.clone())?.data);
        }
        assert!(t.resize(1).is_err());
        t.resize(180)?;
        steps.push(std::fs::read_to_string(&path)?);
        assert!(steps.last().unwrap().contains("1.000"));
        for before in steps.iter().rev().skip(1) {
            t.history(false)?;
            assert_eq!(&std::fs::read_to_string(&path)?, before);
        }
        for after in steps.iter().skip(1) {
            t.history(true)?;
            assert_eq!(&std::fs::read_to_string(&path)?, after);
        }
        Ok(())
    }
    #[test]
    fn scrub_pose_and_restore_last_deleted_property() -> Result<(), Error> {
        let events = Events::open(None, r#"{"version":2,"fps":30,"clips":{}}"#.into())?;
        let mut e = Entity::default();
        e.components.insert("Appearance".into(), appearance());
        let mut t = Timeline::new(events, [("node".into(), e.clone())].into());
        let mut preview = t.preview();
        let mut tint = target("tint");
        tint.component = Some("Appearance".into());
        for frame in [0., 30.] {
            t.seek(frame);
            e.transform.translation.x = frame;
            e.components
                .get_mut("Appearance")
                .unwrap()
                .get_mut("tint")
                .unwrap()
                .value = Value::Color([frame / 30.; 4]);
            t.insert(target("Position"), &e)?;
            t.insert(tint.clone(), &e)?;
        }
        t.seek(15.);
        t.sample(&mut preview)?;
        let entity = preview.read("node").unwrap();
        assert_eq!(entity.transform.translation.x, 15.);
        assert_eq!(read(&entity, &tint).unwrap().0, vec![0.5; 4]);
        t.selected = [(0, 0), (0, 1)].into();
        t.edit(Edit::Delete)?;
        t.sample(&mut preview)?;
        assert_eq!(preview.read("node").unwrap().transform.translation.x, 0.);
        t.history(false)?;
        t.sample(&mut preview)?;
        assert_eq!(preview.read("node").unwrap().transform.translation.x, 15.);
        Ok(())
    }
}

#[cfg(test)]
fn click_position_keys(
    project: EditorProject,
    scene: JsonScene,
    dest: &str,
) -> Result<Headless<Desktop>, Error> {
    use amper_client::headless::{ScriptAction, ScriptFrame};
    let mut host = Headless::new(
        HeadlessConfig {
            size: [1440, 900],
            gpu: Gpu::None,
            ..Default::default()
        },
        |cx| {
            let mut desktop = Desktop::new(cx, project, Box::new(scene), vec![])?;
            desktop.editor.selected = Some(dest.into());
            desktop.toggle_tracks(None)?;
            Ok(desktop)
        },
    )?;
    let action = host.game().pointer;
    for (frame, x, y, held) in [
        (1, 1103., 130., true),
        (2, 1103., 130., false),
        (3, 643., 653., true),
        (4, 643., 653., false),
        (5, 1103., 130., true),
        (6, 1103., 130., false),
    ] {
        host.input().set_cursor_pixels(frame, Vec2::new(x, y));
        host.input().set_frame(
            frame,
            ScriptFrame {
                actions: vec![ScriptAction {
                    action,
                    held,
                    axis: Vec2::ZERO,
                }],
                ..Default::default()
            },
        );
    }
    host.step(8);
    use winit::keyboard::KeyCode::{ControlLeft, KeyY, KeyZ};
    host.key(&KeyStroke::text(ControlLeft, "", true));
    for (key, expected) in [(KeyZ, 1), (KeyY, 2)] {
        host.key(&KeyStroke::text(key, "", true));
        host.key(&KeyStroke::text(key, "", false));
        host.step(1);
        let base = host.game().backup.as_ref().unwrap();
        assert_eq!(
            Timeline::open(base.scene.as_ref())?
                .tracks()
                .iter()
                .find(|track| track.target.node == dest && track.target.property == "Position")
                .unwrap()
                .keys
                .len(),
            expected
        );
    }
    host.key(&KeyStroke::text(ControlLeft, "", false));
    host.game().toggle_tracks(None)?;
    Ok(host)
}

#[test]
fn inspector_click_creates_a_scene_sidecar() -> Result<(), Error> {
    let project = EditorProject::load(
        &Path::new(env!("CARGO_MANIFEST_DIR")).join("../../examples/editor/project.json"),
    )?;
    let dir = tempfile::tempdir()?;
    let path = dir.path().join("studio.json");
    std::fs::copy(project.scene(Path::new("studio.json"))?, &path)?;
    let before = std::fs::read(&path)?;
    let scene = JsonScene::load_checked(path.clone())?;
    click_position_keys(project, scene, "stage/block")?;
    assert_eq!(std::fs::read(&path)?, before);
    let events = Events::load(path.with_extension("anim.json"))?;
    let track = &events.data.clips[CLIP].tracks[0];
    assert_eq!(track.target.node, "stage/block");
    assert_eq!(track.target.property, "Position");
    assert_eq!(track.keys.len(), 2);
    assert_eq!(track.keys[1].frame, 30.);
    Ok(())
}

#[test]
fn editor_first_key_delete_shortcut_detaches_keys() -> Result<(), Error> {
    let project = EditorProject::load(
        &Path::new(env!("CARGO_MANIFEST_DIR")).join("../../examples/editor/project.json"),
    )?;
    let dir = tempfile::tempdir()?;
    let path = dir.path().join("studio.json");
    std::fs::copy(project.scene(Path::new("studio.json"))?, &path)?;
    let mut scene = JsonScene::load_checked(&path)?;
    let entity = scene.read("stage/block").unwrap();
    scene.spawn("created", entity)?;
    let mut host = click_position_keys(project, scene, "created")?;
    for (key, present) in [(Delete, false), (KeyZ, true), (KeyY, false)] {
        host.key(&KeyStroke::text(key, "", true));
        host.step(1);
        host.key(&KeyStroke::text(key, "", false));
        host.step(1);
        let scene = host.game().scene.as_ref();
        assert_eq!(scene.read("created").is_some(), present);
        assert_eq!(!Timeline::open(scene)?.tracks().is_empty(), present);
    }
    let d = host.game();
    d.editor
        .history
        .set(d.scene.as_mut(), "created", Some(Default::default()))?;
    d.scene.save()?;
    assert!(
        Timeline::open(&JsonScene::load_checked(&path)?)?
            .tracks()
            .is_empty()
    );
    Ok(())
}
#[test]
fn editor_first_key_preserves_preexisting_orphan() -> Result<(), Error> {
    orphan_history("Position", "stage/block")
}
#[test]
fn editor_first_key_restores_original_keys() -> Result<(), Error> {
    orphan_history("Position", "created")
}
#[test]
fn editor_first_key_keeps_another_property() -> Result<(), Error> {
    orphan_history("Rotation", "created")
}
#[cfg(test)]
fn orphan_history(property: &str, dest: &str) -> Result<(), Error> {
    let project = EditorProject::load(
        &Path::new(env!("CARGO_MANIFEST_DIR")).join("../../examples/editor/project.json"),
    )?;
    let dir = tempfile::tempdir()?;
    let path = dir.path().join("studio.json");
    std::fs::copy(project.scene(Path::new("studio.json"))?, &path)?;
    let scene = JsonScene::load_checked(&path)?;
    let entity = scene.read("stage/block").unwrap();
    Timeline::open(&scene)?.insert(
        Target {
            node: "stage/block".into(),
            component: None,
            property: property.into(),
        },
        &entity,
    )?;
    let file = path.with_extension("anim.json");
    std::fs::write(
        &file,
        std::fs::read_to_string(&file)?.replace("stage/block", "created"),
    )?;
    let mut scene = JsonScene::load_checked(&path)?;
    let original = Timeline::open(&scene)?.tracks()[0].clone();
    let mut history = amper_edit::History::default();
    history.set(&mut scene, "created", Some(entity))?;
    let mut host = click_position_keys(project, scene, dest)?;
    let scene = host.game().scene.as_mut();
    history.undo(scene)?;
    scene.save()?;
    let t = Timeline::open(&JsonScene::load_checked(&path)?)?;
    assert_eq!(t.tracks().len(), if dest == "created" { 1 } else { 2 });
    assert!(t.tracks().contains(&original));
    Ok(())
}

#[test]
fn editor_first_key_does_not_follow_a_reused_name() -> Result<(), Error> {
    creation_history(false)
}
#[test]
fn editor_first_key_is_removed_after_saved_creation_undo() -> Result<(), Error> {
    creation_history(true)
}
#[cfg(test)]
fn creation_history(saved: bool) -> Result<(), Error> {
    let project = EditorProject::load(
        &Path::new(env!("CARGO_MANIFEST_DIR")).join("../../examples/editor/project.json"),
    )?;
    let dir = tempfile::tempdir()?;
    let path = dir.path().join("studio.json");
    std::fs::copy(project.scene(Path::new("studio.json"))?, &path)?;
    let mut scene = JsonScene::load_checked(&path)?;
    let mut history = amper_edit::History::default();
    let entity = scene.read("stage/block").unwrap();
    history.set(&mut scene, "created", Some(entity))?;
    let mut host = click_position_keys(project, scene, "created")?;
    let scene = host.game().scene.as_mut();
    if saved {
        scene.save()?;
    }
    history.undo(scene)?;
    if !saved {
        history.set(scene, "created", Some(Default::default()))?;
    }
    scene.save()?;
    let reopened = JsonScene::load_checked(&path)?;
    assert!(Timeline::open(&reopened)?.tracks().is_empty());
    if saved {
        history.redo(scene)?;
        scene.save()?;
        assert_eq!(
            Timeline::open(&JsonScene::load_checked(&path)?)?.tracks()[0]
                .keys
                .len(),
            2
        );
    }
    Ok(())
}

#[test]
fn editor_first_key_discard_keeps_existing_tracks() -> Result<(), Error> {
    let project = EditorProject::load(
        &Path::new(env!("CARGO_MANIFEST_DIR")).join("../../examples/editor/project.json"),
    )?;
    let dir = tempfile::tempdir()?;
    let path = dir.path().join("studio.json");
    let file = path.with_extension("anim.json");
    std::fs::copy(project.scene(Path::new("studio.json"))?, &path)?;
    let mut scene = JsonScene::load_checked(&path)?;
    let entity = scene.read("stage/block").unwrap();
    Timeline::open(&scene)?.insert(
        Target {
            node: "stage/block".into(),
            component: None,
            property: "Position".into(),
        },
        &entity,
    )?;
    let before = std::fs::read(&file)?;
    scene.spawn("created", entity)?;
    let mut host = click_position_keys(project, scene, "created")?;
    host.game().finish_close(false)?;
    drop(host);
    assert_eq!(std::fs::read(&file)?, before);
    let reopened = JsonScene::load_checked(&path)?;
    assert!(reopened.read("created").is_none());
    assert_eq!(Timeline::open(&reopened)?.tracks().len(), 1);
    Ok(())
}

#[test]
fn editor_first_key() -> Result<(), Error> {
    for existing in [false, true] {
        for dest in ["stage/new", "created", "block"] {
            let project = EditorProject::load(
                &Path::new(env!("CARGO_MANIFEST_DIR")).join("../../examples/editor/project.json"),
            )?;
            let dir = tempfile::tempdir()?;
            let path = dir.path().join("studio.json");
            std::fs::copy(project.scene(Path::new("studio.json"))?, &path)?;
            let before = std::fs::read(&path)?;
            let file = path.with_extension("anim.json");
            if existing {
                std::fs::write(&file, r#"{"version":1,"fps":30,"clips":{}}"#)?;
            }
            let original = std::fs::read(&file).ok();
            let mut scene = JsonScene::load_checked(path.clone())?;
            let mut history = amper_edit::History::default();
            match dest {
                "stage/new" => {
                    amper_edit::tree::rename(&mut scene, &mut history, "stage/block", "stage/new")?
                }
                "created" => {
                    let e = scene.read("stage/block").unwrap();
                    history.batch(&mut scene, [(dest.into(), Some(e))].into(), false)?;
                }
                _ => {
                    amper_edit::tree::move_selection(
                        &mut scene,
                        &mut history,
                        &["stage/block".into()],
                        None,
                    )?;
                }
            };
            let mut host = click_position_keys(project, scene, dest)?;
            assert_eq!(std::fs::read(&path)?, before);
            assert_eq!(std::fs::read(&file).ok(), original);
            assert!(
                Timeline::open(&JsonScene::load_checked(&path)?)?
                    .tracks()
                    .is_empty()
            );
            let scene = host.game().scene.as_mut();
            assert_eq!(Timeline::open(scene)?.tracks()[0].target.node, dest);
            if dest == "created" {
                history.undo(scene)?;
                assert!(Timeline::open(scene)?.tracks().is_empty());
                assert_eq!(std::fs::read(&file).ok(), original);
                history.redo(scene)?;
            }
            std::fs::write(&file, b"external")?;
            assert!(scene.save().is_err());
            assert_eq!(std::fs::read(&file)?, b"external");
            if let Some(old) = &original {
                std::fs::write(&file, old)?;
            } else {
                std::fs::remove_file(&file)?;
            }
            std::fs::write(&path, b"external scene")?;
            assert!(scene.save().is_err());
            assert_eq!(std::fs::read(&file).ok(), original);
            std::fs::write(&path, &before)?;
            scene.save()?;
            let events = Events::load(file)?;
            let track = &events.data.clips[CLIP].tracks[0];
            assert_eq!(track.target.node, dest);
            assert_eq!(track.target.property, "Position");
            assert_eq!(track.keys.len(), 2);
            assert_eq!(track.keys[1].frame, 30.);
            history.undo(scene)?;
            assert!(scene.read(dest).is_none());
            history.redo(scene)?;
            assert_eq!(Timeline::open(scene)?.tracks()[0].target.node, dest);
        }
    }
    Ok(())
}

#[cfg(test)]
mod regressions {
    use super::*;
    fn fixture() -> Result<(Timeline, Entity), Error> {
        let mut e = Entity::default();
        e.components.insert("Appearance".into(), appearance());
        let events = Events::open(None, r#"{"version":2,"fps":30,"clips":{}}"#.into())?;
        Ok((
            Timeline::new(
                events,
                [("a".into(), e.clone()), ("b".into(), e.clone())].into(),
            ),
            e,
        ))
    }
    fn binding(node: &str, property: &str) -> Target {
        Target {
            node: node.into(),
            component: Some("Appearance".into()),
            property: property.into(),
        }
    }
    #[test]
    fn selection_and_paste_are_safe_across_curve_channels() -> Result<(), Error> {
        let (mut t, e) = fixture()?;
        t.insert(binding("a", "visible"), &e)?;
        t.clipboard = t.picked();
        t.insert(binding("a", "tint"), &e)?;
        t.selected.insert((0, 0));
        t.toggle_curve(1);
        assert_eq!(t.selected, [(1, 0)].into());
        t.channel = 3;
        t.seek(10.);
        t.filter = "tint".into();
        t.edit(Edit::Paste)?;
        assert!(t.filter.is_empty());
        assert!(!t.curve);
        assert_eq!(t.channel, 0);
        assert_eq!(t.tracks()[0].mode, Interpolation::Nearest);
        t.selected = [(0, 0), (0, 1), (1, 0)].into();
        t.clipboard = t.picked();
        t.edit(Edit::Delete)?;
        t.resize(5)?;
        assert!(t.edit(Edit::Paste).is_err());
        assert!(t.tracks().is_empty());
        Ok(())
    }

    #[test]
    fn missing_binding_rejects_whole_pose_and_retries() -> Result<(), Error> {
        let (mut t, mut e) = fixture()?;
        let mut scene = t.preview();
        e.components
            .get_mut("Appearance")
            .unwrap()
            .get_mut("visible")
            .unwrap()
            .value = Value::Bool(false);
        for id in ["a", "b"] {
            t.insert(binding(id, "visible"), &e)?;
        }
        let b = scene.entities.remove("b").unwrap();
        assert!(t.sample(&mut scene).is_err());
        assert!(t.dirty);
        assert_eq!(
            read(&scene.entities["a"], &binding("a", "visible"))
                .unwrap()
                .0,
            [1.]
        );
        scene.entities.insert("b".into(), b);
        t.sample(&mut scene)?;
        assert_eq!(
            read(&scene.entities["a"], &binding("a", "visible"))
                .unwrap()
                .0,
            [0.]
        );
        Ok(())
    }

    #[test]
    fn critic_orphan_track() -> Result<(), Error> {
        let dir = tempfile::tempdir()?;
        let (t, mut e) = fixture()?;
        let mut scene = t.preview();
        scene.path = dir.path().join("stage.json");
        let mut timeline = Timeline::open(&scene)?;
        e.components
            .get_mut("Appearance")
            .unwrap()
            .get_mut("visible")
            .unwrap()
            .value = Value::Bool(false);
        for node in ["a", "b"] {
            timeline.insert(binding(node, "visible"), &e)?;
        }
        scene.entities.remove("a");
        let mut t = Timeline::open(&scene)?;
        assert_eq!(t.tracks().len(), 2);
        t.sample(&mut scene)?;
        assert_eq!(
            read(&scene.entities["b"], &binding("b", "visible"))
                .unwrap()
                .0,
            [0.]
        );
        Ok(())
    }
    #[test]
    fn critic_rename_timeline() -> Result<(), Error> {
        let dir = tempfile::tempdir()?;
        let (t, e) = fixture()?;
        let mut scene = t.preview();
        scene.path = dir.path().join("stage.json");
        let mut timeline = Timeline::open(&scene)?;
        timeline.insert(binding("a", "visible"), &e)?;
        timeline.insert(binding("b", "visible"), &e)?;
        scene.save()?;
        let mut scene = JsonScene::load_checked(&scene.path)?;
        let mut history = amper_edit::History::default();
        amper_edit::tree::rename(&mut scene, &mut history, "a", "lead")?;
        assert!(
            Timeline::open(&scene)?
                .tracks()
                .iter()
                .any(|t| t.target.node == "lead")
        );
        history.undo(&mut scene)?;
        assert!(
            Timeline::open(&scene)?
                .tracks()
                .iter()
                .any(|t| t.target.node == "a")
        );
        history.redo(&mut scene)?;
        assert!(
            Timeline::open(&scene)?
                .tracks()
                .iter()
                .any(|t| t.target.node == "lead")
        );
        let mut timeline = Timeline::open(&scene)?;
        timeline.seek(5.);
        timeline.insert(binding("lead", "visible"), &e)?;
        history.undo(&mut scene)?;
        let reopened = Timeline::open(&scene)?;
        assert!(
            reopened
                .tracks()
                .iter()
                .any(|t| t.target.node == "a" && t.keys.len() == 2)
        );
        history.redo(&mut scene)?;
        scene.save()?;
        let reopened = Timeline::open(&scene)?;
        assert!(
            reopened
                .tracks()
                .iter()
                .any(|t| t.target.node == "lead" && t.keys.len() == 2)
        );
        let path = scene.path.with_extension("anim.json");
        let saved = std::fs::read(&path)?;
        std::fs::write(&path, [saved.as_slice(), b"\n"].concat())?;
        assert!(history.undo(&mut scene).is_err());
        assert!(scene.read("lead").is_some());
        std::fs::write(&path, saved)?;
        history.undo(&mut scene)?;
        assert!(scene.read("a").is_some());
        history.redo(&mut scene)?;
        scene.entities.remove("lead");
        let mut t = Timeline::open(&scene)?;
        assert_eq!(t.tracks().len(), 2);
        t.sample(&mut scene)?;
        Ok(())
    }
    #[test]
    fn critic_first_key_after_rename() -> Result<(), Error> {
        let dir = tempfile::tempdir()?;
        let (t, e) = fixture()?;
        let mut scene = t.preview();
        scene.path = dir.path().join("stage.json");
        scene.save()?;
        let mut scene = JsonScene::load_checked(&scene.path)?;
        let mut history = amper_edit::History::default();
        amper_edit::tree::rename(&mut scene, &mut history, "a", "lead")?;
        Timeline::open(&scene)?.insert(binding("lead", "visible"), &e)?;
        history.undo(&mut scene)?;
        assert_eq!(Timeline::open(&scene)?.tracks()[0].target.node, "a");
        history.redo(&mut scene)?;
        assert_eq!(Timeline::open(&scene)?.tracks()[0].target.node, "lead");
        Ok(())
    }

    #[test]
    fn critic_rename_back_retains_keys() -> Result<(), Error> {
        let dir = tempfile::tempdir()?;
        let (t, e) = fixture()?;
        let mut scene = t.preview();
        scene.path = dir.path().join("stage.json");
        scene.save()?;
        let mut scene = JsonScene::load_checked(&scene.path)?;
        let mut history = amper_edit::History::default();
        Timeline::open(&scene)?.insert(binding("a", "visible"), &e)?;
        amper_edit::tree::rename(&mut scene, &mut history, "a", "lead")?;
        let mut timeline = Timeline::open(&scene)?;
        timeline.seek(8.);
        timeline.insert(binding("lead", "visible"), &e)?;
        amper_edit::tree::rename(&mut scene, &mut history, "lead", "a")?;
        assert_eq!(scene.encode()?, std::fs::read(&scene.path)?);
        let reopened = JsonScene::load_checked(&scene.path)?;
        assert_eq!(Timeline::open(&reopened)?.tracks()[0].keys.len(), 2);
        Ok(())
    }
    #[test]
    fn malformed_bindings_do_not_open() -> Result<(), Error> {
        let dir = tempfile::tempdir()?;
        let (t, _) = fixture()?;
        let mut scene = t.preview();
        scene.path = dir.path().join("stage.json");
        let mut events = Events::load(scene.path.with_extension("anim.json"))?;
        for name in ["tint", "visible"] {
            let track = ValueTrack {
                target: binding("a", name),
                mode: Interpolation::Linear,
                keys: vec![ValueKey::new(0., vec![0.])],
            };
            events.tracks(CLIP, 30, &[track])?;
            assert!(Timeline::open(&scene).is_err());
        }
        Ok(())
    }
}

#[test]
#[ignore = "requires a GPU adapter"]
fn animated_alpha_changes_preview_pixels() -> Result<(), Error> {
    let project = EditorProject::load(
        &Path::new(env!("CARGO_MANIFEST_DIR")).join("../../examples/editor/project.json"),
    )?;
    let mut entity = Entity::default();
    let mut fields = appearance();
    fields.remove("asset");
    entity.components.insert("Appearance".into(), fields);
    let mut t = Timeline::new(
        Events::open(None, r#"{"version":2,"fps":30,"clips":{}}"#.into())?,
        [("box".into(), entity.clone())].into(),
    );
    for frame in [0., 30.] {
        t.seek(frame);
        entity
            .components
            .get_mut("Appearance")
            .unwrap()
            .get_mut("tint")
            .unwrap()
            .value = Value::Color([1., 0., 0., frame / 30.]);
        t.insert(
            Target {
                node: "box".into(),
                component: Some("Appearance".into()),
                property: "tint".into(),
            },
            &entity,
        )?;
    }
    let mut host = Headless::new(
        HeadlessConfig {
            size: [1440, 900],
            gpu: Gpu::Any,
            ..Default::default()
        },
        |cx| {
            let mut desktop = Desktop::new(cx, project, Box::new(t.preview()), vec![])?;
            // The desktop only applies animated appearance overrides in track preview.
            desktop.backup = Some(super::super::SceneBackup {
                cinematic: false,
                shot: Default::default(),
                scene: Box::new(t.preview()),
                history: Default::default(),
                panels: vec![],
                dt: t.dt.clone(),
            });
            desktop.editor.selected = None;
            Ok(desktop)
        },
    )?;
    let mut samples = vec![];
    for frame in [0., 9., 21., 30.] {
        t.seek(frame);
        t.sample(host.game().scene.as_mut())?;
        host.step(4);
        // The viewport center moves with the docks. Measure red coverage
        // across the central viewport, away from inspector and tree labels.
        let shot = host.try_screenshot()?;
        let red: u64 = shot
            .rgba
            .as_chunks::<4>()
            .0
            .iter()
            .enumerate()
            .filter(|(i, _)| (320..1060).contains(&(i % 1440)) && (90..650).contains(&(i / 1440)))
            .map(|(_, p)| u64::from(p[0].saturating_sub(p[1])))
            .sum();
        samples.push(red);
    }
    assert!(samples.windows(2).all(|w| w[0] < w[1]), "{samples:?}");
    Ok(())
}
