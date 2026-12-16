use super::*;
use amper_client::debug::Node;
use std::collections::{BTreeMap, BTreeSet};

// Walk iteratively so a bad parent cycle or a very deep game tree cannot hang the editor.
fn hierarchy(nodes: &[Node]) -> Vec<(usize, &Node)> {
    let mut children: BTreeMap<&str, Vec<_>> = BTreeMap::new();
    for n in nodes.iter().rev() {
        if let Some(id) = &n.parent {
            children.entry(id).or_default().push(n)
        }
    }
    let mut seen = BTreeSet::new();
    let mut rows = vec![];
    for root in nodes.iter().filter(|n| n.parent.is_none()).chain(nodes) {
        let mut stack = vec![(0, root)];
        while let Some((depth, n)) = stack.pop() {
            if !seen.insert(&n.id) {
                continue;
            }
            rows.push((depth, n));
            if let Some(kids) = children.get(n.id.as_str()) {
                stack.extend(kids.iter().map(|kid| (depth + 1, *kid)))
            }
        }
    }
    rows
}
use amper_client::editor::Editor;
struct Row<'a> {
    path: String,
    name: String,
    value: &'a Value,
    choices: Option<&'a Vec<Value>>,
    header: bool,
}
fn child(path: &str, key: &str) -> String {
    format!("{path}/{}", key.replace('~', "~0").replace('/', "~1"))
}
fn fields<'a>(
    path: String,
    name: String,
    v: &'a Value,
    choices: Option<&'a Vec<Value>>,
    out: &mut Vec<Row<'a>>,
) {
    match v {
        Value::Object(map) if !map.is_empty() => {
            for (k, val) in map {
                if k == "$choices" {
                    continue;
                }
                let label = if name.is_empty() {
                    k.clone()
                } else {
                    format!("{name} · {k}")
                };
                fields(
                    child(&path, k),
                    label,
                    val,
                    v.get("$choices")
                        .and_then(|m| m.get(k))
                        .and_then(Value::as_array),
                    out,
                )
            }
        }
        Value::Array(a)
            if !a.is_empty() && !((2..=4).contains(&a.len()) && a.iter().all(Value::is_number)) =>
        {
            for (i, val) in a.iter().enumerate() {
                fields(
                    format!("{path}/{i}"),
                    format!("{name} [{i}]"),
                    val,
                    None,
                    out,
                )
            }
        }
        _ => out.push(Row {
            path,
            name,
            value: v,
            choices,
            header: false,
        }),
    }
}
fn color(name: &str, v: &Value) -> Option<[f32; 4]> {
    let a = v.as_array()?;
    if !(3..=4).contains(&a.len())
        || !["color", "colour", "tint", "rgba", "albedo"]
            .iter()
            .any(|k| {
                name.rsplit(" · ")
                    .next()
                    .is_some_and(|last| last.eq_ignore_ascii_case(k))
            })
    {
        return None;
    }
    let mut c = [1.; 4];
    for (x, n) in c.iter_mut().zip(a) {
        *x = n.as_f64()? as f32;
        if !(0. ..=1.).contains(x) {
            return None;
        }
    }
    Some(c)
}
impl Debugger {
    pub(super) fn hierarchy(&mut self, u: &mut Ui<'_, '_>, b: Bounds) {
        let height = b.y + b.height;
        u.origin = Vec2::ZERO;
        u.cx.frame.panels.push(Rect::new(
            Vec2::new(14., height - 46.),
            Vec2::new(b.x - 18., 36.),
        ));
        let local = u.button(24., height - 42., 88., "Local", !self.remote);
        let remote = u.button(118., height - 42., 96., "Remote", self.remote);
        if local || remote {
            self.picker = None;
            self.choices = None;
            self.remote = remote;
            return;
        }
        if !self.remote {
            return;
        }
        let Some(r) = u.cx.resource_bounds else {
            return;
        };
        for (x, w) in [(14., b.x - 18.), (r.x, r.width)] {
            u.cx.frame.panels.push(Rect::new(
                Vec2::new(x, 14.),
                Vec2::new(w, height - if x == 14. { 66. } else { 28. }),
            ));
        }
        u.label(26., 26., "Remote scene", BLUE);
        let rows = hierarchy(&self.capture.nodes);
        let visible = ((height - 118.) / 26.) as usize;
        if u.hit(0., 0., b.x, height) {
            u.scroll(&mut self.tree_offset, rows.len(), visible)
        }
        for (i, (depth, node)) in rows.iter().skip(self.tree_offset).take(visible).enumerate() {
            let x = 22. + (*depth).min(7) as f32 * 16.;
            if u.button(
                x,
                58. + 26. * i as f32,
                b.x - x - 6.,
                &fit(&node.name, b.x - x - 20.),
                self.node == node.id,
            ) {
                self.picker = None;
                self.choices = None;
                self.node.clone_from(&node.id);
                self.prop_offset = 0;
            }
        }
        u.origin = Vec2::new(r.x + 12., 24.);
        let fallback = self
            .capture
            .nodes
            .first()
            .is_some_and(|n| n.id == "scene" && n.components.get("instances").is_some())
            && self
                .capture
                .nodes
                .iter()
                .skip(1)
                .all(|n| n.id.starts_with("draw/"));
        let editable = !fallback && self.live.as_ref().is_some_and(DebugSession::ready);
        u.label(
            0.,
            0.,
            if fallback {
                "Draw list   ·   Read only"
            } else if editable {
                "Inspector   ·   Live"
            } else {
                "Inspector   ·   Snapshot"
            },
            BLUE,
        );
        let Some(n) = self.capture.nodes.iter().find(|n| n.id == self.node) else {
            u.label(0., 36., "Select a remote node", DIM);
            return;
        };
        u.label(0., 32., fit(&n.name, r.width - 26.), TEXT);
        let w = r.width - 26.;
        if let Some(error) = &self.capture.rejection {
            u.label(0., height - 72., fit(error, w), RED)
        }
        if let Some((path, hsv, alpha, len)) = &mut self.picker {
            if n.components
                .pointer(path)
                .and_then(Value::as_array)
                .is_none_or(|a| a.len() != *len || !a.iter().all(Value::is_number))
            {
                self.picker = None;
                self.capture.rejection = Some("Color changed shape. Reopen the picker.".into());
                return;
            }
            let size = w.min(300.).min((height - 200.).max(80.));
            let pos = u.origin + Vec2::new(0., 75.);
            if (u.cx.pressed || u.cx.held)
                && let Some(mouse) = u.cx.cursor
            {
                let p = (mouse - pos) * 300. / size;
                if (0. ..232.).contains(&p.y) {
                    if (0. ..232.).contains(&p.x) {
                        hsv[1] = (p.x / 231.).min(1.);
                        hsv[2] = (1. - p.y / 231.).max(0.)
                    }
                    if (246. ..272.).contains(&p.x) {
                        hsv[0] = (p.y / 231.).min(1.)
                    }
                }
                if *len == 4 && (0. ..300.).contains(&p.x) && (244. ..264.).contains(&p.y) {
                    *alpha = (p.x / 299.).clamp(0., 1.)
                }
            }
            let c =
                u.cx.editor
                    .property_picker(u.cx.frame, pos, size, *hsv, *alpha);
            let y = size * 0.88 + 86.;
            if u.button(0., y, 90., "Cancel", false) {
                self.picker = None
            } else if u.button(105., y, 90., "Apply", editable) && editable {
                let cmd = json!({"op":"edit","id":n.id,"path":path,"value":&c[..*len]});
                self.picker = None;
                self.command(cmd);
            }
            return;
        }
        let mut properties = vec![];
        if let Some(map) = n.components.as_object() {
            for (name, v) in map {
                if name == "$choices" {
                    continue;
                }
                let path = child("", name);
                properties.push(Row {
                    path: path.clone(),
                    name: name.clone(),
                    value: v,
                    choices: None,
                    header: true,
                });
                if !self.folded.contains(&(n.id.clone(), path.clone())) {
                    fields(
                        path,
                        if v.is_object() {
                            String::new()
                        } else {
                            name.clone()
                        },
                        v,
                        n.components
                            .get("$choices")
                            .and_then(|m| m.get(name))
                            .and_then(Value::as_array),
                        &mut properties,
                    );
                }
            }
        } else {
            fields(
                String::new(),
                "Value".into(),
                &n.components,
                None,
                &mut properties,
            )
        }
        let count = ((height - 152.) / 34.) as usize;
        if let Some(path) = &self.choices {
            if let Some(row) = properties.iter().find(|r| !r.header && &r.path == path)
                && let Some(options) = row.choices
            {
                let visible = count.saturating_sub(1);
                if u.hit(-12., 0., r.width, height) {
                    u.scroll(&mut self.choice_offset, options.len(), visible)
                }
                if u.button(
                    0.,
                    68.,
                    w,
                    &format!("<  {}", fit(&row.name, w - 30.)),
                    false,
                ) {
                    self.choices = None;
                    return;
                }
                for (j, opt) in options
                    .iter()
                    .skip(self.choice_offset)
                    .take(visible)
                    .enumerate()
                {
                    if u.button(
                        5.,
                        102. + 34. * j as f32,
                        w - 8.,
                        &fit(opt.as_str().unwrap_or(&opt.to_string()), w - 18.),
                        opt == row.value,
                    ) && editable
                    {
                        let cmd = json!({"op":"edit","id":n.id,"path":path,"value":opt});
                        self.choices = None;
                        self.command(cmd);
                        return;
                    }
                }
                return;
            }
            self.choices = None
        }
        if u.hit(-12., 0., r.width, height) {
            u.scroll(&mut self.prop_offset, properties.len(), count)
        }
        let mut focus = None;
        let mut send = None;
        for (i, row) in properties
            .iter()
            .skip(self.prop_offset)
            .take(count)
            .enumerate()
        {
            let y = 68. + 34. * i as f32;
            let path = &row.path;
            let name = Editor::property_caption(&row.name);
            if row.header {
                let key = (n.id.clone(), path.clone());
                let folded = self.folded.contains(&key);
                u.cx.frame.images.push((
                    Rect::new(u.origin + Vec2::new(0., y - 1.), Vec2::new(w, 27.)),
                    "inspector/rgba/294861ff".into(),
                ));
                if u.button(
                    3.,
                    y,
                    w,
                    &format!(
                        "{}  {}",
                        if folded { "+" } else { "−" },
                        fit(&name, w - 36.)
                    ),
                    false,
                ) && !self.folded.remove(&key)
                {
                    self.folded.insert(key);
                }
                continue;
            }
            let value = row.value;
            let col = if row.choices.is_none() {
                color(&row.name, value)
            } else {
                None
            };
            let split = w * 0.33;
            let dirty=self.drafts.keys().any(|f|matches!(f,Field::Property(id,p) if id==&n.id && (p==path||p.strip_prefix(path).is_some_and(|s|s.starts_with('/')))));
            u.label(
                4.,
                y + 2.,
                fit(&name, split - 6.),
                if dirty { GOLD } else { DIM },
            );
            if let Some(c) = col {
                u.cx.frame.images.push((
                    Rect::new(u.origin + Vec2::new(split, y), Vec2::new(w - split, 24.)),
                    Editor::property_swatch(c),
                ));
                if editable && u.cx.pressed && u.hit(split, y, w - split, 25.) {
                    self.picker = Some((
                        path.clone(),
                        Editor::property_hsv(c),
                        c[3],
                        value.as_array().unwrap().len(),
                    ))
                }
                continue;
            }
            if let Some(options) = row.choices {
                let open = self.choices.as_ref() == Some(path);
                if u.button(
                    split,
                    y,
                    w - split,
                    &format!(
                        "v {}",
                        fit(
                            value.as_str().unwrap_or(&value.to_string()),
                            w - split - 24.
                        )
                    ),
                    open,
                ) && editable
                {
                    self.choices = (!open).then(|| path.clone())
                }
                if self.choices.as_ref() == Some(path) {
                    self.choice_offset = options
                        .iter()
                        .position(|o| o == value)
                        .unwrap_or_default()
                        .saturating_sub(count / 2)
                }
                continue;
            }
            if let Some(on) = value.as_bool() {
                if u.button(
                    split,
                    y,
                    w - split,
                    if on { "[x] On" } else { "[ ] Off" },
                    on,
                ) && editable
                {
                    send = Some(json!({"op":"edit","id":n.id,"path":path,"value":!on}))
                }
                continue;
            }
            let axes = value.as_array().filter(|a| !a.is_empty());
            let len = axes.map_or(1, Vec::len);
            let width = (w - split) / len as f32;
            for j in 0..len {
                let x = split + j as f32 * width;
                let field = Field::Property(
                    n.id.clone(),
                    if axes.is_some() {
                        format!("{path}/{j}")
                    } else {
                        path.clone()
                    },
                );
                let active = self.field.as_ref() == Some(&field);
                let raw = axes.map_or(value, |a| &a[j]).to_string();
                let saved = self.drafts.get(&field);
                let text = if active {
                    &self.draft
                } else {
                    saved.unwrap_or(&raw)
                };
                Editor::property_well(
                    u.cx.frame,
                    u.origin + Vec2::new(x, y + 2.),
                    width - 2.,
                    axes.map(|_| j),
                    text.clone(),
                    active,
                );
                if u.cx.pressed && u.hit(x, y, width, 26.) && (editable || saved.is_some()) {
                    focus = Some((field, raw))
                }
            }
        }
        if let Some((field, value)) = focus {
            self.focus(field, value)
        }
        if let Some(cmd) = send {
            self.command(cmd)
        }
    }
}
#[test]
fn vector_and_enum_keep_wire_paths() {
    let v = json!({"a/b~":[1,2,3],"mode":"on","$choices":{"mode":["on","off"]}});
    let mut rows = vec![];
    fields("/C".into(), String::new(), &v, None, &mut rows);
    assert_eq!(rows.len(), 2);
    assert_eq!(rows[0].path, "/C/a~1b~0");
    assert_eq!(rows[1].choices.unwrap().len(), 2);
}
