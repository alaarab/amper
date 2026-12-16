use super::*;
#[path = "controls.rs"]
mod controls;
type Color = [f32; 4];
pub(super) const TEXT: Color = [0.87, 0.92, 1., 1.];
pub(super) const MUTED: Color = [0.55, 0.66, 0.79, 1.];
pub(super) const ACTIVE: Color = [0.24, 0.9, 0.78, 1.];
pub(super) const GOLD: Color = [1., 0.72, 0.29, 1.];
pub(super) const LINE: Color = [0.24, 0.34, 0.47, 1.];

impl Context<'_> {
    pub(super) fn label(&mut self, p: Vec2, text: impl Into<String>, color: Color) {
        self.frame.labels.push((p, text.into(), color));
    }
    pub(super) fn line(&mut self, a: Vec2, b: Vec2, width: f32, color: Color) {
        self.frame.lines.push((a, b, width, color));
    }
    pub(super) fn button(&mut self, p: Vec2, w: f32, text: &str, active: bool) -> bool {
        let hover = self
            .cursor
            .is_some_and(|q| q.cmpge(p).all() && q.cmple(p + Vec2::new(w, 34.)).all());
        let color = if active {
            ACTIVE
        } else if hover {
            TEXT
        } else {
            MUTED
        };
        self.line(
            p + Vec2::new(0., 33.),
            p + Vec2::new(w, 33.),
            if active { 3. } else { 1. },
            if active || hover { color } else { LINE },
        );
        let max = ((w - 10.) / 9.).max(1.) as usize;
        let label = if text.chars().count() > max {
            format!("{}…", text.chars().take(max - 1).collect::<String>())
        } else {
            text.into()
        };
        self.label(p + Vec2::new(6., 6.), label, color);
        hover && self.pressed
    }
}

impl Animation {
    pub(super) fn save(&mut self, index: Option<usize>, name: String) {
        let clip = self.clip();
        let id = clip.name.clone();
        let duration = clip.duration;
        let meta = self.events.data.clips.get(&id);
        let pos = index.unwrap_or_else(|| meta.map_or(0, |m| m.events.len()));
        let frame = self.frame();
        let frame = meta.map_or(frame, |m| frame.min(m.frames as f32));
        match self
            .events
            .save(&id, duration, index, Marker { name, frame })
        {
            Ok(()) => {
                self.span = None;
                self.selected = Some(pos);
                self.status = format!("Saved   /   frame {frame:.2}");
            }
            Err(e) => self.status = e.to_string(),
        }
    }

    fn graph(&mut self, cx: &mut Context<'_>, p: Vec2, w: f32, height: f32) {
        let layer = &self.layers[self.layer];
        cx.label(p, "ANIMATION    /    GRAPH", TEXT);
        if cx.button(
            p + Vec2::new(w - 165., -6.),
            165.,
            &format!("Layer   {}   >", layer.name),
            false,
        ) {
            for step in 1..=self.layers.len() {
                let i = (self.layer + step) % self.layers.len();
                if !self.layers[i].states.is_empty() {
                    self.scroll = 0;
                    self.choose(i, self.layers[i].initial);
                    break;
                }
            }
            return;
        }
        let count = ((height - 58.) / 52.).max(1.) as usize;
        if cx.cursor.is_some_and(|q| q.x >= p.x && q.y < p.y + height) && cx.wheel != 0. {
            self.scroll = self
                .scroll
                .saturating_add_signed(-cx.wheel.signum() as isize);
        }
        self.scroll = self.scroll.min(layer.states.len().saturating_sub(count));
        let width = w * 0.59;
        let node = |i: usize| p + Vec2::new(0., 44. + (i as f32 - self.scroll as f32) * 52.);
        let visible = |i: usize| (self.scroll..self.scroll + count).contains(&i);
        for (k, &(from, to)) in layer.edges.iter().enumerate() {
            if !visible(to) && !from.is_some_and(visible) {
                continue;
            }
            let color = if k == self.live.edge { GOLD } else { LINE };
            let x = p.x + width;
            let route_x = x + 24. + (k % 7) as f32 * (w - width - 50.) / 7.;
            let a = from
                .map_or(p.y + 41., |i| node(i).y + 10.)
                .clamp(p.y + 40., p.y + height);
            let b = (node(to).y + 28.).clamp(p.y + 40., p.y + height);
            cx.line(Vec2::new(x, a), Vec2::new(route_x, a), 2., color);
            cx.line(Vec2::new(route_x, a), Vec2::new(route_x, b), 2., color);
            let tip = Vec2::new(x, b);
            cx.line(Vec2::new(route_x, b), tip, 2., color);
            for sign in [-1., 1.] {
                cx.line(tip, tip + Vec2::new(8., sign * 5.), 2., color);
            }
            if from.is_none() {
                cx.label(Vec2::new(x - 48., a - 13.), "Any", MUTED);
            }
        }
        for (i, state) in layer
            .states
            .iter()
            .enumerate()
            .skip(self.scroll)
            .take(count)
        {
            let at = node(i);
            let active = i == self.state;
            let color = if active { ACTIVE } else { LINE };
            let end = at + Vec2::new(width, 33.);
            cx.line(at, at + Vec2::X * width, 1., color);
            cx.line(at, at + Vec2::Y * 33., 4., color);
            cx.line(end, end - Vec2::Y * 33., 1., color);
            if cx.button(at, width, &format!("  {}", state.name), active) {
                if let Some(edge) = layer.edges.iter().position(|(from, _)| *from == Some(i)) {
                    self.live.edge = edge;
                }
                self.live.route.clear();
                self.playing = false;
                match route(&layer.edges, self.state, i) {
                    Some(path) if !path.is_empty() => {
                        self.live.route = path;
                        self.live.delay = 0.;
                        self.live.scrub = false;
                        self.playing = true;
                        self.status = format!("Travel to {}", state.name);
                    }
                    None => self.status = "No transition path".into(),
                    _ => self.status.clear(),
                }
            }
            if active {
                cx.line(
                    at + Vec2::Y * 30.,
                    at + Vec2::new(
                        width * self.seconds / self.clip().duration.max(f32::EPSILON),
                        30.,
                    ),
                    3.,
                    GOLD,
                );
            }
        }
        if layer.states.len() > count && height > 130. {
            cx.label(
                p + Vec2::new(0., height - 22.),
                format!("{} states    /    Scroll to browse", layer.states.len()),
                MUTED,
            );
        }
    }

    fn event_list(&mut self, cx: &mut Context<'_>, p: Vec2, w: f32, rows: usize) {
        let Some(clip) = self.active() else { return };
        let id = clip.name.clone();
        let Some(meta) = self.events.data.clips.get(&id) else {
            return;
        };
        if cx
            .cursor
            .is_some_and(|q| q.x >= p.x && q.y >= p.y && q.y < p.y + rows as f32 * 38.)
            && cx.wheel != 0.
        {
            self.event_scroll = self
                .event_scroll
                .saturating_add_signed(-cx.wheel.signum() as isize);
        }
        self.event_scroll = self
            .event_scroll
            .min(meta.events.len().saturating_sub(rows.saturating_sub(1)));
        cx.label(p, format!("EVENTS    /    {}", meta.events.len()), MUTED);
        cx.label(p + Vec2::X * (w - 76.), "FRAME", MUTED);
        for (row, (index, event)) in meta
            .events
            .iter()
            .enumerate()
            .skip(self.event_scroll)
            .take(rows - 1)
            .enumerate()
        {
            let at = p + Vec2::Y * (row as f32 + 1.) * 38.;
            cx.label(
                at + Vec2::new(w - 76., 6.),
                format!("{:.2}", event.frame),
                GOLD,
            );
            if cx.button(at, w, &event.name, self.selected == Some(index)) {
                self.live.scrub = true;
                self.span = None;
                self.selected = Some(index);
                self.seconds = event.frame / f32::from(self.events.data.fps);
                self.playing = false;
                self.status.clear();
            }
        }
    }

    fn timeline(&mut self, cx: &mut Context<'_>, p: Vec2, w: f32) {
        let Some(clip) = self.active() else {
            cx.label(p, "Rest pose    /    No clip", MUTED);
            if cx.button(
                p + Vec2::Y * 50.,
                100.,
                if self.playing { "Pause" } else { "Play" },
                self.playing,
            ) {
                self.toggle_play();
            }
            return;
        };
        let duration = clip.duration;
        let id = clip.name.clone();
        let choices = self.layers[self.layer].states[self.state].clips.len();
        if cx.button(
            p,
            w * 0.6,
            &format!("Clip    {id}   {}/{}", self.take + 1, choices),
            true,
        ) && choices > 1
        {
            self.take = (self.take + 1) % choices;
            self.reset();
            self.live.scrub = true;
            return;
        }
        cx.label(
            p + Vec2::new(w - 152., 6.),
            format!("{:.3} / {:.3} s", self.seconds, duration),
            TEXT,
        );
        let controls = p + Vec2::Y * 50.;
        if cx.button(
            controls,
            78.,
            if self.playing { "Pause" } else { "Play" },
            self.playing,
        ) {
            self.toggle_play();
        }
        if cx.button(
            controls + Vec2::X * 92.,
            78.,
            &format!("{}x", self.speed),
            false,
        ) {
            self.speed = if self.speed >= 2. {
                0.25
            } else {
                self.speed * 2.
            };
        }
        if cx.button(
            controls + Vec2::X * 184.,
            98.,
            if self.looping { "Loop on" } else { "Loop off" },
            self.looping,
        ) {
            self.looping = !self.looping;
        }
        if cx.button(
            controls + Vec2::X * 292.,
            84.,
            if self.snap { "Snap 1f" } else { "Free" },
            self.snap,
        ) {
            self.snap = !self.snap;
        }
        if cx.button(controls + Vec2::X * 386., w - 386., "Onion", self.onion) {
            self.onion = !self.onion;
        }
        let fps = f32::from(self.events.data.fps);
        let base = p + Vec2::Y * 157.;
        let x = |t: f32| base.x + w * (t / duration.max(f32::EPSILON)).clamp(0., 1.);
        self.contacts(cx, base, w);
        let meta = self.events.data.clips.get(&id);
        let events = meta.map_or(&[][..], |m| m.events.as_slice());
        if let Some(q) = cx.cursor {
            let delta = q - base;
            if cx.pressed && delta.x >= -6. && delta.x <= w + 6. && (-42. ..=24.).contains(&delta.y)
            {
                self.playing = false;
                self.live.scrub = true;
                self.span = None;
                let hit = events
                    .iter()
                    .enumerate()
                    .filter(|(_, e)| (x(e.frame / fps) - q.x).abs() < 8. && delta.y >= -8.)
                    .min_by(|(_, a), (_, b)| {
                        (x(a.frame / fps) - q.x)
                            .abs()
                            .total_cmp(&(x(b.frame / fps) - q.x).abs())
                    });
                self.selected = hit.map(|(i, e)| {
                    self.selected
                        .filter(|&j| events[j].frame == e.frame)
                        .unwrap_or(i)
                });
                self.drag = Some(self.selected.map_or(Drag::Seek, |i| Drag::Event(i, q.x)));
                self.status.clear();
            }
            if let Some(drag @ (Drag::Seek | Drag::Event(..))) = &self.drag {
                self.seconds = (delta.x / w).clamp(0., 1.) * duration;
                self.seconds = self.frame() / fps;
                if let Drag::Event(i, start) = *drag {
                    let e = &events[i];
                    self.seconds =
                        (e.frame / fps + (q.x - start) / w * duration).clamp(0., duration);
                    self.seconds = self.frame() / fps;
                    if (q.x - start).abs() < 2. {
                        self.seconds = e.frame / fps;
                    } else if !cx.held {
                        let name = e.name.clone();
                        self.drag = None;
                        self.save(Some(i), name);
                        return;
                    }
                }
            }
        }
        if !cx.held {
            self.drag = None;
        }
        cx.line(base, base + Vec2::X * w, 2., LINE);

        let frames = duration * fps;
        if self.snap && frames <= 60. {
            for i in 0..=frames as usize {
                let mark = Vec2::new(x(i as f32 / fps), base.y);
                cx.line(mark, mark - Vec2::Y * 6., 1., MUTED);
            }
        }
        for i in 0..=20 {
            let at = base + Vec2::X * (w * i as f32 / 20.);
            let major = i % 5 == 0;
            if self.snap && frames <= 60. && !major {
                continue;
            }
            cx.line(at, at - Vec2::Y * if major { 14. } else { 6. }, 1., MUTED);
            if major {
                cx.label(
                    at - Vec2::new(10., 42.),
                    format!("{:.2}", duration * i as f32 / 20.),
                    MUTED,
                );
            }
        }
        for (i, e) in events.iter().enumerate() {
            let at = Vec2::new(
                x(if matches!(self.drag,Some(Drag::Event(j,_)) if j==i) {
                    self.seconds
                } else {
                    e.frame / fps
                }),
                base.y,
            );
            cx.line(
                at - Vec2::Y * 6.,
                at + Vec2::Y * 20.,
                6.,
                if Some(i) == self.selected { TEXT } else { GOLD },
            );
        }
        let head = Vec2::new(x(self.seconds), base.y);
        cx.line(head - Vec2::Y * 23., head + Vec2::Y * 60., 2., ACTIVE);
        cx.line(
            head - Vec2::new(6., 23.),
            head + Vec2::new(6., -23.),
            4.,
            ACTIVE,
        );
        let row = p + Vec2::Y * 268.;
        if cx.button(row, 135., "+ Marker", false) {
            self.save(None, "marker".into());
        }
        if cx.button(row + Vec2::X * 152., 78., "+ Hit", false) {
            self.save(None, "hit".into());
        }
        if cx.button(row + Vec2::X * 240., 94., "+ Event", false) {
            self.field = Some((Field::Event(None), String::new()));
        }
        if let Some(i) = self.selected
            && cx.button(row + Vec2::X * 340., w - 340., "Rename", false)
        {
            self.field = Some((
                Field::Event(Some(i)),
                self.events.data.clips[&id].events[i].name.clone(),
            ));
        }
    }
}

impl EditorPanel<Context<'_>> for Animation {
    fn dock(&self) -> Dock {
        Dock::Right
    }
    fn extent(&self) -> f32 {
        520.
    }
    fn show(&mut self, cx: &mut Context<'_>, b: Bounds) {
        let origin = Vec2::new(b.x, b.y);
        // Overlay panels paint over lines. Draw the backdrop first so arrows stay bright.
        let middle = origin + Vec2::X * (b.width * 0.5);
        cx.line(
            middle,
            middle + Vec2::Y * b.height,
            b.width,
            [0.009, 0.015, 0.026, 1.],
        );
        cx.label(
            Vec2::new(28., 28.),
            if self.onion {
                "ONION    /    Amber -3f     Blue +3f"
            } else {
                "POSE PREVIEW    /    Scroll to orbit"
            },
            MUTED,
        );
        if b.width < 480. || b.height < 696. {
            cx.label(origin + Vec2::splat(12.), "Enlarge the window", TEXT);
            return;
        }
        if self.bones.open {
            self.bones
                .show(cx, b, self.live.model.skin.as_ref().unwrap());
            return;
        }
        if cx.button(Vec2::new(b.x - 158., 20.), 130., "Bone map", false) {
            self.bones.open = true;
            self.drag = None;
            return;
        }
        if self.active().is_some() {
            self.tracks(cx, b);
        }
        let p = origin + Vec2::splat(28.);
        let w = b.width - 56.;
        let h = b.height - 374.;
        let list_height = if h >= 416. {
            ((h - 340.) / 38.).floor().min(3.) * 38.
        } else {
            0.
        };
        let graph_h = h - list_height - 190.;
        self.graph(cx, p, w, graph_h);
        self.parameters(cx, p + Vec2::Y * graph_h, w);
        self.pad(cx, Vec2::new(32., 80.), (b.x * 0.23).clamp(140., 220.));
        if list_height > 0. {
            self.event_list(
                cx,
                p + Vec2::Y * (h - list_height),
                w,
                (list_height / 38.) as usize,
            );
        }
        let start = p + Vec2::Y * h;
        cx.line(start, start + Vec2::X * w, 1., LINE);
        self.timeline(cx, start + Vec2::Y * 18., w);
        if !cx.held {
            self.drag = None;
        }
        if let Some((field, text)) = &self.field {
            cx.line(
                Vec2::new(0., b.height - 65.),
                Vec2::new(b.x, b.height - 65.),
                130.,
                [0.009, 0.015, 0.026, 1.],
            );
            let prompt = match field {
                Field::Condition(..) => "Condition",
                Field::Number(_) => "Value",
                Field::Event(_) => "Event",
                Field::Contact => "Contact track",
                Field::Frame => "Move selected key or seek to frame",
            };
            cx.label(
                Vec2::new(28., b.height - 102.),
                format!("{prompt}    /    Enter to apply    Esc to cancel"),
                MUTED,
            );
            cx.label(Vec2::new(28., b.height - 72.), format!("{text}|"), ACTIVE);
        }
        cx.label(
            Vec2::new(28., b.height - 40.),
            self.status.chars().take(75).collect::<String>(),
            GOLD,
        );
    }
}

// Reverse order so playback can pop one hop at a time.
fn route(edges: &[(Option<usize>, usize)], from: usize, to: usize) -> Option<Vec<usize>> {
    let mut queue = std::collections::VecDeque::from([from]);
    let mut parent = std::collections::BTreeMap::from([(from, from)]);
    while let Some(at) = queue.pop_front() {
        if at == to {
            let mut path = vec![];
            let mut cursor = at;
            while cursor != from {
                path.push(cursor);
                cursor = parent[&cursor];
            }
            return Some(path);
        }
        for &(source, next) in edges {
            if source.is_none_or(|s| s == at) && !parent.contains_key(&next) {
                parent.insert(next, at);
                queue.push_back(next);
            }
        }
    }
    None
}
#[test]
fn shortest_directed_path() {
    let edges = [
        (Some(0), 1),
        (Some(1), 2),
        (Some(0), 2),
        (Some(2), 3),
        (Some(3), 2),
        (None, 4),
    ];
    assert_eq!(route(&edges, 0, 3), Some(vec![3, 2]));
    assert_eq!(route(&edges, 3, 0), None);
    assert_eq!(route(&edges, 3, 4), Some(vec![4]));
}
