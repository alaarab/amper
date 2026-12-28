//! Material-specific resource controls. All changes patch the private JSON draft.
use super::*;
use amper_assets::{AlphaMode, Material};
use winit::keyboard::{KeyCode::*, PhysicalKey::Code};
mod picker;
use picker::Picker;

fn finite(text: &str) -> io::Result<f32> {
    text.parse::<f32>()
        .ok()
        .filter(|v| v.is_finite())
        .ok_or_else(|| io::Error::other("Enter a finite number"))
}

pub(super) fn surface(
    bytes: &[u8],
    browser: &AssetBrowser,
    controls: &mut Controls,
) -> io::Result<studio::Surface> {
    let mut surface = studio::Surface::read(bytes, &browser.project)?;
    if !controls.invalidated && controls.authored == surface.maps {
        surface.maps.clone_from(&controls.resolved);
        return Ok(surface);
    }
    controls.invalidated = false;
    controls.authored.clone_from(&surface.maps);
    for slot in &mut surface.maps {
        let Some(path) = slot else { continue };
        // Keep broken references in the text so a missing file can be repaired.
        *slot = path.canonicalize().ok().filter(|p| {
            browser
                .items
                .iter()
                .any(|i| i.kind == Kind::Texture && i.path == *p)
                && browser.roots.iter().any(|root| p.starts_with(root))
        });
    }
    controls.resolved.clone_from(&surface.maps);
    Ok(surface)
}

/// The path a material stores for a texture: relative to the project, using `..` for an
/// external asset root. `None` when the two share no ancestor, such as a texture on another
/// Windows drive; material files refuse absolute paths.
fn relative(project: &Path, path: &Path) -> Option<String> {
    let mut relative = PathBuf::new();
    for root in project.ancestors() {
        if let Ok(tail) = path.strip_prefix(root) {
            return Some(relative.join(tail).to_string_lossy().replace('\\', "/"));
        }
        relative.push("..");
    }
    None
}

const OTHER_DRIVE: &str = "Move the texture onto the project's drive to use it in a material";

#[derive(Default)]
pub(in crate::editor::browser) struct Controls {
    authored: [Option<PathBuf>; 8],
    resolved: [Option<PathBuf>; 8],
    pub(super) invalidated: bool,
    cutoff: Option<f32>,
    groups: ResourceGroups,
    closed: [bool; 12],
    scroll: usize,
    edit: Option<(usize, String)>,
    drag: Option<(usize, f32, f32, Vec<u8>)>,
    pub(super) history: Option<Vec<u8>>,
    pub(super) changed: bool,
    thumbnails: Vec<PathBuf>,
    pub(super) picker: Option<Picker>,
    choosing: Option<usize>,
    list: usize,
    search: ResourceGroups,
    pub(in crate::editor::browser) texture_drag: Option<PathBuf>,
}
impl Controls {
    pub(super) fn pending(&self) -> bool {
        self.edit.is_some()
    }
    pub(super) fn commit_pending(&mut self, draft: &mut Vec<u8>) -> io::Result<()> {
        if let Some((id, text)) = &self.edit
            && !text.is_empty()
        {
            let v = finite(text)?;
            *draft = write_number(draft, *id, v)?;
        }
        self.edit = None;
        Ok(())
    }
    pub(super) fn new() -> Self {
        Self {
            closed: [
                false, false, true, true, true, true, true, true, true, true, true, true,
            ],
            ..Default::default()
        }
    }
}

fn fill(frame: &mut DevOverlay, at: Vec2, w: f32, h: f32, c: u32) {
    if w > 0. {
        frame.images.push((
            Rect::new(at, Vec2::new(w, h)),
            format!("inspector/rgba/{c:08x}"),
        ));
    }
}
fn swatch(frame: &mut DevOverlay, at: Vec2, c: [f32; 4]) {
    if c[3] < 1. {
        for i in 0..12 {
            for j in 0..2 {
                fill(
                    frame,
                    at + Vec2::new(i as f32 * 10., j as f32 * 11.),
                    10.,
                    11.,
                    if (i + j) % 2 == 0 {
                        0x999999ff
                    } else {
                        0x555555ff
                    },
                );
            }
        }
    }
    fill(frame, at, 120., 22., inspector::swatch(c));
}
fn label(frame: &mut DevOverlay, at: Vec2, text: impl Into<String>, active: bool) {
    frame
        .labels
        .push((at, text.into(), if active { ACCENT } else { INK }));
}
fn hit(q: Option<Vec2>, x: f32, y: f32, w: f32) -> bool {
    q.is_some_and(|p| (x..x + w).contains(&p.x) && (y - 4. ..y + 24.).contains(&p.y))
}
#[derive(Clone, Copy)]
enum Field {
    Group(usize),
    Number(usize, f32),
    Map(usize),
    Color(bool),
    Alpha,
    Cull,
    Profile,
    ScatterMask,
}
type Line = (&'static str, Field);
fn rows(m: &Material, s: &studio::Surface, c: &Controls) -> Vec<Line> {
    use self::Field::*;
    let mut lines = Vec::new();
    let mut group = |id: usize, title: &'static str, fields: &[Line]| {
        let all = c.groups.matches(title);
        if !all && !fields.iter().any(|(name, _)| c.groups.matches(name)) {
            return;
        }
        if id != 0 {
            lines.push((title, Group(id)));
        } else {
            lines.push((title, Color(false)));
        }
        if !c.closed[id] || !c.groups.query.is_empty() {
            lines.extend(
                fields
                    .iter()
                    .copied()
                    .filter(|(name, _)| all || c.groups.matches(name)),
            );
        }
    };
    let [r, g, b, a] = m.base_color;
    group(
        0,
        "Base color",
        &[
            ("Red", Number(0, r)),
            ("Green", Number(1, g)),
            ("Blue", Number(2, b)),
            ("Alpha", Number(3, a)),
            ("Albedo texture", Map(0)),
        ],
    );
    if m.shading == Shading::Pbr {
        group(
            1,
            "Surface",
            &[
                ("Metallic", Number(4, m.metallic)),
                ("Roughness", Number(5, m.roughness)),
            ],
        );
        group(
            2,
            "Surface maps",
            &[
                ("Metallic · R", Map(1)),
                ("Roughness · R", Map(2)),
                ("Packed ORM", Map(3)),
            ],
        );
        group(
            3,
            "Normal map",
            &[("Normal", Map(4)), ("Strength", Number(6, m.normal_scale))],
        );
        group(
            4,
            "Emission",
            &[
                ("Color", Color(true)),
                ("Emission map", Map(5)),
                ("Energy", Number(7, m.emissive_strength)),
            ],
        );
        group(
            5,
            "Ambient occlusion",
            &[
                ("Occlusion · R", Map(6)),
                ("Strength", Number(8, m.occlusion_strength)),
            ],
        );
        let l = m.lobes;
        group(
            8,
            "Clearcoat",
            &[
                ("Strength", Number(14, l.clearcoat)),
                ("Roughness", Number(15, l.coat_roughness)),
                ("Coat normal", Map(7)),
                ("Normal X", Number(16, l.coat_x)),
                ("Normal Y", Number(17, l.coat_y)),
            ],
        );
        group(
            9,
            "Anisotropy",
            &[
                ("Strength", Number(18, l.anisotropy)),
                ("Flow °", Number(19, l.flow_degrees)),
            ],
        );
        group(
            10,
            "Subsurface scattering",
            &[
                ("Strength", Number(20, l.scattering)),
                ("Transmittance", Number(21, l.transmittance)),
                ("Depth (m)", Number(23, l.transmission_depth)),
                ("Profile", Profile),
                ("Mask", ScatterMask),
                ("Radius (m)", Number(24, l.scattering_radius)),
            ],
        );
        group(
            11,
            "Cloth",
            &[
                ("Weave", Number(25, l.weave)),
                ("Threads per UV", Number(26, l.weave_threads)),
                ("Sheen", Number(27, l.sheen)),
            ],
        );
    }
    let mut options = vec![("Transparency", Alpha), ("Cull mode", Cull)];
    if let AlphaMode::Mask(t) = m.alpha {
        options.push(("Cutoff", Number(9, t)));
    }
    group(6, "Visibility", &options);
    group(
        7,
        "UV1",
        &[
            ("Scale X", Number(10, s.scale[0])),
            ("Scale Y", Number(11, s.scale[1])),
            ("Offset X", Number(12, s.offset[0])),
            ("Offset Y", Number(13, s.offset[1])),
        ],
    );
    lines
}
// Serializing f32 directly to Value widens it to f64 first, adding noise
// to authored decimals. Use the shortest round-trip JSON representation.
fn decimal(v: f32) -> serde_json::Value {
    json!(v.to_string().parse::<f64>().unwrap())
}
const LOBE_KEYS: [&str; 14] = [
    "clearcoat",
    "coat_roughness",
    "coat_x",
    "coat_y",
    "anisotropy",
    "flow_degrees",
    "scattering",
    "transmittance",
    "wax_mix",
    "transmission_depth",
    "scattering_radius",
    "weave",
    "weave_threads",
    "sheen",
];
fn write_number(draft: &[u8], id: usize, value: f32) -> io::Result<Vec<u8>> {
    let v = match id {
        6 | 7 | 26 => value.max(0.),
        10..=13 | 19 => value,
        22 => value.clamp(0., 2.),
        16 | 17 => value.clamp(-1., 1.),
        _ => value.clamp(0., 1.),
    };
    match id {
        0..=3 => patch_json(draft, &["base_color", &id.to_string()], decimal(v)),
        4..=8 => patch_json(
            draft,
            &[[
                "metallic",
                "roughness",
                "normal_scale",
                "emissive_strength",
                "occlusion_strength",
            ][id - 4]],
            decimal(v),
        ),
        9 => patch_json(draft, &["alpha"], json!({"Mask":decimal(v)})),
        14.. => {
            let key = LOBE_KEYS[id - 14];
            patch_json(draft, &["lobes", key], decimal(v))
        }
        _ => {
            let s = studio::Surface::read(draft, Path::new(""))?;
            let (key, mut pair) = if id < 12 {
                ("uv_scale", s.scale)
            } else {
                ("uv_offset", s.offset)
            };
            pair[id % 2] = v;
            patch_json(draft, &[key], json!(pair.map(decimal)))
        }
    }
}
fn assign(draft: &[u8], slot: usize, path: Option<&str>) -> io::Result<Vec<u8>> {
    let doc: serde_json::Value = serde_json::from_slice(draft)?;
    let mut out = patch_json(draft, &[studio::MAPS[slot]], json!(path))?;
    let packed = &doc[studio::MAPS[3]];
    if slot == 3 && path.is_some() {
        for i in [1, 2] {
            if !doc[studio::MAPS[i]].is_null() {
                out = patch_json(&out, &[studio::MAPS[i]], json!(null))?;
            }
        }
        if doc[studio::MAPS[6]].is_null() || &doc[studio::MAPS[6]] == packed {
            out = patch_json(&out, &[studio::MAPS[6]], json!(path))?;
        }
    } else if matches!(slot, 1..=3) && !packed.is_null() {
        if slot != 3 {
            out = patch_json(&out, &[studio::MAPS[3]], json!(null))?;
        }
        if &doc[studio::MAPS[6]] == packed {
            out = patch_json(&out, &[studio::MAPS[6]], json!(null))?;
        }
    }
    Ok(out)
}
fn thumb(frame: &mut DevOverlay, browser: &AssetBrowser, path: &Path, at: Vec2) {
    if let Some(Some(key)) = browser.previews.get(path) {
        frame
            .images
            .push((Rect::new(at, Vec2::splat(24.)), key.clone()));
    }
}
impl Preview {
    pub(in crate::editor::browser) fn invalidate_maps(&mut self, path: &Path) {
        if !self
            .controls
            .authored
            .iter()
            .chain(&self.controls.resolved)
            .flatten()
            .any(|map| map.starts_with(path) || map.file_name() == path.file_name())
        {
            return;
        }
        self.controls.invalidated = true;
        self.settings.revision = self.settings.revision.wrapping_add(1);
    }
    pub(in crate::editor::browser) fn map_paths(&self) -> impl Iterator<Item = &PathBuf> {
        self.settings
            .surface
            .maps
            .iter()
            .flatten()
            .chain(&self.controls.thumbnails)
    }
    fn texture_list(
        &mut self,
        cx: &mut PanelCx<'_>,
        browser: &AssetBrowser,
        r: Bounds,
        slot: usize,
    ) -> io::Result<()> {
        let base = Vec2::new(r.x, r.y);
        let q = cx.cursor.map(|p| p - base);
        let click = q.filter(|_| cx.pressed);
        label(cx.frame, base + Vec2::new(18., 16.), "Choose texture", true);
        label(cx.frame, base + Vec2::new(244., 16.), "Back", true);
        let c = &mut self.controls;
        if hit(click, 236., 16., 80.)
            || cx
                .keys
                .iter()
                .any(|k| k.pressed && k.physical == Code(Escape))
        {
            c.choosing = None;
            return Ok(());
        }
        c.search.filter(cx, base, 47.);
        let items: Vec<_> = browser
            .items
            .iter()
            .filter(|i| {
                i.kind == Kind::Texture
                    && c.search.matches(
                        &relative(&browser.project, &i.path)
                            .unwrap_or_else(|| i.path.to_string_lossy().into_owned()),
                    )
            })
            .collect();
        let n = ((r.height - 80.) / 32.) as usize;
        if q.is_some_and(|p| p.x >= 0.) && cx.wheel != 0. {
            c.list = c.list.saturating_add_signed(-cx.wheel.signum() as isize);
        }
        c.list = c.list.min(items.len().saturating_sub(n));
        if items.is_empty() {
            label(
                cx.frame,
                base + Vec2::new(18., 82.),
                "No matching PNG or KTX2",
                false,
            );
        }
        c.thumbnails = items
            .iter()
            .skip(c.list)
            .take(n)
            .map(|item| item.path.clone())
            .collect();
        for (j, item) in items.iter().skip(c.list).take(n).enumerate() {
            let y = 80. + 32. * j as f32;
            let stored = relative(&browser.project, &item.path);
            let path = stored
                .clone()
                .unwrap_or_else(|| item.path.to_string_lossy().into_owned());
            thumb(cx.frame, browser, &item.path, base + Vec2::new(18., y));
            label(
                cx.frame,
                base + Vec2::new(50., y),
                clipped(&path, 29),
                hit(q, 12., y, 300.),
            );
            if hit(q, 12., y, 300.) {
                cx.editor.status = path.clone();
            }
            if hit(click, 12., y, 300.) {
                match &stored {
                    Some(stored) => {
                        self.draft = assign(&self.draft, slot, Some(stored))?;
                        c.choosing = None;
                    }
                    None => cx.editor.status = OTHER_DRIVE.into(),
                }
            }
        }
        Ok(())
    }
    pub(super) fn inspect_material(
        &mut self,
        cx: &mut PanelCx<'_>,
        r: Bounds,
        browser: &AssetBrowser,
        history_step: &mut bool,
    ) -> io::Result<bool> {
        let base = Vec2::new(r.x, r.y);
        cx.frame
            .panels
            .push(Rect::new(base, Vec2::new(r.width, r.height)));
        let q = cx.cursor.map(|p| p - base);
        let click = q.filter(|_| cx.pressed);
        let inside = q.is_some_and(|p| p.min_element() >= 0. && p.x < r.width && p.y < r.height);
        if cx.pressed && inside {
            *cx.focused = true;
        }
        self.controls.thumbnails.clear();
        if let Some(slot) = self.controls.choosing {
            self.texture_list(cx, browser, r, slot)?;
            return Ok(false);
        }
        let c = &mut self.controls;
        if let Some(picker) = &mut c.picker {
            if picker.show(
                cx,
                r,
                &mut self.draft,
                &mut c.changed,
                &mut c.history,
                history_step,
            )? {
                c.picker = None;
            }
            return Ok(false);
        }
        let dirty = self.original != self.draft;
        for (x, title, active) in [
            (18., if dirty { "Material *" } else { "Material" }, true),
            (124., "Undo", !self.undo.is_empty()),
            (184., "Redo", !self.redo.is_empty()),
            (252., "Save", dirty),
        ] {
            label(cx.frame, base + Vec2::new(x, 16.), title, active);
        }
        if hit(click, 116., 16., 126.) {
            let (from, to) = if click.unwrap().x < 178. {
                (&mut self.undo, &mut self.redo)
            } else {
                (&mut self.redo, &mut self.undo)
            };
            if let Some(d) = from.pop() {
                to.push(std::mem::replace(&mut self.draft, d));
                *history_step = true;
            }
        }
        let name = self
            .item
            .path
            .file_name()
            .unwrap_or_default()
            .to_string_lossy();
        label(
            cx.frame,
            base + Vec2::new(18., 43.),
            clipped(&name, 32),
            false,
        );
        fill(cx.frame, base + Vec2::new(12., 65.), 308., 24., 0x1a2431ff);
        c.groups.filter(cx, base, 67.);
        let m = self.settings.material.as_ref().unwrap();
        let lines = rows(m, &self.settings.surface, c);
        let n = ((r.height - 120.) / 32.) as usize;
        if inside && cx.wheel != 0. {
            c.scroll = c.scroll.saturating_add_signed(-cx.wheel.signum() as isize);
        }
        c.scroll = c.scroll.min(lines.len().saturating_sub(n));
        if lines.len() > n {
            let step = (r.height - 124.) / lines.len() as f32;
            fill(
                cx.frame,
                base + Vec2::new(324., 94. + step * c.scroll as f32),
                3.,
                n as f32 * step,
                0x748ba5ff,
            );
        }

        if let Some((id, text)) = &mut c.edit {
            for k in cx.keys.iter().filter(|k| k.pressed) {
                match k.physical {
                    Code(Escape) => {
                        c.edit = None;
                        break;
                    }
                    Code(Tab | Enter | NumpadEnter) => {
                        if !text.is_empty() {
                            let Some(v) = text.parse::<f32>().ok().filter(|v| v.is_finite()) else {
                                cx.editor.status = "Enter a finite number".into();
                                break;
                            };
                            self.draft = write_number(&self.draft, *id, v)?;
                        }
                        let current = *id;
                        c.edit = None;
                        if k.physical == Code(Tab) {
                            let ids: Vec<_> = lines
                                .iter()
                                .enumerate()
                                .filter_map(|(row, (_, f))| {
                                    if let Field::Number(i, _) = f {
                                        Some((row, *i))
                                    } else {
                                        None
                                    }
                                })
                                .collect();
                            if let Some(i) = ids.iter().position(|(_, id)| *id == current) {
                                let step = if cx.editor.shift { ids.len() - 1 } else { 1 };
                                let (row, next) = ids[(i + step) % ids.len()];
                                c.edit = Some((next, String::new()));
                                c.scroll = c.scroll.min(row).max((row + 1).saturating_sub(n));
                            }
                        }
                        break;
                    }
                    Code(Backspace) => {
                        text.pop();
                    }
                    _ => {
                        if let Some(t) = &k.text {
                            text.extend(
                                t.chars()
                                    .filter(|ch| ch.is_ascii_digit() || ".-+eE".contains(*ch)),
                            );
                        }
                    }
                }
            }
            *cx.focused = c.edit.is_some();
        }
        if c.drag.is_some()
            && cx
                .keys
                .iter()
                .any(|k| k.pressed && k.physical == Code(Escape))
        {
            self.draft = c.drag.take().unwrap().3;
            c.changed = true;
            *history_step = true;
        }
        if let Some((id, start, value, before)) = &c.drag
            && let Some(pos) = q
            && (cx.held || cx.released)
        {
            let dx = pos.x - start;
            if dx.abs() > 3. || *before != self.draft {
                c.edit = None;
                self.draft = write_number(
                    before,
                    *id,
                    value
                        + dx * if cx.editor.ctrl { 0.001 } else { 0.005 }
                            * if *id == 19 { 180. } else { 1. },
                )?;
                c.changed = true;
                if cx.released {
                    c.history = Some(before.clone());
                } else {
                    *history_step = true;
                }
            }
        }
        if !cx.held
            && let Some((_, _, _, snapshot)) = c.drag.take()
            && snapshot != self.draft
        {
            c.history = Some(snapshot);
        }
        for (j, (title, f)) in lines.into_iter().skip(c.scroll).take(n).enumerate() {
            let y = 94. + j as f32 * 32.;
            let at = |x| base + Vec2::new(x, y);
            let hover = hit(q, 12., y, 308.);
            let pressed = hit(click, 12., y, 308.);
            let field = if hover { 0x2b4056ff } else { 0x1b2634ff };
            match f {
                Field::Group(_) | Field::Color(_) => {
                    let id = match f {
                        Field::Group(i) => Some(i),
                        Field::Color(false) => Some(0),
                        _ => None,
                    };
                    if let Some(i) = id {
                        fill(
                            cx.frame,
                            at(12.) - Vec2::Y * 3.,
                            308.,
                            27.,
                            if hover { 0x314960ff } else { 0x223245ff },
                        );
                        label(
                            cx.frame,
                            at(18.),
                            format!(
                                "{}  {title}",
                                if c.closed[i] && c.groups.query.is_empty() {
                                    "▶"
                                } else {
                                    "▼"
                                }
                            ),
                            true,
                        );
                        let l = m.lobes;
                        if let Some((key, id, strength, enabled)) = match i {
                            8 => Some(("clearcoat_enabled", 14, l.clearcoat, l.clearcoat_enabled)),
                            9 => {
                                Some(("anisotropy_enabled", 18, l.anisotropy, l.anisotropy_enabled))
                            }
                            10 => Some((
                                "scattering_enabled",
                                20,
                                l.scattering.max(l.transmittance),
                                l.scattering_enabled,
                            )),
                            _ => None,
                        } {
                            let active = enabled && strength > 0.;
                            fill(
                                cx.frame,
                                at(254.),
                                60.,
                                22.,
                                if active { 0x116075ff } else { 0x141f2aff },
                            );
                            label(
                                cx.frame,
                                at(268.),
                                if active { "On" } else { "Off" },
                                active,
                            );
                            if hit(click, 254., y, 60.) {
                                self.draft =
                                    patch_json(&self.draft, &["lobes", key], json!(!active))?;
                                if strength <= 0. {
                                    self.draft = write_number(&self.draft, id, 1.)?;
                                }
                                continue;
                            }
                        }
                        if pressed
                            && c.groups.query.is_empty()
                            && (!matches!(f, Field::Color(_)) || click.unwrap().x < 188.)
                        {
                            c.closed[i] = !c.closed[i];
                        }
                    } else {
                        label(cx.frame, at(24.), title, false);
                    }
                    if let Field::Color(emission) = f {
                        let color = if emission {
                            [m.emissive[0], m.emissive[1], m.emissive[2], 1.]
                        } else {
                            m.base_color
                        };
                        swatch(cx.frame, at(192.), color);
                        if hit(click, 188., y, 130.) {
                            c.picker = Some(Picker::new(color, emission, &self.draft));
                        }
                    }
                }
                Field::Number(id, v) => {
                    label(cx.frame, at(24.), title, false);
                    fill(cx.frame, at(164.) - Vec2::Y * 2., 114., 25., field);
                    let text = c.edit.as_ref().filter(|(i, _)| *i == id).map_or_else(
                        || {
                            if v != 0. && v.abs() < 0.001 {
                                format!("{v:.3e}")
                            } else {
                                format!("{v:.3}")
                            }
                        },
                        |(_, s)| format!("{s}_"),
                    );
                    label(
                        cx.frame,
                        at(176.),
                        if text.ends_with('_') && text.len() > 11 {
                            text[text.len() - 11..].into()
                        } else {
                            clipped(&text, 11)
                        },
                        hover || c.edit.as_ref().is_some_and(|(i, _)| *i == id),
                    );
                    if hover {
                        label(cx.frame, at(294.), "R", true);
                    }
                    if id < 6 || matches!(id, 8 | 9 | 14 | 15 | 18 | 20..=21 | 23..=25 | 27) {
                        fill(cx.frame, at(24.) + Vec2::Y * 22., 124., 3., 0x344154ff);
                        fill(
                            cx.frame,
                            at(24.) + Vec2::Y * 22.,
                            124. * v.clamp(0., 1.),
                            3.,
                            [0xed655aff, 0x50dc96ff, 0x569cffff]
                                .get(id)
                                .copied()
                                .unwrap_or(0x40cceeff),
                        );
                    }
                    if pressed {
                        let p = click.unwrap();
                        if p.x >= 284. {
                            let original = studio::material(&self.original)?;
                            let surface = studio::Surface::read(&self.original, &browser.project)?;
                            let initial = match id {
                                0..=3 => original.base_color[id],
                                4 => original.metallic,
                                5 => original.roughness,
                                6 => original.normal_scale,
                                7 => original.emissive_strength,
                                8 => original.occlusion_strength,
                                9 => {
                                    if let AlphaMode::Mask(t) = original.alpha {
                                        t
                                    } else {
                                        0.5
                                    }
                                }
                                10 | 11 => surface.scale[id % 2],
                                12 | 13 => surface.offset[id % 2],
                                _ => serde_json::to_value(original.lobes)?[LOBE_KEYS[id - 14]]
                                    .as_f64()
                                    .unwrap() as f32,
                            };
                            self.draft = write_number(&self.draft, id, initial)?;
                        } else {
                            c.drag = Some((id, p.x, v, self.draft.clone()));
                            c.edit = Some((id, String::new()));
                            *cx.focused = true;
                        }
                    }
                }
                Field::Map(slot) => {
                    label(cx.frame, at(24.), title, false);
                    let resolved = self.settings.surface.maps[slot].as_ref();
                    let path = resolved.or(c.authored[slot].as_ref());
                    if hover && let Some(path) = path {
                        cx.editor.status = relative(&browser.project, path)
                            .unwrap_or_else(|| path.to_string_lossy().into_owned());
                    }
                    fill(
                        cx.frame,
                        at(158.) - Vec2::Y * 2.,
                        157.,
                        26.,
                        if hover && c.texture_drag.is_some() {
                            0x196679ff
                        } else {
                            field
                        },
                    );
                    if let Some(path) = path {
                        if resolved.is_some() {
                            thumb(cx.frame, browser, path, at(160.));
                        } else {
                            label(cx.frame, at(164.), "!", true);
                        }
                        label(
                            cx.frame,
                            at(188.),
                            if resolved.is_none() {
                                "Missing".into()
                            } else {
                                clipped(&path.file_name().unwrap_or_default().to_string_lossy(), 11)
                            },
                            true,
                        );
                        label(cx.frame, at(297.), "×", false);
                    } else {
                        label(cx.frame, at(171.), "Pick or drop", true);
                    }
                    if hover
                        && cx.released
                        && let Some(file) = c.texture_drag.take()
                    {
                        match relative(&browser.project, &file) {
                            Some(stored) => self.draft = assign(&self.draft, slot, Some(&stored))?,
                            None => cx.editor.status = OTHER_DRIVE.into(),
                        }
                    } else if pressed {
                        if click.unwrap().x > 285. && path.is_some() {
                            self.draft = assign(&self.draft, slot, None)?;
                        } else {
                            c.choosing = Some(slot);
                            c.list = 0;
                            c.search = ResourceGroups::default();
                        }
                    }
                }
                Field::ScatterMask => {
                    let enabled = m.lobes.mask_albedo_alpha;
                    label(cx.frame, at(24.), title, false);
                    fill(cx.frame, at(158.), 155., 24., field);
                    label(
                        cx.frame,
                        at(166.),
                        if enabled {
                            "Albedo alpha  ›"
                        } else {
                            "Uniform  ›"
                        },
                        true,
                    );
                    if pressed {
                        self.draft = patch_json(
                            &self.draft,
                            &["lobes", "mask_albedo_alpha"],
                            json!(!enabled),
                        )?;
                    }
                }
                Field::Profile => {
                    let wax = m.lobes.wax_mix;
                    label(cx.frame, at(24.), title, false);
                    for (x, name, target) in
                        [(158., "Skin", 0.), (209., "Wax", 1.), (260., "Marble", 2.)]
                    {
                        fill(
                            cx.frame,
                            at(x),
                            51.,
                            24.,
                            if wax == target { 0x314960ff } else { field },
                        );
                        label(cx.frame, at(x + 2.), name, wax == target);
                        if hit(click, x, y, 51.) {
                            self.draft = write_number(&self.draft, 22, target)?;
                        }
                    }
                }
                Field::Alpha | Field::Cull => {
                    let (value, key, next) = if matches!(f, Field::Alpha) {
                        let (name, next) = match m.alpha {
                            AlphaMode::Opaque => ("Opaque", AlphaMode::Blend),
                            AlphaMode::Blend => ("Blend", AlphaMode::Mask(c.cutoff.unwrap_or(0.5))),
                            AlphaMode::Mask(t) => {
                                c.cutoff = Some(t);
                                ("Mask", AlphaMode::Opaque)
                            }
                        };
                        (name, "alpha", json!(next))
                    } else {
                        (
                            if m.double_sided { "Disabled" } else { "Back" },
                            "double_sided",
                            json!(!m.double_sided),
                        )
                    };
                    label(cx.frame, at(24.), title, false);
                    fill(cx.frame, at(158.), 155., 24., field);
                    label(cx.frame, at(170.), format!("{value}   ›"), true);
                    if pressed {
                        self.draft = patch_json(&self.draft, &[key], next)?;
                    }
                }
            }
        }
        if cx.released {
            c.texture_drag = None;
        }
        label(
            cx.frame,
            base + Vec2::new(18., r.height - 28.),
            if m.lobes.active().scattering > 0.
                && self.settings.preset != amper_render::Preset::High
            {
                if self.settings.preset == amper_render::Preset::Medium {
                    "Wrap lighting · High for blur"
                } else {
                    "Select High for scattering"
                }
            } else {
                "Click to type  ·  Drag to scrub"
            },
            false,
        );
        Ok(hit(click, 246., 16., 70.) && dirty)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn texture_paths_are_stored_relative_to_the_project() {
        let project = Path::new("/work/game");
        assert_eq!(
            relative(project, Path::new("/work/game/maps/a.png")).as_deref(),
            Some("maps/a.png")
        );
        assert_eq!(
            relative(project, Path::new("/work/shared/a.png")).as_deref(),
            Some("../shared/a.png")
        );
    }

    #[cfg(windows)]
    #[test]
    fn textures_on_another_drive_are_not_stored() {
        // Material files refuse absolute paths, so the picker must not write one.
        assert_eq!(
            relative(Path::new(r"C:\game"), Path::new(r"D:\art\a.png")),
            None
        );
    }
    const SAMPLE: &[u8] = br#"{ "base_color": [0.92, 0.38, 0.16, 1], "unknown": 0.100 }"#;
    #[test]
    fn material_lobes_patch_only_the_requested_field() -> io::Result<()> {
        let draft = write_number(SAMPLE, 16, -0.3)?;
        let draft = write_number(&draft, 19, 90.)?;
        let draft = write_number(&draft, 20, 2.)?;
        let draft = write_number(&draft, 24, 0.0173)?;
        let draft = write_number(&draft, 22, 2.)?;
        let draft = assign(&draft, 7, Some("coat.png"))?;
        let l = studio::material(&draft)?.lobes;
        assert_eq!(l.scattering_radius, 0.0173);
        assert_eq!(l.wax_mix, 2.);
        assert_eq!(
            studio::Surface::read(&draft, Path::new(""))?.maps[7],
            Some("coat.png".into())
        );
        assert_eq!([l.coat_x, l.flow_degrees, l.scattering], [-0.3, 90., 1.]);
        assert!(std::str::from_utf8(&draft).unwrap().contains("0.100"));
        Ok(())
    }
    #[test]
    fn material_numbers_preserve_authored_siblings() -> io::Result<()> {
        let draft = write_number(SAMPLE, 0, 0.321)?;
        assert_eq!(
            std::str::from_utf8(&draft).unwrap(),
            r#"{ "base_color": [0.321, 0.38, 0.16, 1], "unknown": 0.100 }"#
        );
        let draft = write_number(&draft, 7, 4.)?;
        let draft = write_number(&draft, 13, -0.5)?;
        assert_eq!(studio::material(&draft)?.emissive_strength, 4.);
        assert_eq!(
            studio::Surface::read(&draft, Path::new(""))?.offset,
            [0., -0.5]
        );
        Ok(())
    }
    #[test]
    fn material_orm_links_ao_and_respects_override() -> io::Result<()> {
        let draft = assign(SAMPLE, 1, Some("metal.png"))?;
        let draft = assign(&draft, 3, Some("orm.png"))?;
        let maps = studio::Surface::read(&draft, Path::new(""))?.maps;
        assert_eq!(maps[1], None);
        assert_eq!(maps[3], Some("orm.png".into()));
        assert_eq!(maps[6], maps[3]);
        let draft = assign(&draft, 6, Some("other.png"))?;
        let draft = assign(&draft, 2, Some("rough.png"))?;
        let maps = studio::Surface::read(&draft, Path::new(""))?.maps;
        assert_eq!(maps[3], None);
        assert_eq!(maps[6], Some("other.png".into()));
        Ok(())
    }
}
