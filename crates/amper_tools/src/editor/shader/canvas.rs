use super::*;
use std::collections::{BTreeMap, BTreeSet};

#[derive(Default)]
pub(super) struct Canvas {
    pub stage: Option<Op>,
    pub folded: BTreeSet<&'static str>,
    pub socket: usize,
    pub empty: bool,
    pub group: BTreeSet<u32>,
    clipboard: BTreeMap<u32, Node>,
    pub snap: bool,
    pub grid_hidden: bool,
    pub source: Option<u32>,
    pub spawn: Option<Vec2>,
    pub stamps: Vec<Option<std::time::SystemTime>>,
    pub next_check: f32,
    pub numeric: bool,
    pub choice: usize,
    pub maps: Vec<String>,
    pub hue: Option<f32>,
    pub drawn_hue: Option<f32>,
    pub tiles: BTreeSet<u32>,
}
impl Workspace {
    pub(super) fn screen(&self, p: Vec2) -> Vec2 {
        p * self.zoom + self.pan
    }
    pub(super) fn world(&self, p: Vec2) -> Vec2 {
        (p - self.pan) / self.zoom
    }
    pub(super) fn magnify(&mut self, p: Vec2, factor: f32) {
        let focus = self.world(p);
        self.zoom = (self.zoom * factor).clamp(0.05, 2.);
        self.pan = p - focus * self.zoom;
    }
    fn bounds(&self, selected: bool) -> (Vec2, Vec2) {
        let mut lo = Vec2::splat(f32::MAX);
        let mut hi = -lo;
        for (&id, n) in &self.graph.nodes {
            if selected && !self.active(id) {
                continue;
            }
            lo = lo.min(pos(n));
            let size = if n.op == Op::Frame {
                Vec2::new(500., 310.)
            } else {
                Vec2::new(
                    W,
                    height(n)
                        + if self.canvas.tiles.contains(&id) {
                            124.
                        } else {
                            0.
                        },
                )
            };
            hi = hi.max(pos(n) + size);
        }
        (lo, hi)
    }
    pub(super) fn fit(&mut self, selected: bool) {
        let (lo, hi) = self.bounds(selected);
        if lo.x > hi.x {
            return;
        }
        self.zoom = (Vec2::new(1020., 620.) / (hi - lo))
            .min_element()
            .clamp(0.05, 1.5);
        self.pan = Vec2::new(550., 450.) - (hi + lo) * 0.5 * self.zoom;
    }
    pub(super) fn active(&self, id: u32) -> bool {
        !self.canvas.empty && (self.selected == id || self.canvas.group.contains(&id))
    }
    pub(super) fn select(&mut self, id: u32) {
        self.canvas.empty = false;
        self.selected = id;
        self.canvas.group.clear();
        self.canvas.hue = None;
    }
    pub(super) fn copy_nodes(&mut self) {
        self.canvas.clipboard = self
            .graph
            .nodes
            .iter()
            .filter(|(id, n)| self.active(**id) && !n.op.is_output())
            .map(|(&id, n)| (id, n.clone()))
            .collect();
    }
    pub(super) fn paste(&mut self) {
        if self.canvas.clipboard.is_empty() {
            return;
        }
        if self.graph.nodes.len() + self.canvas.clipboard.len() > 256 {
            self.status = "Node limit reached".into();
            return;
        }
        let ids: BTreeMap<_, _> = self
            .canvas
            .clipboard
            .keys()
            .copied()
            .zip((1..=256).filter(|id| !self.graph.nodes.contains_key(id)))
            .collect();
        let mut candidate = self.graph.clone();
        self.select(*ids.values().next().unwrap());
        for (&old, n) in &mut self.canvas.clipboard {
            for x in &mut n.position {
                *x = x.saturating_add(48)
            }
            let mut copy = n.clone();
            for input in &mut copy.inputs {
                *input = input.and_then(|src| ids.get(&src).copied());
            }
            if copy.op.is_parameter() || matches!(copy.op, Op::FragmentVarying | Op::Varying) {
                let (label, suffix) = if copy.op == Op::FragmentVarying {
                    copy.name
                        .split_once(':')
                        .map_or((copy.name.as_str(), String::new()), |(name, ty)| {
                            (name, format!(":{ty}"))
                        })
                } else {
                    (copy.name.as_str(), String::new())
                };
                let mut unique = format!("{label} copy {}", ids[&old]);
                for _ in 0..256 {
                    if !candidate
                        .nodes
                        .values()
                        .any(|n| n.name.split(':').next() == Some(unique.as_str()))
                    {
                        break;
                    }
                    unique.push('+');
                }
                copy.name = unique + suffix.as_str();
            }
            candidate.nodes.insert(ids[&old], copy);
            self.canvas.group.insert(ids[&old]);
        }
        if let Err(e) = candidate.wgsl() {
            self.status = e;
            self.select(*self.graph.nodes.keys().next().unwrap());
            return;
        }
        self.edit();
        self.graph = candidate;
        self.dirty = true;
    }
    pub(super) fn library(&mut self, point: Option<Vec2>, source: Option<u32>) {
        self.rename = None;
        self.drag = None;
        self.canvas.choice = 0;
        self.canvas.socket = 0;
        self.canvas.maps.clear();
        self.canvas.spawn = point.map(|p| self.world(p));
        self.canvas.source = source;
        self.search = Some(String::new());
    }
    pub(super) fn map_transform(&self) -> (Vec2, f32) {
        let (a, b) = self.bounds(false);
        let lo = a.min(self.world(Vec2::new(0., 65.)));
        let hi = b.max(self.world(Vec2::new(SIDE, 850.)));
        let scale = (Vec2::new(158., 96.) / (hi - lo)).min_element();
        (Vec2::new(1000., 787.) - (lo + hi) * scale * 0.5, scale)
    }
    pub(super) fn navigation(&self, f: &mut DevOverlay) {
        for (i, (stage, name)) in [
            (None, "All"),
            (Some(Op::Vertex), "Vertex"),
            (Some(Op::Pbr), "Fragment"),
            (Some(Op::Light), "Light"),
            (Some(Op::PerLight), "Per light"),
        ]
        .into_iter()
        .enumerate()
        {
            f.labels.push((
                Vec2::new(575. + 105. * i as f32, 78.),
                name.into(),
                if stage == self.canvas.stage {
                    GOLD
                } else {
                    MUTED
                },
            ));
        }
        let (offset, k) = self.map_transform();
        for (&id, n) in &self.graph.nodes {
            let a = offset + pos(n) * k;
            let h = height(n) * k;
            let start = a + Vec2::Y * h * 0.5;
            f.lines.push((
                start,
                start + Vec2::X * W * k,
                (h * 0.42).clamp(2., 7.),
                if self.active(id) { GOLD } else { BLUE },
            ));
        }
        let a = offset + self.world(Vec2::new(0., 65.)) * k;
        outline(f, a, offset + self.world(Vec2::new(SIDE, 850.)) * k, GREEN);
        if let Some(Drag::Box(start, end)) = self.drag {
            outline(f, start.min(end), start.max(end), BLUE)
        }
        for (x, s, on) in [
            (24., "-".into(), false),
            (57., format!("{:.0}%", self.zoom * 100.), true),
            (126., "+".into(), false),
            (177., "Fit all".into(), false),
            (269., "Selection".into(), false),
            (404., "Snap".into(), self.canvas.snap),
            (492., "Grid".into(), !self.canvas.grid_hidden),
        ] {
            f.labels
                .push((Vec2::new(x, 78.), s, if on { GREEN } else { WHITE }));
        }
    }
}
pub(super) fn outline(f: &mut DevOverlay, a: Vec2, b: Vec2, c: Ink) {
    let x = Vec2::new(b.x, a.y);
    let y = Vec2::new(a.x, b.y);
    for (p, q) in [(a, x), (x, b), (b, y), (y, a)] {
        f.lines.push((p, q, 2., c))
    }
}

// Keep partially visible nodes interactive without drawing over the inspector.
pub(super) fn clip(f: &mut DevOverlay) {
    let lo = Vec2::new(2., 112.);
    let hi = Vec2::new(SIDE - 8., 850.);
    let fits = |p: Vec2| p.cmpge(lo).all() && p.cmple(hi).all();
    for r in &mut f.panels {
        let end = (r.min + r.size).min(hi);
        r.min = r.min.max(lo);
        r.size = (end - r.min).max(Vec2::ZERO);
    }
    f.images
        .retain(|(r, _)| fits(r.min) && fits(r.min + r.size));
    f.labels
        .retain(|(p, s, _)| fits(*p) && fits(*p + Vec2::new(s.len() as f32 * 10., 22.)));
    f.fitted_values
        .retain(|(p, _, _, w)| fits(*p) && fits(*p + Vec2::new(*w, 22.)));
    f.lines.retain_mut(|(a, b, _, _)| {
        let delta = *b - *a;
        let (mut start, mut end) = (0f32, 1f32);
        for i in 0..2 {
            if delta[i] == 0. {
                if a[i] < lo[i] || a[i] > hi[i] {
                    return false;
                }
                continue;
            }
            let u = (lo[i] - a[i]) / delta[i];
            let v = (hi[i] - a[i]) / delta[i];
            start = start.max(u.min(v));
            end = end.min(u.max(v));
        }
        *b = *a + end * delta;
        *a += start * delta;
        start <= end
    });
}

impl Workspace {
    pub(super) fn stage_focus(&mut self, index: usize) {
        let stage = [
            None,
            Some(Op::Vertex),
            Some(Op::Pbr),
            Some(Op::Light),
            Some(Op::PerLight),
        ][index.min(4)];
        self.canvas.stage = stage;
        let Some(stage) = stage else {
            self.fit(false);
            return;
        };
        let Some((&root, _)) = self.graph.nodes.iter().find(|(_, n)| n.op == stage) else {
            self.library(None, None);
            self.search = Some(format!("{stage:?}"));
            return;
        };
        self.select(root);
        let mut pending = vec![root];
        for _ in 0..self.graph.nodes.len() * 6 {
            let Some(id) = pending.pop() else { break };
            if self.canvas.group.insert(id) {
                let node = &self.graph.nodes[&id];
                if !matches!(node.op, Op::Varying | Op::FragmentVarying) {
                    pending.extend(node.inputs.iter().flatten().copied());
                }
            }
        }
        self.fit(true);
        self.canvas.group.clear();
    }
    pub(super) fn permitted(&self, op: Op) -> bool {
        if self.canvas.stage.is_some_and(|stage| {
            (op.is_output() && stage != op)
                || (op.is_light_input() && stage != Op::PerLight)
                || (stage == Op::Vertex && op == Op::FragmentVarying)
        }) {
            return false;
        }
        let Some(src) = self.canvas.source else {
            return true;
        };
        if op.ports().is_empty() {
            return false;
        }
        if !op.is_output() {
            return true;
        }
        let Some(id) = (1..=257).find(|id| !self.graph.nodes.contains_key(id)) else {
            return false;
        };
        let mut candidate = self.graph.clone();
        let mut n = Node::new(op, [0; 2]);
        n.inputs[0] = Some(src);
        candidate.nodes.insert(id, n);
        candidate.wgsl().is_ok()
    }
}
