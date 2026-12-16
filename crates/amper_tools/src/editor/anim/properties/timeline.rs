use super::super::panel::{ACTIVE, GOLD, LINE, MUTED, TEXT};
use super::*;

pub(super) enum Gesture {
    Seek,
    Pan(f32),
    Box(Vec2),
    Move(Vec2, f32),
    Handle(usize, usize, usize, Vec2, f32, f32, [f64; 2]),
}

fn diamond(cx: &mut Context<'_>, p: Vec2, selected: bool) {
    let color = if selected { GOLD } else { ACTIVE };
    for i in -6i32..=6 {
        let x = Vec2::X * i as f32;
        let y = Vec2::Y * (6 - i.abs()) as f32;
        cx.line(p + x - y, p + x + y, 1.6, color);
    }
}

impl Timeline {
    pub(super) fn toggle_curve(&mut self, i: usize) {
        self.curve = !self.curve;
        if self.curve {
            self.selected.retain(|&(track, _)| track == i);
            self.channel = 0;
            self.status = "Drag handles in Cubic mode".into();
        }
    }
    pub(super) fn history(&mut self, redo: bool) -> Result<(), Error> {
        self.events.history(redo)?;
        self.changed(Selection::new());
        self.status = if redo { "Redone" } else { "Undone" }.into();
        Ok(())
    }
    fn key(&mut self, key: &KeyStroke) -> Result<(), Error> {
        let PhysicalKey::Code(code) = key.physical else {
            return Ok(());
        };
        if matches!(code, ControlLeft | ControlRight | SuperLeft | SuperRight) {
            self.ctrl = key.pressed;
        }
        if !key.pressed {
            return Ok(());
        }
        if let Some(length) = &mut self.length {
            match code {
                Escape => self.length = None,
                Enter | NumpadEnter => {
                    let frames = length.parse()?;
                    self.length = None;
                    self.resize(frames)?;
                }
                Backspace => {
                    length.pop();
                }
                _ => {
                    if let Some(t) = &key.text {
                        length.extend(
                            t.chars()
                                .filter(char::is_ascii_digit)
                                .take(6 - length.len()),
                        );
                    }
                }
            }
        } else if self.filtering {
            match code {
                Enter | Escape => self.filtering = false,
                Backspace => {
                    self.filter.pop();
                }
                _ => {
                    if let Some(t) = &key.text {
                        self.filter.extend(t.chars().filter(|c| !c.is_control()));
                    }
                }
            }
            self.scroll = 0;
            self.selected.clear();
        } else if self.drag.is_some() {
            if code == Escape {
                self.drag = None;
            }
        } else {
            match code {
                KeyZ | KeyY if self.ctrl => self.history(code == KeyY)?,
                KeyC if self.ctrl => {
                    self.clipboard = self.picked();
                    self.status = format!("Copied {} keys", self.selected.len());
                }
                KeyV if self.ctrl => self.edit(Edit::Paste)?,
                KeyX if self.ctrl => {
                    self.clipboard = self.picked();
                    self.edit(Edit::Delete)?;
                }
                ArrowLeft | ArrowRight if self.ctrl && !self.selected.is_empty() => {
                    let delta = if code == ArrowLeft { -1. } else { 1. };
                    self.edit(Edit::Move(delta, 0.))?;
                }
                Delete | Backspace => self.edit(Edit::Delete)?,
                Space => {
                    if !self.playing && self.frame >= self.end() {
                        self.frame = 0.;
                    }
                    self.playing = !self.playing;
                }
                Home => self.seek(0.),
                End => self.seek(self.end()),
                ArrowLeft => self.seek(self.frame - 1.),
                ArrowRight => self.seek(self.frame + 1.),
                Escape => {
                    self.selected.clear();
                    self.curve = false;
                }
                _ => {}
            }
        }
        Ok(())
    }
    fn draw(&mut self, cx: &mut Context<'_>, b: Bounds) -> Result<(), Error> {
        let origin = Vec2::new(b.x, b.y);
        let pos = |x, y| origin + Vec2::new(x, y);
        // Overlay panels composite above lines. Paint the backing first so
        // key diamonds and curves retain their contrast.
        if b.width > 16. {
            for y in (6..b.height as usize).step_by(8) {
                let y = y as f32;
                cx.line(
                    pos(6., y),
                    pos(b.width - 6., y),
                    12.,
                    [0.065, 0.095, 0.14, 1.],
                );
            }
        }
        if b.width < 615. || b.height < 260. {
            cx.label(
                pos(10., 10.),
                "Widen window for tracks   /   F8 to close",
                TEXT,
            );
            return Ok(());
        }
        if cx.pressed {
            self.length = None;
            self.filtering = false;
        }
        if cx.button(
            pos(10., 4.),
            64.,
            if self.playing { "Pause" } else { "Play" },
            self.playing,
        ) {
            if !self.playing && self.frame >= self.end() {
                self.frame = 0.;
            }
            self.playing = !self.playing;
        }
        if cx.button(
            pos(82., 4.),
            76.,
            if self.snap { "Snap 1f" } else { "Free" },
            self.snap,
        ) {
            self.snap = !self.snap;
        }
        if cx.button(pos(166., 4.), 54., "Undo", false) {
            self.history(false)?;
        }
        if cx.button(pos(226., 4.), 54., "Redo", false) {
            self.history(true)?;
        }
        if let Some(i) = self.active {
            let track = &self.tracks()[i];
            let flag = self
                .base
                .get(&track.target.node)
                .and_then(|e| read(e, &track.target))
                .is_some_and(|v| v.1);
            let mode = track.mode;
            if cx.button(pos(290., 4.), 85., &format!("{mode:?}"), true) && !flag {
                self.edit(Edit::Mode(
                    i,
                    match mode {
                        Interpolation::Nearest => Interpolation::Linear,
                        Interpolation::Linear => Interpolation::Cubic,
                        Interpolation::Cubic => Interpolation::Nearest,
                    },
                ))?;
            }
            if !flag {
                let ease = self.selected.first().map_or("Ease", |&(i, j)| {
                    match self.tracks()[i].keys[j].ease {
                        2. => "Ease in",
                        -2. => "Ease out",
                        _ => "Ease 1",
                    }
                });
                if cx.button(pos(382., 4.), 88., ease, false) && !self.selected.is_empty() {
                    self.edit(Edit::Ease)?;
                }
                if cx.button(pos(476., 4.), 67., "Curve", self.curve) {
                    self.toggle_curve(i);
                }
                if self.curve {
                    let n = self.tracks()[i].keys[0].values.len();
                    let names = if n == 4 {
                        ["R", "G", "B", "A"]
                    } else {
                        ["X", "Y", "Z", ""]
                    };
                    self.channel = self.channel.min(n - 1);
                    if cx.button(pos(550., 4.), 44., names[self.channel], true) {
                        self.channel = (self.channel + 1) % n;
                    }
                }
            }
        }
        if b.width >= 740. {
            cx.label(
                pos(b.width - 130., 10.),
                format!("{:.2} f", self.frame),
                GOLD,
            );
        }
        let filter = if self.curve {
            "Back to tracks".into()
        } else if self.filtering {
            format!("{}_", self.filter)
        } else if self.filter.is_empty() {
            "Filter tracks".into()
        } else {
            self.filter.clone()
        };
        if cx.button(pos(10., 43.), 183., &filter, self.filtering) {
            self.filtering = !self.curve;
            self.curve = false;
        }
        let left = b.x + 212.;
        let right = b.x + b.width - 35.;
        let top = b.y + 81.;
        let bottom = b.y + b.height - 51.;
        let end = self.end();
        let ruler = cx.cursor.filter(|p| {
            p.x >= left
                && p.x <= right
                && p.y >= b.y + 38.
                && (p.y < top || self.ctrl && p.y <= bottom)
        });
        let old = end / self.zoom;
        if let Some(p) = ruler
            && cx.wheel != 0.
            && self.drag.is_none()
        {
            let ratio = ((p.x - left) / (right - left)).clamp(0., 1.);
            self.zoom =
                (self.zoom * 2_f32.powf(cx.wheel.clamp(-1., 1.))).clamp(1., (end * 16.).max(1.));
            self.timeline_start += ratio * (old - end / self.zoom);
        }
        let span = end / self.zoom;
        let y = b.height - 36.;
        if cx.button(pos(b.width - 336., y), 35., "‹", false) {
            self.timeline_start -= span * 0.5;
        }
        if cx.button(
            pos(b.width - 301., y),
            90.,
            &format!("{:.0}x Fit", self.zoom),
            false,
        ) {
            self.zoom = 1.;
            self.timeline_start = 0.;
        }
        if cx.button(pos(b.width - 211., y), 35., "›", false) {
            self.timeline_start += span * 0.5;
        }
        let span = end / self.zoom;
        self.timeline_start = self.timeline_start.clamp(0., (end - span).max(0.));
        let bar = b.y + b.height - 44.;
        let width = right - left;
        let thumb = (width / self.zoom).max(24.);
        let travel = width - thumb;
        let range = end - span;
        let mut thumb_x = left;
        if travel > 0. && range > 0. {
            thumb_x += travel * self.timeline_start / range;
            if let Some(p) = cx.cursor {
                if cx.pressed
                    && self.drag.is_none()
                    && (p.y - bar).abs() <= 6.
                    && (left..=right).contains(&p.x)
                {
                    let grab = if (thumb_x..=thumb_x + thumb).contains(&p.x) {
                        p.x - thumb_x
                    } else {
                        thumb / 2.
                    };
                    self.drag = Some(Gesture::Pan(grab));
                }
                if let Some(Gesture::Pan(grab)) = self.drag {
                    thumb_x = (p.x - grab).clamp(left, left + travel);
                    self.timeline_start = range * (thumb_x - left) / travel;
                }
            }
        }
        cx.line(Vec2::new(left, bar), Vec2::new(right, bar), 4., LINE);
        cx.line(
            Vec2::new(thumb_x, bar),
            Vec2::new(thumb_x + thumb, bar),
            6.,
            if travel > 0. { ACTIVE } else { MUTED },
        );
        let start = self.timeline_start;
        let step = (right - left) / span;
        let x = |frame: f32| left + (frame - start) * step;
        let point = |f, y| Vec2::new(x(f), y);
        let cursor = cx.cursor;
        let press = cursor.filter(|p| cx.pressed && p.y >= b.y + 43. && p.y <= bottom);
        let ticks = ((right - left) / 78.).floor().max(1.);
        for n in 0..=ticks as i32 {
            let raw = start + span * n as f32 / ticks;
            let f = if span >= 10. {
                raw.round().clamp(start, start + span)
            } else {
                raw
            };
            let text = if span < 10. {
                format!("{f:.3}")
            } else {
                format!("{f:.0}")
            };
            cx.frame.fitted_values.push((
                point(f, top - 31.) - Vec2::X * (text.len() as f32 * 5.).min(33.),
                text,
                MUTED,
                64.,
            ));
            cx.line(point(f, top - 5.), point(f, bottom), 1., LINE);
        }
        if press.is_some_and(|p| p.x >= left - 6. && p.y < top) {
            self.drag = Some(Gesture::Seek);
        }
        let mut tip = None;
        let mut hits = Vec::new();
        let mut handle = None;
        let mut pixels_per_unit = None;
        if let Some(i) = self.active.filter(|_| self.curve) {
            let track = &self.tracks()[i];
            let c = self.channel;
            let mut low = f32::INFINITY;
            let mut high = f32::NEG_INFINITY;
            for k in &track.keys {
                for offset in [0., k.handle(c, 0)[1], k.handle(c, 1)[1]] {
                    let v = (k.values[c] + offset) as f32;
                    low = low.min(v);
                    high = high.max(v);
                }
            }
            if high == low {
                low -= 0.5;
                high += 0.5;
            }
            let scale = (bottom - top - 46.) / (high - low);
            pixels_per_unit = Some(scale);
            let xy = |f, v: f64| point(f, bottom - 23. - (v as f32 - low) * scale);
            let target = &track.target;
            cx.frame
                .fitted_values
                .push((pos(16., 94.), target.node.clone(), ACTIVE, 120.));
            cx.frame
                .fitted_values
                .push((pos(16., 122.), target.property.clone(), TEXT, 120.));
            if cursor.is_some_and(|p| p.x < left && p.y >= top && p.y <= bottom) {
                tip = Some(format!(
                    "{} / {} / {}",
                    target.node,
                    target.component.as_deref().unwrap_or("Transform"),
                    target.property
                ));
            }
            cx.label(pos(16., 162.), format!("Max   {high:.3}"), MUTED);
            cx.label(pos(16., 190.), format!("Min    {low:.3}"), MUTED);
            for n in 0..=4 {
                let y = bottom - 23. - (bottom - top - 46.) * n as f32 / 4.;
                cx.line(Vec2::new(left, y), Vec2::new(right, y), 1., LINE);
                cx.label(
                    Vec2::new(left - 65., y - 10.),
                    format!("{:.2}", low + (high - low) * n as f32 / 4.),
                    MUTED,
                );
            }
            let mut draft;
            let track = if let Some(Gesture::Handle(_, j, side, _, _, _, point)) = &self.drag {
                draft = track.clone();
                let k = &mut draft.keys[*j];
                k.handles.resize(k.values.len(), [[1. / 3., 0.]; 2]);
                k.handles[c][*side] = *point;
                &draft
            } else {
                track
            };
            let mut last = xy(start, track.sample(start, c).unwrap());
            for n in 1..=400 {
                let f = start + span * n as f32 / 400.;
                let p = xy(f, track.sample(f, c).unwrap());
                cx.line(last, p, 2., ACTIVE);
                last = p;
            }
            for (j, k) in track.keys.iter().enumerate() {
                if !(start..=start + span).contains(&k.frame) {
                    continue;
                }
                let center = xy(k.frame, k.values[c]);
                hits.push(((i, j), center));
                if self.selected.contains(&(i, j)) && track.mode == Interpolation::Cubic {
                    for side in 0..2 {
                        let Some(other) =
                            track
                                .keys
                                .get(if side == 0 { j.wrapping_sub(1) } else { j + 1 })
                        else {
                            continue;
                        };
                        let dx = (other.frame - k.frame) * step;
                        let [u, v] = k.handle(c, side);
                        let q = center + Vec2::new(dx * u as f32, -scale * v as f32);
                        if !(left..=right).contains(&q.x) {
                            continue;
                        }
                        cx.line(center, q, 1.5, GOLD);
                        cx.line(q - Vec2::X * 3., q + Vec2::X * 3., 7., TEXT);
                        if press.is_some_and(|p| p.distance(q) <= 9.) {
                            handle = Some(Gesture::Handle(i, j, side, center, dx, scale, [u, v]));
                        }
                    }
                }
            }
        } else {
            let filter = self.filter.to_lowercase();
            let mut rows: Vec<_> = self
                .events
                .data
                .clips
                .get(CLIP)
                .map_or(&[][..], |c| c.tracks.as_slice())
                .iter()
                .enumerate()
                .filter(|(_, t)| {
                    let a = &t.target;
                    format!(
                        "{} {} {}",
                        a.node,
                        a.component.as_deref().unwrap_or(""),
                        a.property
                    )
                    .to_lowercase()
                    .contains(&filter)
                })
                .map(|(i, t)| (&t.target, i))
                .collect();
            rows.sort();
            let count = ((bottom - top) / 30.) as usize;
            if cx.wheel != 0. && ruler.is_none() {
                self.scroll = self
                    .scroll
                    .saturating_add_signed(-cx.wheel.signum() as isize);
            }
            self.scroll = self.scroll.min(rows.len().saturating_sub(count));
            if rows.is_empty() {
                cx.label(
                    pos(18., 102.),
                    if self.filter.is_empty() {
                        "Click a key in the inspector to add a track."
                    } else {
                        "No matching tracks"
                    },
                    TEXT,
                );
            }

            let mut chosen = None;
            for (n, (target, i)) in rows.into_iter().skip(self.scroll).take(count).enumerate() {
                let y = top + 16. + n as f32 * 30.;
                let component = target
                    .component
                    .as_deref()
                    .map_or(String::new(), |c| format!("{c}."));
                let property = format!("{component}{}", target.property);
                let node = target.node.rsplit('/').next().unwrap_or("");
                cx.frame.fitted_values.push((
                    Vec2::new(b.x + 12., y - 11.),
                    if self
                        .base
                        .get(&target.node)
                        .and_then(|e| read(e, target))
                        .is_some()
                    {
                        node.into()
                    } else {
                        format!("? {node}")
                    },
                    ACTIVE,
                    78.,
                ));
                cx.frame.fitted_values.push((
                    Vec2::new(b.x + 96., y - 11.),
                    property.clone(),
                    if self.active == Some(i) { GOLD } else { TEXT },
                    104.,
                ));
                if cursor.is_some_and(|p| p.x >= b.x && p.x < left && (p.y - y).abs() < 15.) {
                    tip = Some(format!("{}  /  {property}", target.node));
                }
                cx.line(Vec2::new(left, y), Vec2::new(right, y), 1., LINE);
                if press.is_some_and(|p| p.x < left - 8. && (p.y - y).abs() < 15.) {
                    chosen = Some(i);
                }
                let keys = &self.tracks()[i].keys;
                let lo = keys.partition_point(|k| k.frame < start);
                let hi = keys.partition_point(|k| k.frame <= start + span);
                for (j, k) in keys[lo..hi].iter().enumerate() {
                    hits.push(((i, lo + j), point(k.frame, y)));
                }
            }
            if let Some(i) = chosen {
                self.active = Some(i);
                self.channel = 0;
                self.selected.clear();
            }
        }
        // Use identical geometry for drawing and picking. Retain raw key
        // positions for the selection rectangle and drag previews.
        let mut groups: Vec<(std::ops::Range<usize>, Vec2)> = Vec::new();
        let mut first = 0;
        for i in 0..hits.len() {
            let (key, p) = hits[i];
            if !self.curve
                && hits.get(i + 1).is_some_and(|(next, q)| {
                    next.0 == key.0 && q.x - p.x < 16. && q.x - hits[first].1.x < 28.
                })
            {
                continue;
            }
            let center = if first == i {
                p
            } else {
                Vec2::new(
                    ((hits[first].1.x + p.x) * 0.5).clamp(left + 6., right - 6.),
                    p.y,
                )
            };
            // Pack adjacent badges together when the rounded caps would touch.
            if !self.curve
                && let Some((previous, at)) = groups.last_mut()
                && at.y == center.y
                && center.x - at.x
                    < if previous.len() > 1 && first < i {
                        26.
                    } else {
                        20.
                    }
                && (previous.len() > 1 || first < i)
            {
                previous.end = i + 1;
                at.x = ((hits[previous.start].1.x + p.x) * 0.5).clamp(left + 6., right - 6.);
            } else {
                groups.push((first..i + 1, center));
            }
            first = i + 1;
        }
        let badge_hit = |q: Vec2, center: Vec2| (q - center).abs().cmple(Vec2::new(13., 10.)).all();
        if let Some(g) = handle {
            self.drag = Some(g);
        } else if let Some(p) = press.filter(|p| p.y >= top && p.x >= left - 8.) {
            self.playing = false;
            if let Some((range, _)) = groups
                .iter()
                .filter(|(range, q)| {
                    if range.len() > 1 {
                        badge_hit(p, *q)
                    } else {
                        q.distance(p) < 10.
                    }
                })
                .min_by(|a, b| a.1.distance(p).total_cmp(&b.1.distance(p)))
            {
                let group = &hits[range.clone()];
                let key = group[0].0;
                let all = group.iter().all(|(k, _)| self.selected.contains(k));
                if self.ctrl && all {
                    for (k, _) in group {
                        self.selected.remove(k);
                    }
                } else {
                    if !self.ctrl && !all {
                        self.selected.clear();
                    }
                    self.selected.extend(group.iter().map(|v| v.0));
                }
                self.active = Some(key.0);
                self.frame = self.tracks()[key.0].keys[key.1].frame;
                self.dirty = true;
                // A badge center can fall between frames or be clamped near
                // a clip edge. Snap relative to the actual key time.
                if self.selected.contains(&key) {
                    self.drag = Some(Gesture::Move(p, self.frame));
                }
            } else {
                self.selected.clear();
                self.drag = Some(Gesture::Box(p));
            }
        }
        let mut offset = 0.;
        let mut vertical = 0.;
        if let Some(p) = cursor
            && let Some(mut gesture) = self.drag.take()
        {
            match &mut gesture {
                Gesture::Pan(_) => {}
                Gesture::Seek => self.seek(start + (p.x - left) / step),
                Gesture::Box(a) => {
                    let clip = |v: Vec2| v.clamp(Vec2::new(left, top), Vec2::new(right, bottom));
                    let lo = clip(p.min(*a));
                    let hi = clip(p.max(*a));
                    for q in [Vec2::new(lo.x, hi.y), Vec2::new(hi.x, lo.y)] {
                        cx.line(lo, q, 1., GOLD);
                        cx.line(q, hi, 1., GOLD);
                    }
                    self.selected = hits
                        .iter()
                        .filter(|(_, v)| v.cmpge(lo).all() && v.cmple(hi).all())
                        .map(|v| v.0)
                        .collect();
                    if !self.curve {
                        self.active = self.selected.first().map(|v| v.0);
                    }
                }
                Gesture::Move(start, anchor) => {
                    let raw = (p.x - start.x) / step;
                    let f = *anchor;
                    offset = if self.snap && (p.x - start.x).abs() > 2. {
                        (raw + f).round() - f
                    } else if (p.x - start.x).abs() > 2. {
                        raw
                    } else {
                        0.
                    };
                    for &(i, j) in &self.selected {
                        let frame = self.tracks()[i].keys[j].frame;
                        offset = offset.clamp(-frame, end - frame);
                    }
                    if pixels_per_unit.is_some() && (p.y - start.y).abs() > 2. {
                        vertical = p.y - start.y;
                    }
                    if !cx.held && (offset.abs() > 0.0001 || vertical != 0.) {
                        let dy = -f64::from(vertical / pixels_per_unit.unwrap_or(1.));
                        self.edit(Edit::Move(offset, dy))?;
                        self.seek(f + offset);
                    }
                }
                Gesture::Handle(i, j, side, center, dx, scale, value) => {
                    let d = p - *center;
                    *value = [
                        f64::from((d.x / *dx).clamp(0., 1.)),
                        f64::from(-d.y / *scale),
                    ];
                    cx.line(
                        *center,
                        p.clamp(Vec2::new(left, top), Vec2::new(right, bottom)),
                        2.,
                        TEXT,
                    );
                    if !cx.held {
                        self.edit(Edit::Handle(*i, *j, *side, *value))?;
                    }
                }
            }
            if cx.held {
                self.drag = Some(gesture);
            }
        }
        for (range, center) in groups {
            let group = &hits[range];
            if group.len() > 1 && offset == 0. {
                let picked = group
                    .iter()
                    .filter(|(key, _)| self.selected.contains(key))
                    .count();
                let selected = picked > 0;
                cx.line(
                    center - Vec2::X * 3.,
                    center + Vec2::X * 3.,
                    20.,
                    if selected { GOLD } else { ACTIVE },
                );
                let count = group.len();
                let label = if picked > 0 && picked < count {
                    format!("{picked}/{count}")
                } else {
                    count.to_string()
                };
                let width = if label.len() == 1 { 10. } else { 20. };
                cx.frame.fitted_values.push((
                    center - Vec2::new(width / 2., 11.),
                    label,
                    [0.05, 0.08, 0.12, 1.],
                    width,
                ));
                if cursor.is_some_and(|q| badge_hit(q, center)) {
                    tip = Some(format!(
                        "{count} keys   /   Click to select all   /   Ctrl + wheel to zoom"
                    ));
                }
            } else {
                for &(key, mut p) in group {
                    let selected = self.selected.contains(&key);
                    if selected {
                        p.x = (p.x + offset * step).clamp(left, right);
                        p.y = (p.y + vertical).clamp(top, bottom);
                    }
                    diamond(cx, p, selected);
                }
            }
        }
        if (start..=start + span).contains(&self.frame) {
            cx.line(
                point(self.frame, top - 8.),
                point(self.frame, bottom),
                2.,
                GOLD,
            );
        }
        let length = self.length.as_ref().map_or_else(
            || format!("Length  {} f", self.end()),
            |v| format!("Length  {v}_"),
        );
        if cx.button(
            pos(b.width - 166., b.height - 37.),
            156.,
            &length,
            self.length.is_some(),
        ) {
            self.playing = false;
            self.length = Some(String::new());
        }
        let footer = format!(
            "Scene    /    F8 close    /    {} selected    /    {}",
            self.selected.len(),
            self.status
        );
        if let Some(text) = tip {
            let width = b.width - 360.;
            let chars: Vec<_> = text.chars().collect();
            let lines = chars.chunks((width / 9.).max(1.) as usize);
            let rows = lines.len();
            for (i, line) in lines.enumerate() {
                let at = pos(14., b.height - 31. - (rows - i - 1) as f32 * 23.);
                if rows > 1 {
                    cx.frame
                        .panels
                        .push(amper_ui::Rect::new(at, Vec2::new(width, 23.)));
                }
                cx.frame
                    .fitted_values
                    .push((at, line.iter().collect(), GOLD, width));
            }
        } else {
            cx.label(
                pos(14., b.height - 31.),
                footer
                    .chars()
                    .take(((b.width - 355.) / 9.) as usize)
                    .collect::<String>(),
                MUTED,
            );
        }
        Ok(())
    }
}

impl EditorPanel<PanelCx<'_>> for Timeline {
    fn dock(&self) -> Dock {
        Dock::Bottom
    }
    fn extent(&self) -> f32 {
        302.
    }
    fn show(&mut self, c: &mut PanelCx<'_>, b: Bounds) {
        if c.pressed {
            *c.focused = true;
        }
        if !*c.focused {
            self.ctrl = false;
            self.length = None;
            self.filtering = false;
        }
        for key in c.keys {
            if let Err(e) = self.key(key) {
                self.status = e.to_string();
            }
        }
        if let Some(target) = c.editor.property_keys(true)
            && let Some(entity) = c.scene.read(&target.node)
        {
            if let Err(e) = self.insert(target, &entity) {
                self.status = e.to_string();
            }
            *c.focused = true;
        }
        if self.playing {
            if let Some(clip) = self.events.data.clips.get(CLIP) {
                self.frame = amper_anim::properties::advance(
                    clip,
                    self.events.data.fps,
                    self.frame,
                    self.dt.get(),
                );
                if !clip.looped && self.frame >= self.end() {
                    self.playing = false;
                }
            } else {
                self.frame =
                    (self.frame + self.dt.get() * f32::from(self.events.data.fps)) % self.end();
            }
            self.dirty = true;
        }
        // Wheel zoom also works before the panel gets keyboard focus.
        self.ctrl = c.editor.brush_modifiers().1;
        let mut cx = Context {
            frame: c.frame,
            cursor: c.cursor,
            pressed: c.pressed,
            held: c.held,
            wheel: c.wheel,
        };
        if let Err(e) = self.draw(&mut cx, b).and_then(|_| self.sample(c.scene)) {
            self.status = e.to_string();
        }
    }
}

#[test]
fn box_move_and_curve_value_drag_each_undo_once() -> Result<(), Error> {
    let events = Events::open(None, r#"{"version":2,"fps":30,"clips":{}}"#.into())?;
    let e = Entity::default();
    let mut t = Timeline::new(events, [("node".into(), e.clone())].into());
    t.seek(20.);
    for property in ["Position", "Scale"] {
        t.insert(
            Target {
                node: "node".into(),
                component: None,
                property: property.into(),
            },
            &e,
        )?;
    }
    let gesture = |timeline: &mut Timeline, a: Vec2, b: Vec2| -> Result<(), Error> {
        for (p, pressed, held) in [(a, true, true), (b, false, true), (b, false, false)] {
            timeline.draw(
                &mut Context {
                    frame: &mut DevOverlay::default(),
                    cursor: Some(p),
                    pressed,
                    held,
                    wheel: 0.,
                },
                Bounds {
                    width: 847.,
                    height: 302.,
                    ..Default::default()
                },
            )?;
        }
        Ok(())
    };
    gesture(&mut t, Vec2::new(293., 84.), Vec2::new(329., 141.))?;
    assert_eq!(t.selected.len(), 2);
    gesture(&mut t, Vec2::new(312., 97.), Vec2::new(361., 97.))?;
    assert!(t.tracks().iter().all(|v| v.keys[0].frame == 30.));
    t.history(false)?;
    assert!(t.tracks().iter().all(|v| v.keys[0].frame == 20.));
    t.seek(21.);
    t.insert(
        Target {
            node: "node".into(),
            component: None,
            property: "Position".into(),
        },
        &e,
    )?;
    t.selected.clear();
    let edge = Vec2::new(326., 97.);
    gesture(&mut t, edge, edge)?;
    assert_eq!(t.selected.len(), 2);
    t.snap = true;
    gesture(&mut t, edge, edge + Vec2::X * 5.)?;
    assert_eq!(t.tracks()[0].keys[0].frame, 21.);
    assert_eq!(t.tracks()[0].keys[1].frame, 22.);
    t.history(false)?;
    t.history(false)?;
    t.active = Some(0);
    t.toggle_curve(0);
    gesture(&mut t, Vec2::new(312., 166.), Vec2::new(312., 135.))?;
    assert!((t.tracks()[0].keys[0].values[0] - 0.25).abs() < 0.001);
    t.history(false)?;
    assert_eq!(t.tracks()[0].keys[0].values[0], 0.);
    Ok(())
}

#[test]
fn zoom_pan_and_fit() -> Result<(), Error> {
    let events = Events::open(None, r#"{"version":2,"fps":30,"clips":{}}"#.into())?;
    let mut t = Timeline::new(events, Default::default());
    t.ctrl = true;
    let mut draw = |x, y, pressed, held, wheel| -> Result<_, Error> {
        t.draw(
            &mut Context {
                frame: &mut DevOverlay::default(),
                cursor: Some(Vec2::new(x, y)),
                pressed,
                held,
                wheel,
            },
            Bounds {
                width: 847.,
                height: 302.,
                ..Default::default()
            },
        )?;
        Ok((t.zoom, t.timeline_start))
    };
    assert_eq!(draw(512., 120., false, false, 1.)?, (2., 30.));
    draw(512., 258., true, true, 0.)?;
    assert_eq!(draw(662., 258., false, false, 0.)?, (2., 60.));
    assert_eq!(draw(580., 280., true, true, 0.)?, (1., 0.));
    Ok(())
}
