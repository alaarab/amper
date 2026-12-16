use super::*;
use amper_render::Decal;

impl Editor {
    /// Register once when opening a viewport. Hosts can filter the palette.
    pub fn register_decal(&mut self) {
        if self.templates.contains_key("Decal") {
            return;
        }
        let mut fields: Component = Component::new();
        let d = Decal::default();
        macro_rules! field {
            ($name:ident,$kind:ty) => {
                fields.insert(
                    stringify!($name).into(),
                    Field {
                        doc: None,
                        kind: <$kind as Reflect>::kind().into(),
                        range: None,
                        value: Reflect::reflect(&d.$name),
                    },
                );
            };
        }
        field!(albedo_map, u16);
        field!(normal_map, u16);
        field!(orm_map, u16);
        field!(emission_map, u16);
        field!(modulate, glam::Vec4);
        field!(fade, [f32; 2]);
        field!(distance_begin, f32);
        field!(distance_length, f32);
        field!(upper_fade, f32);
        field!(lower_fade, f32);
        field!(opacity, f32);
        field!(albedo_mix, f32);
        field!(emission_energy, f32);
        field!(mask, u8);
        field!(order, i32);
        for (name, field) in &mut fields {
            field.range = match name.as_str() {
                "opacity" | "albedo_mix" | "upper_fade" | "lower_fade" => Some([0., 1.]),
                "mask" => Some([0., 255.]),
                "distance_begin" | "distance_length" | "emission_energy" => Some([0., 100000.]),
                key if key.ends_with("_map") => Some([0., 256.]),
                _ => None,
            };
            field.doc = Some(
                match name.as_str() {
                    "fade" => {
                        "Angle cosines at zero and full coverage. Equal values disable the fade."
                    }
                    "mask" => {
                        "One shared bit with the receiver is required. Zero disables the stamp."
                    }
                    "distance_begin" => "Distance from the camera in world units.",
                    "distance_length" => "Fade length in world units. Zero disables fading.",
                    "order" => "Higher values paint last.",
                    "upper_fade" | "lower_fade" => {
                        "Fraction of the half depth to fade at this end."
                    }
                    key if key.ends_with("_map") => {
                        "Registered texture layer. Zero disables this map."
                    }
                    _ => continue,
                }
                .into(),
            );
        }
        let mut entity = Entity::default();
        entity.transform.scale.z = 0.2;
        entity.transform.rotation = Quat::from_rotation_x(-std::f32::consts::FRAC_PI_2);
        entity.components.insert("Decal".into(), fields.clone());
        if self.accept.is_none_or(|accept| accept(&entity)) {
            self.palette.push(("Decal".into(), entity));
            self.register_component("Decal", fields);
        }
    }
}

pub(super) fn world_decal(scene: &dyn SceneAdapter, id: &str) -> Option<Decal> {
    projected_decal(&scene.world_entity(id)?)
}

/// Submit a decal from a world-space entity obtained with SceneAdapter::world_entity.
pub fn projected_decal(e: &Entity) -> Option<Decal> {
    let fields = e.components.get("Decal")?;
    let mut d = Decal::default();
    for (key, field) in fields {
        match (&**key, &field.value) {
            ("modulate", Value::Color(v)) => d.modulate = glam::Vec4::from_array(*v),
            ("fade", Value::Vec2(v)) => d.fade = *v,
            (key, Value::Number(v)) => match key {
                "albedo_map" => d.albedo_map = *v as u16,
                "normal_map" => d.normal_map = *v as u16,
                "orm_map" => d.orm_map = *v as u16,
                "emission_map" => d.emission_map = *v as u16,
                "distance_begin" => d.distance_begin = *v as f32,
                "distance_length" => d.distance_length = *v as f32,
                "upper_fade" => d.upper_fade = *v as f32,
                "lower_fade" => d.lower_fade = *v as f32,
                "opacity" => d.opacity = *v as f32,
                "albedo_mix" => d.albedo_mix = *v as f32,
                "emission_energy" => d.emission_energy = *v as f32,
                "mask" => d.mask = *v as u8,
                "order" => d.order = *v as i32,
                _ => {}
            },
            _ => {}
        }
    }
    let t = e.transform;
    Some(d.placed(t.translation, t.rotation, t.scale))
}

pub(super) fn gizmo(frame: &mut DevOverlay, d: Decal, vp: Mat4, size: Vec2) {
    let mut line = |a: Vec3, b: Vec3, width: f32| {
        let project = |p: Vec3| vp * (d.center + d.rotation * (p * d.half_size)).extend(1.);
        let (mut a, mut b) = (project(a), project(b));
        for plane in [glam::Vec4::Z, glam::Vec4::W - glam::Vec4::Z] {
            let (u, v) = (a.dot(plane), b.dot(plane));
            if u < 0. && v < 0. {
                return;
            }
            if u < 0. {
                a = a.lerp(b, u / (u - v));
            } else if v < 0. {
                b = b.lerp(a, v / (v - u));
            }
        }
        let screen = |v: glam::Vec4| {
            (v.truncate().truncate() / v.w * Vec2::new(1., -1.) + Vec2::ONE) * size * 0.5
        };
        if a.w > 0. && b.w > 0. {
            frame.lines.push((screen(a), screen(b), width, ACCENT));
        }
    };
    let corners: [_; 8] = std::array::from_fn(|i| {
        Vec3::from_array(std::array::from_fn(|k| {
            if i & (1 << k) == 0 { -1. } else { 1. }
        }))
    });
    for i in 0..8 {
        for bit in [1, 2, 4] {
            if i & bit == 0 {
                line(corners[i], corners[i | bit], 1.5);
            }
        }
    }
    let tip = -Vec3::Z * 0.85;
    line(Vec3::Z, tip, 3.);
    for axis in [Vec3::X, -Vec3::X, Vec3::Y, -Vec3::Y] {
        line(tip, axis * 0.09 - Vec3::Z * 0.25, 2.);
    }
}

#[test]
fn decal_palette_and_box() -> io::Result<()> {
    let mut editor = Editor::default();
    editor.register_decal();
    editor.register_decal();
    assert_eq!(editor.palette.len(), 1);
    let mut scene = JsonScene::new(Default::default(), Document::new());
    let size = Vec2::new(1280., 720.);
    editor.sidebar(&scene, size, Some(Vec2::new(80., 480.)), 0.);
    let item = editor.placing.take().unwrap();
    editor.place(
        &mut scene,
        editor.palette[item].1.clone(),
        (Vec3::Y, -Vec3::Y),
        |_, _| unreachable!(),
    )?;
    let id = editor.selected.clone().unwrap();
    let initial = projected_decal(&scene.entities[&id]).unwrap();
    assert_eq!(initial.half_size, Vec3::new(0.5, 0.5, 0.1));
    Entry {
        id: id.clone(),
        original: editor.snapshots(&scene)?,
        row: Row::Field("Decal".into(), "albedo_map".into()),
        text: "3".into(),
        axis: 0,
    }
    .commit(&mut scene, &mut editor)?;
    let mut changed = scene.entities[&id].clone();
    changed.transform.translation = Vec3::X * -0.25;
    changed.transform.rotation = Quat::from_rotation_y(0.5) * initial.rotation;
    changed.transform.scale = Vec3::new(1.4, 1., 0.4);
    editor
        .history
        .batch(&mut scene, [(id.clone(), Some(changed))].into(), false)?;
    let expected = projected_decal(&scene.entities[&id]).unwrap();
    assert_eq!(expected.albedo_map, 3);
    editor.history.undo(&mut scene)?;
    editor.history.undo(&mut scene)?;
    assert_eq!(projected_decal(&scene.entities[&id]), Some(initial));
    editor.history.redo(&mut scene)?;
    editor.history.redo(&mut scene)?;
    let saved = scene.encode()?;
    let restored = JsonScene::parse(Default::default(), &saved)?;
    assert_eq!(projected_decal(&restored.entities[&id]), Some(expected));
    let vp = glam::camera::rh::proj::directx::orthographic(-2., 2., -1.125, 1.125, 0.1, 20.)
        * glam::camera::rh::view::look_at_mat4(Vec3::new(2., 3., 5.), Vec3::ZERO, Vec3::Y);
    let Layout {
        mut frame, rows, ..
    } = editor.layout(&restored, vp, size, ((size.y - 230.) / ROW) as usize);
    assert!(frame.lines.len() >= 17);
    let side = editor.sidebar(&restored, size, None, 1.);
    frame.labels.extend(side.labels);
    Inspector.show(
        &mut InspectorFrame {
            editor: &editor,
            now: 1.,
            s: &restored,
            frame: &mut frame,
            rows,
            cursor: None,
            count: ((size.y - 230.) / ROW) as usize,
        },
        Bounds {
            x: 930.,
            y: 14.,
            width: WIDTH,
            height: 692.,
        },
    );
    if std::env::var_os("AMPER_DECAL_OVERLAY").is_some() {
        std::fs::write(
            concat!(env!("CARGO_MANIFEST_DIR"), "/../../.scratch/overlay.json"),
            serde_json::to_vec(&(frame.lines, frame.labels))?,
        )?;
    }
    Ok(())
}

#[test]
fn round6_decal_uses_world_center() {
    let mut scene = JsonScene::new(Default::default(), Document::new());
    scene
        .entities
        .entry("a".into())
        .or_default()
        .transform
        .translation
        .x = 10.;
    let row = scene.entities.entry("a/decal".into()).or_default();
    row.local = true;
    row.transform.translation.x = 2.;
    row.components.insert("Decal".into(), Default::default());
    assert_eq!(world_decal(&scene, "a/decal").unwrap().center.x, 12.);
}
