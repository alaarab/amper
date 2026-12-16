use super::*;

impl Animation {
    pub(super) fn parameters(&mut self, cx: &mut Context<'_>, p: Vec2, w: f32) {
        let layer = &self.layers[self.layer];
        let node = &layer.states[self.state];
        let spec = &self.live.doc["layers"][self.layer];
        let edges = spec["transitions"].as_array();
        if let Some(edges) = edges.filter(|e| !e.is_empty()) {
            let i = self.live.edge % edges.len();
            let e = &edges[i];
            let label = format!(
                "{} > {}   /   {:.2}s",
                e["from"].as_str().unwrap_or("*"),
                e["to"].as_str().unwrap_or(""),
                e["blend"].as_f64().unwrap_or_default()
            );
            if cx.button(p, w * 0.5, &label, false) {
                self.live.edge = (i + 1) % edges.len();
            }
            let condition = e["when"].as_str().unwrap_or_default();
            if cx.button(
                p + Vec2::X * (w * 0.5 + 6.),
                w * 0.5 - 6.,
                &format!("If   {condition}"),
                false,
            ) {
                self.field = Some((Field::Condition(self.layer, i), condition.into()));
                self.playing = false;
            }
        }
        let blend = &spec["states"][&node.name]["blend1d"];
        let points = blend["points"].as_array();
        let param = blend["param"].as_str();
        let count = self.live.inputs.len();
        let base = p + Vec2::Y * 46.;
        if cx.button(base, 110., &format!("Inputs {count} >"), false) && count > 0 {
            self.live.page = (self.live.page + 2) % count;
        }
        cx.label(
            base + Vec2::new(124., 6.),
            self.live.weights.clone(),
            ACTIVE,
        );
        for row in 0..count.min(2) {
            let i = (row + self.live.page) % count;
            let input = &mut self.live.inputs[i];
            let at = base + Vec2::Y * (42. + row as f32 * 48.);
            let is_blend = Some(input.name.as_str()) == param;
            let numeric = input.kind == "f32";
            let (lo, hi) = if is_blend && let Some(points) = points.filter(|v| v.len() > 1) {
                (
                    points[0][0].as_f64().unwrap() as f32,
                    points.last().unwrap()[0].as_f64().unwrap() as f32,
                )
            } else if numeric {
                (-input.range, input.range)
            } else {
                (0., 1.)
            };
            let value = match input.kind.as_str() {
                "bool" => if input.value > 0. { "On" } else { "Off" }.to_string(),
                "foot" => if input.value > 0. { "Right" } else { "Left" }.to_string(),
                _ => format!("{:.2}", input.value),
            };
            if cx.button(at, 164., &format!("{}   {value}", input.name), false) {
                if numeric {
                    self.field = Some((Field::Number(i), input.value.to_string()));
                } else {
                    input.value = 1. - input.value;
                    self.live.dirty = true;
                }
            }
            let start = at + Vec2::new(184., 17.);
            let width = w - 198.;
            let pos = |v: f32| start + Vec2::X * (width * ((v - lo) / (hi - lo)).clamp(0., 1.));
            cx.line(start, pos(hi), 3., LINE);
            cx.line(start, pos(input.value), 3., ACTIVE);
            if is_blend && let Some(points) = points {
                for point in points {
                    let v = point[0].as_f64().unwrap() as f32;
                    let x = pos(v);
                    cx.line(x - Vec2::Y * 7., x + Vec2::Y * 7., 3., GOLD);
                    if points.len() <= 6 {
                        cx.label(x - Vec2::new(8., 27.), v.to_string(), MUTED);
                    }
                }
            }
            let knob = pos(input.value);
            cx.line(knob - Vec2::Y * 6., knob + Vec2::Y * 6., 11., ACTIVE);
            if let Some(q) = cx.cursor {
                if cx.pressed
                    && (q.y - start.y).abs() < 17.
                    && (start.x - 8. ..=start.x + width + 8.).contains(&q.x)
                {
                    self.drag = Some(Drag::Slider(i, lo, hi));
                }
                if let Some(Drag::Slider(j, a, b)) = self.drag
                    && j == i
                {
                    let t = ((q.x - start.x) / width).clamp(0., 1.);
                    input.value = if numeric { a + (b - a) * t } else { t.round() };
                    self.live.dirty = true;
                }
            }
        }
    }
    pub(super) fn contacts(&mut self, cx: &mut Context<'_>, base: Vec2, w: f32) {
        let id = self.clip().name.clone();
        let duration = self.clip().duration;
        let fps = f32::from(self.events.data.fps);
        let names = self
            .events
            .data
            .clips
            .get(&id)
            .map(|c| c.contacts.keys().cloned().collect::<Vec<_>>())
            .unwrap_or_default();
        if !names.contains(&self.contact) {
            self.contact = names.first().cloned().unwrap_or_default();
        }
        let at = base + Vec2::Y * 49.;
        let mut spans = self.spans();
        let x =
            |f: f32| at + Vec2::X * (w * (f / (fps * duration).max(f32::EPSILON)).clamp(0., 1.));
        cx.line(at, at + Vec2::X * w, 2., LINE);
        if let Some(q) = cx.cursor {
            if cx.pressed
                && (q.y - at.y).abs() < 16.
                && (base.x - 6. ..=base.x + w + 6.).contains(&q.x)
            {
                self.selected = None;
                self.playing = false;
                self.live.scrub = true;
                let mut hits = Vec::new();
                for (i, pair) in spans.iter().enumerate() {
                    for (k, f) in pair.iter().enumerate() {
                        let d = (q.x - x(*f).x).abs();
                        if d < 8. {
                            hits.push((d, (i, k)));
                        }
                    }
                }
                hits.sort_by(|a, b| a.0.total_cmp(&b.0));
                self.span = hits.first().map(|hit| {
                    let ties = hits.iter().take_while(|h| h.0 == hit.0).count();
                    let next = hits[..ties]
                        .iter()
                        .position(|h| Some(h.1) == self.span)
                        .map_or(0, |i| (i + 1) % ties);
                    hits[next].1
                });
                self.drag = Some(self.span.map_or(Drag::Seek, |(i, k)| Drag::Span(i, k, q.x)));
            }
            if let Some(Drag::Span(i, k, start)) = self.drag {
                self.seconds =
                    (spans[i][k] / fps + (q.x - start) / w * duration).clamp(0., duration);
                let frame = self.frame();
                let pair = &mut spans[i];
                if (q.x - start).abs() >= 2. {
                    pair[k] = if k == 0 {
                        frame.min(pair[1])
                    } else {
                        frame.max(pair[0])
                    };
                    self.seconds = pair[k] / fps;
                    if !cx.held {
                        self.drag = None;
                        self.save_spans(spans, Some((i, k)));
                        return;
                    }
                } else {
                    self.seconds = pair[k] / fps
                }
            }
        }
        for (i, pair) in spans.iter().enumerate() {
            cx.line(x(pair[0]), x(pair[1]), 6., MUTED);
            for (k, f) in pair.iter().enumerate() {
                let pt = x(*f);
                cx.line(
                    pt - Vec2::Y * 8.,
                    pt + Vec2::Y * 8.,
                    6.,
                    if self.span == Some((i, k)) {
                        TEXT
                    } else {
                        GOLD
                    },
                );
            }
        }
        let row = at + Vec2::Y * 24.;
        let label = if self.contact.is_empty() {
            "Contacts".into()
        } else {
            format!("{}  >", self.contact)
        };
        if cx.button(row, 126., &label, false) && !names.is_empty() {
            let next =
                (names.iter().position(|n| n == &self.contact).unwrap_or(0) + 1) % names.len();
            self.contact = names[next].clone();
            self.span = None;
        }
        if cx.button(row + Vec2::X * 134., 100., "+ Track", false) {
            self.field = Some((Field::Contact, String::new()));
        }
        if cx.button(row + Vec2::X * 242., 90., "+ Span", false) {
            if self.contact.is_empty() {
                self.field = Some((Field::Contact, String::new()));
            } else {
                self.add_span();
            }
        }
        if cx.button(row + Vec2::X * 340., w - 340., "Delete", false) {
            self.delete();
        }
    }
}

// A nested blend is a grid. Keep the authored X positions, including irregular rows.
impl Animation {
    pub(super) fn pad(&mut self, cx: &mut Context<'_>, origin: Vec2, width: f32) {
        let layer = &self.layers[self.layer];
        let states = &self.live.doc["layers"][self.layer]["states"];
        let blend = &states[&layer.states[self.state].name]["blend1d"];
        let Some(rows) = blend["points"].as_array() else {
            return;
        };
        let Some(x) = self
            .live
            .inputs
            .iter()
            .position(|v| blend["param"] == v.name)
        else {
            return;
        };
        let mut points = Vec::new();
        let mut vertical = None;
        for row in rows {
            let Some(name) = row[1].as_str().or_else(|| row[1]["blend"].as_str()) else {
                continue;
            };
            let state = &states[name]["blend1d"];
            let nested = if state.is_null() {
                &self.live.doc["blends"][name]
            } else {
                state
            };
            let Some(y) = self
                .live
                .inputs
                .iter()
                .position(|v| nested["param"] == v.name)
            else {
                continue;
            };
            if y == x || vertical.is_some_and(|i| i != y) {
                return;
            }
            vertical = Some(y);
            for p in nested["points"].as_array().into_iter().flatten() {
                points.push(Vec2::new(
                    row[0].as_f64().unwrap() as f32,
                    p[0].as_f64().unwrap() as f32,
                ));
            }
        }
        let Some(y) = vertical else {
            let Some((first, last)) = rows.first().zip(rows.last()) else {
                return;
            };
            let lo = first[0].as_f64().unwrap() as f32;
            let hi = last[0].as_f64().unwrap() as f32;
            if lo >= hi {
                return;
            }
            let input = &mut self.live.inputs[x];
            let base = origin + Vec2::Y * 62.;
            let end = base + Vec2::X * width;
            if let Some(q) = cx.cursor {
                let t = (q.x - base.x) / width;
                if cx.pressed && (q.y - base.y).abs() < 20. && (-0.04..=1.04).contains(&t) {
                    self.drag = Some(Drag::Pad);
                }
                if matches!(self.drag, Some(Drag::Pad)) {
                    input.value = lo + (hi - lo) * t.clamp(0., 1.);
                    self.live.dirty = true;
                }
            }
            cx.label(
                origin,
                format!("BLEND    /    {}   {:.2}", input.name, input.value),
                TEXT,
            );
            cx.line(base, end, 3., LINE);
            let map = |f: f32| base + Vec2::X * width * ((f - lo) / (hi - lo)).clamp(0., 1.);
            for row in rows {
                let at = map(row[0].as_f64().unwrap() as f32);
                cx.line(at - Vec2::Y * 9., at + Vec2::Y * 9., 4., GOLD);
                if rows.len() <= 4
                    && let Some(name) = row[1].as_str().or_else(|| row[1]["clip"].as_str())
                {
                    cx.label(
                        at + Vec2::new(-6., 18.),
                        name.chars().take(9).collect::<String>(),
                        MUTED,
                    );
                }
            }
            let v = map(input.value);
            cx.line(v - Vec2::Y * 7., v + Vec2::Y * 7., 14., ACTIVE);
            return;
        };
        let min = points
            .iter()
            .copied()
            .fold(Vec2::splat(f32::INFINITY), Vec2::min);
        let max = points
            .iter()
            .copied()
            .fold(Vec2::splat(f32::NEG_INFINITY), Vec2::max);
        if min.x >= max.x || min.y >= max.y {
            return;
        }
        let size = Vec2::new(width, -150.);
        let base = origin + Vec2::Y * 190.;
        let map = |v: Vec2| base + size * ((v - min) / (max - min)).clamp(Vec2::ZERO, Vec2::ONE);
        if let Some(q) = cx.cursor {
            let t = (q - base) / size;
            if cx.pressed && t.cmpge(Vec2::ZERO).all() && t.cmple(Vec2::ONE).all() {
                self.drag = Some(Drag::Pad);
            }
            if matches!(self.drag, Some(Drag::Pad)) {
                let v = min + t.clamp(Vec2::ZERO, Vec2::ONE) * (max - min);
                self.live.inputs[x].value = v.x;
                self.live.inputs[y].value = v.y;
                self.live.dirty = true;
            }
        }
        let a = &self.live.inputs[x];
        let b = &self.live.inputs[y];
        cx.label(
            origin,
            format!("{} {:.2}  /  {} {:.2}", a.name, a.value, b.name, b.value),
            TEXT,
        );
        cx.label(base + Vec2::Y * 9., min.x.to_string(), MUTED);
        cx.label(base + Vec2::new(width - 12., 9.), max.x.to_string(), MUTED);
        cx.label(base + Vec2::new(-24., -18.), min.y.to_string(), MUTED);
        cx.label(base + Vec2::new(-24., size.y), max.y.to_string(), MUTED);
        for corner in [Vec2::new(min.x, max.y), Vec2::new(max.x, min.y)] {
            cx.line(map(min), map(corner), 2., LINE);
            cx.line(map(max), map(corner), 2., LINE);
        }
        for p in points {
            let at = map(p);
            cx.line(at - Vec2::Y * 4., at + Vec2::Y * 4., 8., GOLD);
        }
        let v = map(Vec2::new(a.value, b.value));
        cx.line(
            Vec2::new(base.x, v.y),
            Vec2::new(base.x + width, v.y),
            1.,
            ACTIVE,
        );
        cx.line(
            Vec2::new(v.x, base.y),
            Vec2::new(v.x, base.y + size.y),
            1.,
            ACTIVE,
        );
        cx.line(v - Vec2::Y * 6., v + Vec2::Y * 6., 12., ACTIVE);
    }
}

// Show named lanes together. A row cycles keys, including coincident endpoints.
impl Animation {
    pub(super) fn tracks(&mut self, cx: &mut Context<'_>, b: Bounds) {
        let fps = f32::from(self.events.data.fps);
        let at = Vec2::new(24., b.height - 214.);
        let right = b.x - 24.;
        let start = at.x + 155.;
        let duration = self.clip().duration;
        let pos = |frame: f32| {
            start + (right - start) * (frame / (duration * fps).max(f32::EPSILON)).clamp(0., 1.)
        };
        cx.line(
            at + Vec2::new(-24., 103.),
            Vec2::new(b.x, at.y + 103.),
            222.,
            [0.014, 0.023, 0.04, 1.],
        );
        if cx.button(at, 62., "Undo", false) {
            self.history(false);
        }
        if cx.button(at + Vec2::X * 67., 62., "Redo", false) {
            self.history(true);
        }
        let action = if self.selected.is_some() || self.span.is_some() {
            "Move"
        } else {
            "Seek"
        };
        if cx.button(
            at + Vec2::X * 136.,
            155.,
            &format!("{action}  {:.2} f", self.seconds * fps),
            false,
        ) {
            self.field = Some((Field::Frame, String::new()));
            self.playing = false;
        }
        if right > 560. {
            let mode = if self.live.scrub { "Source" } else { "Graph" };
            let selected = if let Some((i, k)) = self.span {
                format!(
                    "{} #{} {}",
                    self.contact,
                    i + 1,
                    if k == 0 { "start" } else { "end" }
                )
            } else if let Some(i) = self.selected {
                self.events.data.clips[&self.clip().name].events[i]
                    .name
                    .clone()
            } else {
                format!("{} fps", self.events.data.fps)
            };
            cx.label(
                at + Vec2::new(365., 6.),
                format!("{mode}    /    {selected}"),
                MUTED,
            );
        }
        let ruler = at.y + 61.;
        let width = right - start;
        let tick_count = if width > 400. { 4 } else { 2 };
        cx.label(at + Vec2::Y * 39., "TRACKS    /    f", MUTED);
        for n in 0..=tick_count {
            let f = duration * fps * n as f32 / tick_count as f32;
            let x = pos(f);
            cx.line(
                Vec2::new(x, ruler - 4.),
                Vec2::new(x, ruler + 115.),
                1.,
                LINE,
            );
            cx.label(
                Vec2::new(x.min(right - 34.), ruler - 24.),
                format!("{f:.1}"),
                MUTED,
            );
        }
        if let Some(q) = cx.cursor {
            if cx.pressed && (start..=right).contains(&q.x) && (at.y + 36. ..=ruler).contains(&q.y)
            {
                self.selected = None;
                self.span = None;
                self.drag = Some(Drag::Lane(q.x, None));
            }
            if let Some(Drag::Lane(grab, original)) = self.drag {
                self.playing = false;
                self.live.scrub = true;
                let delta = (q.x - grab) / width * duration;
                self.seconds = original
                    .map_or((q.x - start) / width * duration, |f| f / fps + delta)
                    .clamp(0., duration);
                if let Some(f) = original
                    && (q.x - grab).abs() < 2.
                {
                    self.seconds = f / fps;
                } else {
                    self.seconds = self.frame() / fps;
                    if let Some((i, k)) = self.span {
                        let pair = self.spans()[i];
                        self.seconds = if k == 0 {
                            self.seconds.min(pair[1] / fps)
                        } else {
                            self.seconds.max(pair[0] / fps)
                        };
                    }
                    if !cx.held && original.is_some() {
                        self.drag = None;
                        self.move_to(self.frame());
                    }
                }
            }
        }
        let mut insert = None;
        let Some(meta) = self.events.data.clips.get(&self.clip().name) else {
            return;
        };
        let mut rows = std::collections::BTreeMap::<(&str, bool), Vec<(f32, usize, usize)>>::new();
        for (i, e) in meta.events.iter().enumerate() {
            rows.entry((&e.name, false))
                .or_default()
                .push((e.frame, i, 0));
        }
        for (name, pairs) in &meta.contacts {
            for (i, pair) in pairs.iter().enumerate() {
                for (k, f) in pair.iter().enumerate() {
                    rows.entry((name, true)).or_default().push((*f, i, k));
                }
            }
        }
        if cx.cursor.is_some_and(|q| q.x < b.x && q.y >= at.y) && cx.wheel != 0. {
            self.track_scroll = self
                .track_scroll
                .saturating_add_signed(-cx.wheel.signum() as isize);
        }
        self.track_scroll = self.track_scroll.min(rows.len().saturating_sub(4));
        let count = rows.len().min(4);
        for (row, ((name, contact), keys)) in
            rows.into_iter().skip(self.track_scroll).take(4).enumerate()
        {
            let p = at + Vec2::Y * (62. + row as f32 * 28.);
            let y = p.y + 15.;
            let selected = if contact {
                self.span.filter(|_| self.contact == name)
            } else {
                self.selected.map(|i| (i, 0))
            };
            let current = keys.iter().position(|&(_, i, k)| selected == Some((i, k)));
            cx.line(Vec2::new(start, y), Vec2::new(right, y), 1., LINE);
            for &(f, i, k) in &keys {
                let frame = if selected == Some((i, k))
                    && matches!(self.drag, Some(Drag::Lane(_, Some(_))))
                {
                    self.seconds * fps
                } else {
                    f
                };
                let pt = Vec2::new(pos(frame), y);
                if contact && k == 0 {
                    let end = if selected == Some((i, 1))
                        && matches!(self.drag, Some(Drag::Lane(_, Some(_))))
                    {
                        self.seconds * fps
                    } else {
                        keys[2 * i + 1].0
                    };
                    cx.line(pt, Vec2::new(pos(end), y), 5., MUTED);
                }
                cx.line(
                    pt - Vec2::Y * 6.,
                    pt + Vec2::Y * 6.,
                    5.,
                    if selected == Some((i, k)) { TEXT } else { GOLD },
                );
            }
            let mut choice = None;
            let mut drag = false;
            cx.label(Vec2::new(start - 30., y - 11.), "+", ACTIVE);
            if let Some(q) = cx.cursor
                && cx.pressed
                && (q.y - y).abs() < 14.
            {
                if (start - 38. ..start - 8.).contains(&q.x) {
                    insert = Some((name.to_string(), contact));
                } else if (at.x..start - 38.).contains(&q.x) {
                    choice = Some(current.map_or(0, |n| (n + 1) % keys.len()));
                } else if (start - 6. ..=right + 6.).contains(&q.x) {
                    drag = true;
                    choice = keys
                        .iter()
                        .enumerate()
                        .min_by(|(_, a), (_, b)| {
                            (pos(a.0) - q.x).abs().total_cmp(&(pos(b.0) - q.x).abs())
                        })
                        .filter(|(_, key)| (pos(key.0) - q.x).abs() < 8.)
                        .map(|(n, key)| current.filter(|&j| keys[j].0 == key.0).unwrap_or(n));
                    if choice.is_none() {
                        self.playing = false;
                        self.live.scrub = true;
                        self.selected = None;
                        self.span = None;
                        self.seconds = ((q.x - start) / width).clamp(0., 1.) * duration;
                        self.seconds = self.frame() / fps;
                        self.drag = Some(Drag::Lane(q.x, None));
                    }
                }
            }
            cx.label(
                p + Vec2::Y * 4.,
                format!(
                    "{} {}",
                    if contact { "C" } else { "E" },
                    name.chars().take(10).collect::<String>()
                ),
                if current.is_some() { ACTIVE } else { TEXT },
            );
            if let Some(n) = choice {
                let (f, i, k) = keys[n];
                if drag && let Some(q) = cx.cursor {
                    self.drag = Some(Drag::Lane(q.x, Some(f)));
                }
                self.seconds = f / fps;
                self.playing = false;
                self.live.scrub = true;
                self.span = contact.then_some((i, k));
                self.selected = (!contact).then_some(i);
                if contact {
                    self.contact = name.to_string();
                }
            }
        }
        if let Some((name, contact)) = insert {
            self.playing = false;
            if contact {
                self.contact = name;
                self.add_span();
            } else {
                self.save(None, name);
            }
        }
        if count > 0 {
            let pt = Vec2::new(pos(self.seconds * fps), ruler);
            cx.line(pt, pt + Vec2::Y * 28. * count as f32, 2., ACTIVE);
        }
    }
}
