use super::*;
use amper_client::editor::{picker_hsv, picker_rgba};
pub(super) fn signal(op: Op) -> bool {
    !op.is_output() && !matches!(op, Op::Comment | Op::Frame)
}
pub(super) fn info(op: Op) -> (&'static str, &'static str) {
    use Op::*;
    match op {
        LightDirection => ("Input", "Direction to light"),
        LightColor => ("Input", "Light radiance"),
        LightAttenuation => ("Input", "Light falloff"),
        LightDiffuse => ("Input", "Diffuse contribution"),
        LightSpecular => ("Input", "Specular contribution"),
        LightNormal => ("Input", "Lit surface normal"),
        FragmentVarying => ("Utility", "Fragment to light"),
        PerLight => ("Utility", "Custom light response"),
        Color => ("Color", "Constant linear colour"),
        Mix => ("Color", "Blend A and B by weight"),
        Sin => ("Scalar", "Sine in radians"),
        Cos => ("Scalar", "Cosine in radians"),
        Abs => ("Scalar", "Absolute value"),
        Floor => ("Scalar", "Round down"),
        Fract => ("Scalar", "Fractional part"),
        Power => ("Scalar", "Raise magnitude to power"),
        Min => ("Scalar", "Smaller channel"),
        Max => ("Scalar", "Larger channel"),
        Clamp => ("Scalar", "Limit to a range"),
        SmoothStep => ("Conditional", "Soft threshold"),
        Less => ("Conditional", "One where A is less"),
        Select => ("Conditional", "Choose by condition"),
        Compose => ("Vector", "Combine red channels"),
        Length => ("Vector", "Vector magnitude"),
        Transform => ("Transform", "Apply basis columns"),
        SplitX => ("Vector", "Read X channel"),
        SplitY => ("Vector", "Read Y channel"),
        SplitZ => ("Vector", "Read Z channel"),
        Step => ("Conditional", "One when value reaches edge"),
        Parameter => ("Input", "Runtime colour"),
        ScalarParameter => ("Input", "Runtime number"),
        BoolParameter => ("Input", "Runtime switch"),
        VectorParameter => ("Input", "Runtime vector"),
        Uv => ("Input", "Mesh coordinates"),
        Time => ("Input", "Elapsed seconds"),
        Position => ("Input", "World position"),
        Normal => ("Input", "Surface direction"),
        Add => ("Scalar", "Sum of channels"),
        Subtract => ("Scalar", "A minus B"),
        Divide => ("Scalar", "A divided by B"),
        Multiply => ("Scalar", "Product of channels"),
        Texture => ("Textures", "Sample a map at UV"),
        Noise => ("Textures", "Procedural noise"),
        Rotate => ("Transform", "Turn UV by angle"),
        NormalUnpack => ("Transform", "Decode a normal map"),
        Fresnel => ("Vector", "Highlight grazing angles"),
        Normalize => ("Vector", "Unit direction"),
        Dot => ("Vector", "Dot product"),
        Cross => ("Vector", "Perpendicular direction"),
        Comment => ("Utility", "F2 to edit note"),
        Frame => ("Utility", "Group enclosed nodes"),
        Vertex => ("Utility", "Offset vertices"),
        Varying => ("Utility", "Interpolate vertex values"),
        Light => ("Utility", "Adjust direct light"),
        Pbr => ("Utility", "Fragment output"),
    }
}
impl Workspace {
    pub(super) fn move_choice(&mut self, delta: isize) {
        self.canvas.choice = self
            .canvas
            .choice
            .saturating_add_signed(delta)
            .min(self.rows().len().saturating_sub(1));
    }
    fn rows(&self) -> Vec<Row> {
        let q = self.search.as_deref().unwrap_or_default();
        if !self.canvas.maps.is_empty() {
            return self
                .canvas
                .maps
                .iter()
                .filter(|s| s.to_lowercase().contains(&q.to_lowercase()))
                .cloned()
                .map(Row::Map)
                .collect();
        }
        let mut rows = vec![];
        let mut last = "";
        for op in self.options() {
            let cat = info(op).0;
            if q.is_empty() {
                if last != cat {
                    rows.push(Row::Heading(cat));
                    last = cat;
                }
                if self.canvas.folded.contains(cat) {
                    continue;
                }
            }
            rows.push(Row::Node(op));
        }
        rows
    }
    pub(super) fn choose(&mut self, p: Vec2) {
        if inside(p, Vec2::new(20., 146.), 540., 624.) {
            self.choose_index(self.canvas.choice.saturating_sub(25) + ((p.y - 146.) / 24.) as usize)
        } else if !inside(p, Vec2::new(12., 108.), 555., 740.) {
            self.search = None
        }
    }
    pub(super) fn choose_index(&mut self, i: usize) {
        match self.rows().get(i) {
            Some(Row::Node(op)) => self.add(*op),
            Some(Row::Heading(cat)) => {
                if !self.canvas.folded.remove(cat) {
                    self.canvas.folded.insert(cat);
                }
                self.canvas.choice = i;
            }
            Some(Row::Map(name)) => {
                self.preview = None;
                self.edit();
                self.graph.nodes.get_mut(&self.selected).unwrap().name = name.clone();
                self.dirty = true;
                self.search = None;
                self.canvas.maps.clear();
            }
            None => (),
        }
    }
    pub(super) fn draw_library(&self, f: &mut DevOverlay, p: Vec2) {
        let Some(query) = &self.search else { return };
        f.panels
            .push(Rect::new(Vec2::new(12., 108.), Vec2::new(555., 740.)));
        let rows = self.rows();
        if rows.is_empty() {
            f.labels
                .push((Vec2::new(32., 162.), "No matches".into(), MUTED));
        }
        let title = if self.canvas.maps.is_empty() {
            "Add node"
        } else {
            "Choose texture"
        };
        f.fitted_values.push((
            Vec2::new(30., 115.),
            format!("{title}   /   {query}|"),
            GREEN,
            395.,
        ));
        if !rows.is_empty() {
            f.labels.push((
                Vec2::new(456., 115.),
                format!("{} / {}", self.canvas.choice + 1, rows.len()),
                MUTED,
            ));
        }
        let start = self.canvas.choice.saturating_sub(25);
        let mut hint = String::new();
        for (i, row) in rows.iter().skip(start).take(26).enumerate() {
            let y = 146. + 24. * i as f32;
            let selected = self.canvas.choice == i + start;
            let hover = inside(p, Vec2::new(20., y), 540., 24.);
            let c = if selected || hover { GOLD } else { WHITE };
            match row {
                Row::Heading(cat) => {
                    let marker = if self.canvas.folded.contains(cat) {
                        "+"
                    } else {
                        "-"
                    };
                    f.labels.push((
                        Vec2::new(26., y),
                        format!("{marker}   {cat}"),
                        if selected || hover { GOLD } else { BLUE },
                    ));
                }
                Row::Map(name) => f
                    .fitted_values
                    .push((Vec2::new(32., y), name.clone(), c, 510.)),
                Row::Node(op) => {
                    let (cat, desc) = info(*op);
                    f.labels.push((Vec2::new(60., y), format!("{op:?}"), c));
                    f.fitted_values
                        .push((Vec2::new(285., y), desc.into(), MUTED, 260.));
                    if hover || selected && hint.is_empty() {
                        hint = if self.canvas.source.is_some() {
                            format!(
                                "{op:?}    /    Tab to change input    /    {}",
                                op.ports()[self.canvas.socket % op.ports().len()]
                            )
                        } else {
                            format!("{cat}   /   {op:?}   /   {desc}")
                        };
                    }
                }
            }
        }
        if hint.is_empty() {
            hint = "Enter to expand or collapse a category".into();
        }
        f.fitted_values
            .push((Vec2::new(30., 795.), hint, GREEN, 516.));
    }
    fn current(&self) -> Option<u32> {
        let ids = self.parameters();
        if self.graph.nodes[&self.selected].op == Op::Texture {
            return None;
        }
        if ids.contains(&self.selected) {
            Some(self.selected)
        } else {
            ids.get(self.scroll).copied()
        }
    }
    fn hsv(&self, id: u32) -> [f32; 3] {
        let [r, g, b] = self.graph.nodes[&id].value;
        let mut hsv = picker_hsv([r, g, b, 1.]);
        if let Some(h) = self.canvas.hue {
            hsv[0] = h
        }
        hsv
    }
    pub(super) fn inspect_press(&mut self, p: Vec2) {
        if self.graph.nodes[&self.selected].op == Op::Texture && (430. ..470.).contains(&p.y) {
            self.library(None, None);
            if let Ok(files) = std::fs::read_dir(self.path.parent().unwrap_or(Path::new("."))) {
                self.canvas.maps = files
                    .flatten()
                    .filter(|e| {
                        e.path().extension().is_some_and(|ext| {
                            ext.eq_ignore_ascii_case("png") || ext.eq_ignore_ascii_case("ktx2")
                        })
                    })
                    .map(|e| e.file_name().to_string_lossy().into_owned())
                    .collect();
                self.canvas.maps.sort();
            }
            if self.canvas.maps.is_empty() {
                self.search = None;
                self.status = "No PNG or KTX2 here. Press F2 to enter a relative path.".into()
            }
            return;
        }
        if (670. ..814.).contains(&p.y) {
            if let Some(&id) = self
                .parameters()
                .get(self.scroll + ((p.y - 670.) / 48.) as usize)
            {
                self.select(id)
            }
        } else if inside(p, Vec2::new(1136., 470.), 272., 182.)
            && let Some(id) = self.current()
        {
            if self.selected != id {
                self.select(id)
            }
            self.pending = true;
            self.drag = Some(Drag::Channel(
                id,
                if self.graph.nodes[&id].op == Op::VectorParameter {
                    ((p.y - 470.) / 60.).min(2.) as usize
                } else {
                    usize::from(p.x >= 1380.)
                },
                470.,
            ));
        }
    }
    pub(super) fn pick_color(&mut self, id: u32, channel: usize, y: f32, p: Vec2) {
        let mut hsv = self.hsv(id);
        let t = ((p.y - y) / 182.).clamp(0., 1.);
        if channel == 1 {
            hsv[0] = t
        } else {
            hsv[1] = ((p.x - 1136.) / 232.).clamp(0., 1.);
            hsv[2] = 1. - t
        }
        self.canvas.hue = Some(hsv[0]);
        let [r, g, b, _] = picker_rgba(hsv);
        let next = match self.graph.nodes[&id].op {
            Op::BoolParameter => [if p.x > 1272. { 1. } else { 0. }; 3],
            Op::ScalarParameter => [((p.x - 1140.) / 250.).clamp(0., 1.); 3],
            Op::VectorParameter => {
                let mut v = self.graph.nodes[&id].value;
                v[channel] = ((p.x - 1140.) / 125. - 1.).clamp(-1., 1.);
                v
            }
            _ => [r, g, b],
        };
        if self.graph.nodes[&id].value != next {
            if self.pending {
                self.edit();
                self.pending = false
            }
            self.graph.nodes.get_mut(&id).unwrap().value = next;
            self.dirty = true;
        }
    }
    pub(super) fn picker_image(&mut self, cx: &mut UiCx<'_>) {
        let Some(id) = self.current() else { return };
        if !matches!(self.graph.nodes[&id].op, Op::Parameter | Op::Color) {
            return;
        }
        let hue = self.hsv(id)[0];
        if self.canvas.drawn_hue == Some(hue) {
            return;
        }
        let mut pixels = Vec::new();
        for y in 0..92 {
            for x in 0..136 {
                let t = y as f32 / 91.;
                let color = if x < 117 {
                    picker_rgba([hue, x as f32 / 116., 1. - t])
                } else if x < 122 {
                    [0.; 4]
                } else {
                    picker_rgba([t, 1., 1.])
                };
                pixels.extend(color.map(|v| (v * 255.) as u8));
            }
        }
        if cx
            .ui
            .register_image("shader/picker", [136, 92], &pixels)
            .is_ok()
        {
            self.canvas.drawn_hue = Some(hue)
        }
    }
    pub(super) fn inspector(&self, f: &mut DevOverlay) {
        if self.graph.nodes[&self.selected].op == Op::Texture {
            f.labels
                .push((Vec2::new(1136., 438.), "Browse textures ...".into(), GOLD));
        } else if let Some(id) = self.current() {
            let n = &self.graph.nodes[&id];
            f.fitted_values.push((
                Vec2::new(1136., 436.),
                format!("{}    #{id}", n.name),
                WHITE,
                270.,
            ));
        }
        if let Some(id) = self.current() {
            let n = &self.graph.nodes[&id];
            match n.op {
                Op::BoolParameter => {
                    for (x, s, on) in [(1150., "Off", false), (1310., "On", true)] {
                        f.labels.push((
                            Vec2::new(x, 530.),
                            s.into(),
                            if on == (n.value[0] >= 0.5) {
                                GOLD
                            } else {
                                MUTED
                            },
                        ));
                    }
                }
                Op::VectorParameter | Op::ScalarParameter => {
                    let vector = n.op == Op::VectorParameter;
                    for (i, c) in
                        ["X", "Y", "Z"]
                            .iter()
                            .enumerate()
                            .take(if vector { 3 } else { 1 })
                    {
                        let y = 470. + i as f32 * 60.;
                        let value = n.value[i];
                        let t = if vector { (value + 1.) * 0.5 } else { value };
                        let a = Vec2::new(1140., y + 40.);
                        let b = a + Vec2::X * 250.;
                        let q = a.lerp(b, t.clamp(0., 1.));
                        f.lines.push((a, b, 4., MUTED));
                        f.lines.push((q, q, 14., GREEN));
                        f.labels
                            .push((Vec2::new(1140., y), format!("{c}    {value:.3}"), WHITE));
                    }
                }
                _ => {
                    let [h, s, v] = self.hsv(id);
                    f.images.push((
                        Rect::new(Vec2::new(1136., 470.), Vec2::new(272., 182.)),
                        "shader/picker".into(),
                    ));
                    f.labels.push((
                        Vec2::new(1129. + 232. * s, 458. + 182. * (1. - v)),
                        "+".into(),
                        WHITE,
                    ));
                    f.labels
                        .push((Vec2::new(1410., 458. + 182. * h), "<".into(), WHITE));
                }
            }
        }
        for (row, id) in self
            .parameters()
            .into_iter()
            .skip(self.scroll)
            .take(3)
            .enumerate()
        {
            let n = &self.graph.nodes[&id];
            let y = 678. + row as f32 * 48.;
            let [r, g, b] = n.value;
            f.lines.push((
                Vec2::new(1142., y + 11.),
                Vec2::new(1162., y + 11.),
                19.,
                [r, g, b, 1.],
            ));
            f.fitted_values.push((
                Vec2::new(1184., y),
                format!("#{}  {}", id, n.name),
                if self.selected == id { GOLD } else { WHITE },
                223.,
            ));
        }
    }
}

pub(super) fn parse_value(text: &str) -> Option<[f32; 3]> {
    if let Some(hex) = text.strip_prefix('#') {
        if hex.len() != 6 || !hex.is_ascii() {
            return None;
        }
        let value = u32::from_str_radix(hex, 16).ok()?;
        return Some([16, 8, 0].map(|shift| ((value >> shift) & 255) as f32 / 255.));
    }
    let values = text
        .split(',')
        .map(|s| s.trim().parse::<f32>())
        .collect::<Result<Vec<_>, _>>()
        .ok()?;
    if !values.iter().all(|x| x.is_finite()) {
        return None;
    }
    match values.as_slice() {
        [x] => Some([*x; 3]),
        [x, y, z] => Some([*x, *y, *z]),
        _ => None,
    }
}
#[test]
fn shader_graph_numeric_entry() {
    assert_eq!(parse_value("0, -2, 4"), Some([0., -2., 4.]));
    assert_eq!(parse_value("#ff00ff"), Some([1., 0., 1.]));
    assert_eq!(parse_value("inf"), None);
}

enum Row {
    Node(Op),
    Heading(&'static str),
    Map(String),
}
pub(super) fn port_color(op: Op) -> Ink {
    match op {
        Op::BoolParameter | Op::Less | Op::Step => [1., 0.41, 0.48, 1.],
        Op::Time
        | Op::ScalarParameter
        | Op::Dot
        | Op::Length
        | Op::SplitX
        | Op::SplitY
        | Op::SplitZ
        | Op::Fresnel
        | Op::Noise => GOLD,
        Op::Normal
        | Op::NormalUnpack
        | Op::Normalize
        | Op::VectorParameter
        | Op::Position
        | Op::Cross
        | Op::Uv
        | Op::Compose
        | Op::Transform => BLUE,
        op if op.is_light_input() => [0.82, 0.56, 1., 1.],
        _ => GREEN,
    }
}
