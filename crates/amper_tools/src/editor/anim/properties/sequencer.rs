use super::super::panel::{ACTIVE, GOLD, LINE, MUTED, TEXT};
use super::*;
use amper_anim::sequence::{Clip, Content, Sequence};
use std::path::PathBuf;

#[path = "author.rs"]
mod author;
// The name belongs to the authored clip. Its allocation distinguishes simultaneous
// copies of the same cue even when an earlier copy ends. Never dereference the key.
fn audio_instance(name: &str, root: u32, local: u32) -> (String, i64, usize) {
    (
        name.to_owned(),
        i64::from(root) - i64::from(local),
        name.as_ptr().addr(),
    )
}

fn cue_window(sound: &amper_anim::sequence::SoundStart<'_>, fps: f32) -> amper_audio::CueWindow {
    let mut window = amper_audio::CueWindow {
        offset: sound.offset as f32 / fps,
        duration: sound.duration as f32 / fps,
        ..Default::default()
    };
    for fade in &sound.dissolves {
        let duration = fade.length as f32 / fps;
        if fade.incoming && fade.start == 0 && window.fade_in == 0. {
            window.fade_in = duration;
        } else if !fade.incoming
            && fade.start + i64::from(fade.length) == i64::from(sound.duration)
            && window.fade_out == 0.
        {
            window.fade_out = duration;
        } else {
            window.fades.push(amper_audio::CueFade {
                start: fade.start as f32 / fps,
                duration,
                incoming: fade.incoming,
            });
        }
    }
    window
}

struct Drag {
    row: usize,
    index: usize,
    anchor: i64,
    edge: i8,
    before: Sequence,
}
pub(crate) struct Sequencer {
    author: author::Author,
    timeline: Timeline,
    path: PathBuf,
    source: Option<String>,
    data: Sequence,
    shot: Shot,
    saved: Sequence,
    zoom: f32,
    pan: f32,
    cue: String,
    monitor: bool,
    selected: Option<(usize, usize)>,
    drag: Option<Drag>,
    seek: bool,
    scroll: usize,
    activation: BTreeSet<String>,
    undo: Vec<Sequence>,
    redo: Vec<Sequence>,
}
fn starter(t: &Timeline) -> Sequence {
    let fps = u32::from(t.events.data.fps);
    let camera = |start, yaw| Clip {
        start,
        length: fps * 5,
        offset: 0,
        content: Content::Camera {
            from: [0., 1., 0., 9., yaw, 0.32],
            to: [0., 1., 0., 5., yaw + 0.45, 0.22],
            span: fps * 5 - 1,
        },
    };
    let mut tracks = vec![
        vec![camera(0, 0.4), camera(fps * 4, -0.8)],
        vec![Clip {
            start: fps,
            length: fps * 3,
            offset: 0,
            content: Content::Subtitle("Opening shot".into()),
        }],
    ];
    tracks.extend(t.tracks().iter().map(|t| {
        vec![Clip {
            start: 0,
            length: fps * 9,
            offset: 0,
            content: Content::Property(t.clone()),
        }]
    }));
    Sequence {
        fps: t.events.data.fps,
        duration: fps * 9,
        tracks,
    }
}
fn title(c: &Content) -> (&str, &str) {
    match c {
        Content::Camera { .. } => ("Camera", "Shot"),
        Content::Animation { clip, .. } => ("Animation", clip),
        Content::Property(t) => ("Property", &t.target.property),
        Content::Audio(s) => ("Audio", s),
        Content::Subtitle(s) => ("Subtitle", s),
        Content::Event(s) => ("Event", s),
        Content::Signal(s) => ("Signal", s),
        Content::Activation(s, _) => ("Activation", s),
        Content::Nested(_) => ("Nested", "Nested"),
    }
}
fn uses_paths(sequence: &Sequence, paths: &BTreeSet<String>) -> bool {
    sequence
        .tracks
        .iter()
        .flatten()
        .any(|clip| match &clip.content {
            Content::Property(track) => paths.contains(&track.target.node),
            Content::Animation { entity, .. } | Content::Activation(entity, _) => {
                paths.contains(entity)
            }
            Content::Nested(child) => uses_paths(child, paths),
            _ => false,
        })
}

impl Sequencer {
    pub fn inset(&mut self) {
        self.monitor = false;
    }
    pub fn open(timeline: Timeline, path: PathBuf, shot: Shot) -> Result<Self, Error> {
        let source = if let Some(bytes) = timeline
            .sequence_draft
            .as_ref()
            .map(|d| d.pending())
            .transpose()?
            .flatten()
        {
            Some(String::from_utf8(bytes)?)
        } else if path.try_exists()? {
            Some(std::fs::read_to_string(&path)?)
        } else {
            None
        };
        let data: Sequence = match &source {
            Some(s) => serde_json::from_str(s)?,
            None => starter(&timeline),
        };
        data.validate()?;
        Ok(Self {
            author: Default::default(),
            timeline,
            path,
            source,
            saved: data.clone(),
            data,
            shot,
            zoom: 1.,
            pan: 0.,
            cue: String::new(),
            monitor: true,
            selected: None,
            drag: None,
            seek: false,
            scroll: 0,
            activation: Default::default(),
            undo: vec![],
            redo: vec![],
        })
    }
    fn save(&mut self) -> Result<(), Error> {
        self.data.validate()?;
        let next = serde_json::to_string_pretty(&self.data)? + "\n";
        if let Some(draft) = &self.timeline.sequence_draft
            && uses_paths(&self.data, &self.timeline.events.unsaved_paths)
        {
            draft.stage(
                &self.path,
                self.source.as_deref().map(str::as_bytes),
                next.as_bytes(),
            )?;
        } else if let Some(old) = &self.source {
            if let Some(draft) = &self.timeline.sequence_draft {
                draft.edit(&self.path, old.as_bytes(), next.as_bytes())?;
            } else {
                amper_edit::save_if_unchanged(&self.path, old.as_bytes(), next.as_bytes())?;
            }
        } else {
            use std::io::Write;
            let mut temp = tempfile::NamedTempFile::new_in(
                self.path.parent().ok_or("Missing sequence directory")?,
            )?;
            temp.write_all(next.as_bytes())?;
            temp.as_file().sync_all()?;
            temp.persist_noclobber(&self.path)?;
            if let Some(draft) = &self.timeline.sequence_draft {
                draft.created(next.as_bytes())?;
            }
        }
        self.shot.dirty.set(false);
        self.saved.clone_from(&self.data);
        self.source = Some(next);
        Ok(())
    }
    fn changed(&mut self) {
        let dirty = self.data != self.saved;
        self.shot.dirty.set(dirty);
        self.timeline.status = if dirty { "Unsaved edits" } else { "No changes" }.into()
    }
    fn edit_clip(&mut self, cx: &mut Context<'_>, b: Bounds) {
        let Some((r, i)) = self.selected else { return };
        let pos = |x| Vec2::new(b.x + x, b.y + 4.);
        let before = if b.width >= 600. && cx.button(pos(510.), 82., "Delete", false) {
            let before = self.data.clone();
            self.data.tracks[r].remove(i);
            if self.data.tracks[r].is_empty() {
                self.data.tracks.remove(r);
                self.scroll = self.scroll.saturating_sub(1);
            }
            self.selected = None;
            before
        } else if b.width >= 754.
            && matches!(self.data.tracks[r][i].content, Content::Camera { .. })
        {
            let first = cx.button(pos(594.), 78., "Set start", false);
            if !first && !cx.button(pos(676.), 76., "Set end", false) {
                return;
            }
            let before = self.data.clone();
            let view = self.shot.view.get();
            self.data.tracks[r][i].set_endpoint(first, view);
            before
        } else {
            return;
        };
        self.undo.push(before);
        self.redo.clear();
        self.changed();
    }
    fn draw(&mut self, c: &mut PanelCx<'_>, b: Bounds) -> Result<(), Error> {
        let mut cx = Context {
            frame: c.frame,
            cursor: c.cursor,
            pressed: c.pressed,
            held: c.held,
            wheel: c.wheel,
        };
        let pos = |x, y| Vec2::new(b.x + x, b.y + y);
        if b.width < 570. || b.height < 160. {
            cx.label(pos(8., 8.), "Widen window for Sequencer", TEXT);
            return Ok(());
        }
        for y in (6..b.height as usize).step_by(8) {
            cx.line(
                pos(6., y as f32),
                pos(b.width - 6., y as f32),
                12.,
                [0.065, 0.095, 0.14, 1.],
            )
        }
        if self.author(c, b)? {
            *self.shot.requests.borrow_mut() = Default::default();
            return Ok(());
        }
        let mut cx = Context {
            frame: c.frame,
            cursor: c.cursor,
            pressed: c.pressed,
            held: c.held,
            wheel: c.wheel,
        };
        let fps = f32::from(self.data.fps);
        let end = self.data.duration as f32;
        if c.pressed {
            *c.focused = true
        }
        let was_playing = self.timeline.playing;
        self.shot.requests.borrow_mut().keep_short = true;
        for key in c.keys.iter().filter(|k| k.pressed) {
            match key.physical {
                PhysicalKey::Code(Escape) => {
                    if let Some(d) = self.drag.take() {
                        self.data = d.before
                    }
                    self.selected = None;
                    self.seek = false;
                }
                PhysicalKey::Code(code @ (ArrowLeft | ArrowRight | Home | End)) => {
                    self.shot.requests.borrow_mut().cancel_short();
                    self.timeline.playing = false;
                    self.timeline.frame = match code {
                        Home => 0.,
                        End => end,
                        ArrowLeft => (self.timeline.frame.floor() - 1.).max(0.),
                        _ => (self.timeline.frame.floor() + 1.).min(end),
                    };
                    self.pan = self
                        .pan
                        .clamp(self.timeline.frame - end / self.zoom, self.timeline.frame);
                }
                PhysicalKey::Code(Space) if !key.repeat => {
                    if self.timeline.frame >= end {
                        self.timeline.frame = 0.
                    }
                    self.timeline.playing = !self.timeline.playing;
                    self.shot.requests.borrow_mut().cancel_short();
                }
                _ => {}
            }
        }

        if cx.button(
            pos(8., 4.),
            60.,
            if self.timeline.playing {
                "Pause"
            } else {
                "Play"
            },
            self.timeline.playing,
        ) {
            if self.timeline.frame >= end {
                self.timeline.frame = 0.
            }
            self.timeline.playing = !self.timeline.playing;
            self.shot.requests.borrow_mut().cancel_short();
        }
        if cx.button(pos(76., 4.), 58., "Skip", false) {
            self.shot.requests.borrow_mut().cancel_short();
            self.timeline.frame = end;
            self.timeline.playing = false
        }
        if cx.button(pos(144., 4.), 82., "Camera", self.monitor) {
            self.monitor = !self.monitor
        }
        if cx.button(pos(236., 4.), 55., "Undo", !self.undo.is_empty())
            && let Some(prev) = self.undo.pop()
        {
            self.selected = None;
            self.redo.push(std::mem::replace(&mut self.data, prev));
            self.changed()
        }
        if cx.button(pos(299., 4.), 55., "Redo", !self.redo.is_empty())
            && let Some(next) = self.redo.pop()
        {
            self.selected = None;
            self.undo.push(std::mem::replace(&mut self.data, next));
            self.changed()
        }
        if cx.button(pos(362., 4.), 58., "Save", false) {
            self.save()?;
            self.timeline.status = "Saved".into()
        }
        self.edit_clip(&mut cx, b);
        if self.timeline.playing {
            let prev = self.timeline.frame as u32;
            self.timeline.frame += self.timeline.dt.get() * fps;
            let mut player = amper_anim::sequence::Player::default();
            if prev != 0 || self.timeline.frame - self.timeline.dt.get() * fps > 0. {
                player.seek(prev)
            }
            player.play();
            let crossed = player.advance(
                &self.data,
                (self.timeline.frame as u32).saturating_sub(prev),
            );
            // Seek excludes the cursor tick from event dispatch. When Play starts
            // there, also catch excerpts that end before the first sampled pose.
            let resumed = if !was_playing && prev > 0 {
                self.data.sounds_at(prev)
            } else {
                Vec::new()
            };
            for sound in resumed.iter().chain(&crossed.sounds) {
                let clip = sound.clip;
                if let Content::Audio(name) = &clip.content
                    && sound.tick + sound.duration <= player.tick()
                {
                    self.shot.requests.borrow_mut().starts.push((
                        audio_instance(name, sound.tick, sound.offset),
                        cue_window(sound, fps),
                    ));
                }
            }
            if !crossed.cues.is_empty() || !crossed.sounds.is_empty() {
                self.cue = crossed
                    .cues
                    .iter()
                    .map(|(at, c)| format!("{} {} @ {at}", title(c).0, title(c).1))
                    .chain(
                        crossed
                            .sounds
                            .iter()
                            .map(|s| format!("Audio {} @ {}", title(&s.clip.content).1, s.tick)),
                    )
                    .collect::<Vec<_>>()
                    .join("  ");
            }

            if self.timeline.frame >= end {
                self.timeline.frame = end;
                self.timeline.playing = false
            }
        }
        let left_edge = b.x + 116.;
        let right_edge = b.x + b.width - 24.;
        let width = right_edge - left_edge;
        let ruler = cx
            .cursor
            .is_some_and(|p| p.y >= b.y + 40. && p.y <= b.y + 69.);
        if ruler && cx.wheel != 0. && self.drag.is_none() {
            let anchor = ((cx.cursor.map_or(left_edge, |p| p.x) - left_edge) / width).clamp(0., 1.);
            let t = self.pan + anchor * end / self.zoom;
            self.zoom = (self.zoom * 1.5f32.powf(cx.wheel.signum())).clamp(1., (end / 8.).max(1.));
            self.pan = t - anchor * end / self.zoom;
        }
        let span = end / self.zoom;
        if self.timeline.playing && !(self.pan..=self.pan + span).contains(&self.timeline.frame) {
            self.pan = self.timeline.frame;
        }
        self.pan = self.pan.clamp(0., end - span);
        let pan = self.pan;
        let scale = width / span;
        let x = |t: f32| left_edge + scale * (t - pan);

        let tick = |q: Vec2| ((q.x - x(0.)) / scale).round() as i64;
        let bottom = b.y + b.height - 38.;
        let count = ((b.height - 110.) / 36.) as usize;
        if cx.wheel != 0. && !ruler {
            self.scroll = self
                .scroll
                .saturating_add_signed(-cx.wheel.signum() as isize)
                .min(self.data.tracks.len().saturating_sub(count))
        }

        let divisions = (width / 80.).floor().max(1.);
        let raw = span / divisions;
        let frames = raw < fps;
        let step = if frames {
            raw.ceil().max(1.)
        } else {
            (raw / fps).ceil() * fps
        };
        let first = (pan / step).ceil() * step;
        for i in 0..=divisions as usize {
            let t = first + step * i as f32;
            if t > pan + span {
                break;
            }
            let at = Vec2::new(x(t), b.y + 68.);
            cx.line(at, Vec2::new(at.x, bottom), 1., LINE);
            if at.x < right_edge - 45. {
                cx.label(
                    at - Vec2::Y * 22.,
                    if frames {
                        format!("{t:.0} f")
                    } else {
                        format!("{:.0} s", t / fps)
                    },
                    MUTED,
                )
            }
        }
        if let Some(p) = cx.cursor {
            if cx.pressed {
                self.seek = p.y >= b.y + 40. && p.y < b.y + 70. && p.x >= left_edge
            }
            if self.seek {
                self.shot.requests.borrow_mut().cancel_short();
                self.timeline.playing = false;
                self.cue.clear();
                self.timeline.frame = (tick(p) as f32).clamp(0., end)
            }
            if let Some(d) = &self.drag {
                let orig = &d.before.tracks[d.row][d.index];
                let clip = &mut self.data.tracks[d.row][d.index];
                let delta = tick(p) - d.anchor;
                let start = i64::from(orig.start);
                let stop = i64::from(orig.end());
                let limit = i64::from(self.data.duration);
                match d.edge {
                    -1 => {
                        let shift = delta.clamp(
                            -start.min(i64::from(orig.offset)),
                            i64::from(orig.length) - 1,
                        );
                        clip.start = (start + shift) as u32;
                        clip.offset = (i64::from(orig.offset) + shift) as u32;
                        clip.length = orig.end() - clip.start
                    }
                    1 => clip.length = (stop + delta).clamp(start + 1, limit) as u32 - orig.start,
                    _ => {
                        clip.start = (start + delta).clamp(0, limit - i64::from(orig.length)) as u32
                    }
                }
            }
        }
        if !cx.held && !cx.pressed {
            self.seek = false;
            if let Some(d) = self.drag.take()
                && (self.data.tracks[d.row][d.index].start != d.before.tracks[d.row][d.index].start
                    || self.data.tracks[d.row][d.index].length
                        != d.before.tracks[d.row][d.index].length)
            {
                let moved = self.data.tracks[d.row][d.index].start;
                self.data.tracks[d.row].sort_by_key(|c| c.start);
                if let Err(e) = self.data.validate() {
                    self.data = d.before;
                    return Err(e.into());
                }
                self.selected = self.data.tracks[d.row]
                    .iter()
                    .position(|c| c.start == moved)
                    .map(|i| (d.row, i));
                self.selected = self.data.tracks[d.row]
                    .iter()
                    .position(|c| c.start == moved)
                    .map(|i| (d.row, i));
                self.undo.push(d.before);
                self.redo.clear();
                self.changed()
            }
        }
        for (r, row) in self
            .data
            .tracks
            .iter()
            .enumerate()
            .skip(self.scroll)
            .take(count)
        {
            let y = b.y + 86. + 36. * (r - self.scroll) as f32;
            let point = |x| Vec2::new(x, y);
            if let Some(clip) = row.first() {
                cx.label(
                    point(b.x + 10.) - Vec2::Y * 10.,
                    title(&clip.content).0,
                    TEXT,
                )
            }
            for (i, clip) in row.iter().enumerate() {
                let start = x(clip.start as f32);
                let stop = x(clip.end() as f32);
                let l = start.max(left_edge);
                let h = stop.min(right_edge);
                if h <= l {
                    continue;
                }

                let color = if self.selected == Some((r, i)) {
                    [0.55, 0.35, 0.12, 1.]
                } else if r % 2 == 0 {
                    [0.14, 0.38, 0.57, 1.]
                } else {
                    [0.18, 0.42, 0.4, 1.]
                };
                cx.line(point(l), point(h), 28., color);
                for a in [l, h] {
                    cx.line(
                        point(a) - Vec2::Y * 13.,
                        point(a) + Vec2::Y * 13.,
                        2.,
                        ACTIVE,
                    )
                }
                if i > 0 && row[i - 1].end() > clip.start {
                    let right = point(x(row[i - 1].end() as f32).clamp(l, h));
                    let dy = Vec2::Y * 13.;
                    cx.line(point(l) - dy, right + dy, 1.5, GOLD);
                    cx.line(point(l) + dy, right - dy, 1.5, GOLD)
                }
                let left = if i > 0 {
                    l.max(x(row[i - 1].end() as f32))
                } else {
                    l
                };
                if h - left > 32. {
                    cx.frame.fitted_values.push((
                        point(left) + Vec2::new(8., -10.),
                        title(&clip.content).1.into(),
                        TEXT,
                        h - left - 12.,
                    ))
                }
                if let Some(p) = cx.cursor.filter(|p| {
                    cx.pressed && (p.y - y).abs() < 15. && p.x >= l - 3. && p.x <= h + 3.
                }) {
                    let zone = ((stop - start) * 0.25).min(7.);
                    let edge = if stop - start < 10. {
                        0
                    } else if (p.x - start).abs() < zone {
                        -1
                    } else if (p.x - stop).abs() < zone {
                        1
                    } else {
                        0
                    };
                    if self.drag.as_ref().is_some_and(|d| d.edge != 0 || edge == 0) {
                        continue;
                    }
                    self.selected = Some((r, i));
                    self.drag = Some(Drag {
                        row: r,
                        index: i,
                        anchor: tick(p),
                        edge,
                        before: self.data.clone(),
                    });
                    self.shot.requests.borrow_mut().cancel_short();
                    self.timeline.playing = false
                }
            }
        }
        let px = x(self.timeline.frame);
        if (left_edge..=right_edge).contains(&px) {
            cx.line(Vec2::new(px, b.y + 40.), Vec2::new(px, bottom), 2., GOLD);
        }
        if self.zoom > 1. {
            let y = bottom + 3.;
            cx.line(Vec2::new(left_edge, y), Vec2::new(right_edge, y), 5., LINE);
            cx.line(
                Vec2::new(left_edge + pan / end * width, y),
                Vec2::new(left_edge + (pan + span) / end * width, y),
                6.,
                ACTIVE,
            );
            if cx.held
                && let Some(p) = cx.cursor
                && (p.y - y).abs() < 8.
                && self.drag.is_none()
            {
                self.pan = ((p.x - left_edge) / width * end - span * 0.5).clamp(0., end - span);
            }
        }

        cx.label(
            pos(430., 11.),
            if frames {
                format!("{:.0} f", self.timeline.frame.floor())
            } else {
                format!("{:.2} s", self.timeline.frame / fps)
            },
            GOLD,
        );
        let source = if let Some(d) = &self.drag
            && self.data.validate().is_err()
        {
            self.timeline.status = "Invalid overlap".into();
            &d.before
        } else {
            &self.data
        };
        let f = source.sample((self.timeline.frame as u32).min(source.duration - 1));
        let mut requests = self.shot.requests.borrow_mut();
        requests.animations.clear();
        requests.sounds.clear();
        for m in &f.media {
            if let Content::Animation { entity, clip } = m.content {
                requests
                    .animations
                    .entry(entity.clone())
                    .or_default()
                    .push((clip.clone(), m.tick as f32 / fps, m.weight));
            }
        }
        // A sampled weight can stay at zero for the whole excerpt during a hitch.
        // Give the mixer the remaining trim and original slopes on admission.
        if self.timeline.playing {
            for sound in source.sounds_at(self.timeline.frame as u32) {
                if let Content::Audio(name) = &sound.clip.content {
                    let key = audio_instance(name, sound.tick, sound.offset);
                    requests.sounds.insert(key, cue_window(&sound, fps));
                }
            }
        }
        drop(requests);
        self.shot
            .output
            .set(f.camera.map(|pose| (pose, self.monitor)));
        cx.frame.fitted_values.push((
            pos(
                if self.selected.is_some() { 328. } else { 10. },
                b.height - 29.,
            ),
            format!(
                "{}    {}   {}   {}   /   F9 close",
                self.cue,
                self.timeline.status,
                f.subtitles.join("  "),
                if self.selected.is_some() {
                    "Drag edges to trim. Edit changes the clip."
                } else {
                    "+ Track adds a clip. Select it to edit. Wheel on ruler to zoom."
                }
            ),
            GOLD,
            b.width - if self.selected.is_some() { 340. } else { 20. },
        ));
        if self.monitor && !f.subtitles.is_empty() && b.y > 90. {
            let text = f.subtitles.join("   ");
            let w = (text.chars().count() as f32 * 11. + 24.).min(b.width - 40.);
            let p = pos((b.width - w) * 0.5, -62.);
            cx.frame.panels.push(Rect::new(p, Vec2::new(w, 33.)));
            cx.frame
                .fitted_values
                .push((p + Vec2::new(9., 6.), text, TEXT, w - 18.));
        }
        let mut changes = std::collections::BTreeMap::new();
        let current: BTreeSet<_> = f.properties.keys().map(|k| (*k).clone()).collect();
        for target in current.union(&self.timeline.applied) {
            let e = changes
                .entry(target.node.clone())
                .or_insert_with(|| self.timeline.base.get(&target.node).cloned());
            if let Some(values) = f.properties.get(target)
                && e.as_mut().and_then(|e| apply(e, target, values)).is_none()
            {
                self.timeline.status = format!("Cannot bind {} / {}", target.node, target.property)
            }
        }
        let active: BTreeSet<String> = f.active.keys().map(|s| s.to_string()).collect();
        for id in active.union(&self.activation) {
            let entity = changes
                .entry(id.clone())
                .or_insert_with(|| self.timeline.base.get(id).cloned());
            if let Some(on) = f.active.get(id.as_str()) {
                if let Some(e) = entity.as_mut() {
                    e.hidden = !*on
                } else {
                    self.timeline.status = format!("Unknown node {id}")
                }
            }
        }
        changes.retain(|_, value| value.is_some());
        amper_edit::History::default().batch(c.scene, changes, false)?;
        self.activation = active;
        self.timeline.applied = current;
        Ok(())
    }
}
impl EditorPanel<PanelCx<'_>> for Sequencer {
    fn unsaved(&self) -> bool {
        self.shot.dirty.get()
    }
    fn save_resource(
        &mut self,
        _: &mut dyn SceneAdapter,
        _: &mut amper_edit::History,
    ) -> std::io::Result<()> {
        self.save()
            .map_err(|e| std::io::Error::other(e.to_string()))
    }
    fn dock(&self) -> Dock {
        Dock::Bottom
    }
    fn extent(&self) -> f32 {
        266.
    }
    fn show(&mut self, c: &mut PanelCx<'_>, b: Bounds) {
        if let Err(e) = self.draw(c, b) {
            self.timeline.status = e.to_string()
        }
    }
}

#[test]
fn sequencer_drag_trim_preview_and_undo() -> Result<(), Error> {
    let events = Events::open(None, r#"{"version":2,"fps":30,"clips":{}}"#.into())?;
    let t = Timeline::new(events, Default::default());
    let mut scene = t.preview();
    let mut panel = Sequencer::open(t, PathBuf::new(), Default::default())?;
    let mut editor = Editor::default();
    let mut drag = |s: &mut Sequencer, x: f32, to: f32, y: f32| -> Result<(), Error> {
        for (p, pressed, held) in [(x, true, true), (to, false, true), (to, false, false)] {
            s.draw(
                &mut PanelCx {
                    resource_bounds: None,
                    scene: &mut scene,
                    editor: &mut editor,
                    frame: &mut DevOverlay::default(),
                    cursor: Some(Vec2::new(p, y)),
                    pressed,
                    held,
                    released: !held,
                    focused: &mut true,
                    keys: &[],
                    wheel: 0.,
                },
                Bounds {
                    width: 950.,
                    height: 266.,
                    ..Default::default()
                },
            )?;
        }
        Ok(())
    };
    // Outgoing edge sits inside the second shot. Keep the earlier handle.
    drag(&mut panel, 566., 536., 86.)?;
    assert_eq!(panel.data.tracks[0][0].length, 140);
    assert_eq!(panel.data.tracks[0][1].start, 120);
    drag(&mut panel, 244., 244., 14.)?;
    panel.data.tracks.push(vec![Clip {
        start: 30,
        length: 1,
        offset: 0,
        content: Content::Event("fire".into()),
    }]);
    drag(&mut panel, 207., 237., 158.)?;
    assert_eq!(panel.data.tracks[2][0].start, 40);
    assert_eq!(panel.data.tracks[2][0].length, 1);
    drag(&mut panel, 206., 296., 122.)?;
    assert_eq!(panel.data.tracks[1][0].offset, 30);
    assert_eq!(panel.data.tracks[1][0].length, 60);
    drag(&mut panel, 360., 450., 122.)?;
    assert_eq!(panel.data.tracks[1][0].start, 90);
    drag(&mut panel, 244., 244., 14.)?;
    assert_eq!(panel.data.tracks[1][0].start, 60);
    drag(&mut panel, 116., 521., 51.)?;
    assert_eq!(panel.timeline.frame, 135.);
    assert_eq!(
        panel.shot.output.get().map(|s| s.0),
        panel.data.sample(135).camera
    );
    Ok(())
}

#[test]
fn hitch_trimmed_audio() -> Result<(), Error> {
    let windows = hitch_windows(Hitch::Trim)?;
    assert_eq!(windows.len(), 1);
    assert_eq!(windows[0].offset, 4. / 120.);
    assert_eq!(windows[0].duration, 3. / 120.);
    Ok(())
}

#[test]
fn hitch_dissolve_audio() -> Result<(), Error> {
    let windows = hitch_windows(Hitch::Dissolve)?;
    assert_eq!(windows.len(), 1);
    assert_eq!(windows[0].fade_in, 8. / 120.);
    assert_eq!(windows[0].gain_at(1. / 120.), 0.125);
    Ok(())
}

#[test]
fn hitch_multiplies_partial_nested_dissolves() -> Result<(), Error> {
    let windows = hitch_windows(Hitch::Nested)?;
    assert_eq!(windows.len(), 1);
    for tick in [0., 0.5, 1., 1.5] {
        let expected = (4. + tick) / 8. * (4. - tick) / 6.;
        assert!((windows[0].gain_at(tick / 120.) - expected).abs() < 1e-6);
    }
    Ok(())
}

#[test]
fn hitch_after_seek_and_play_resumes_visible_excerpt() -> Result<(), Error> {
    for tick in [10, 11] {
        let windows = hitch_windows(Hitch::Resume(tick))?;
        assert_eq!(windows.len(), 1);
        assert_eq!(windows[0].offset, (tick - 6) as f32 / 120.);
        assert_eq!(windows[0].duration, (13 - tick) as f32 / 120.);
    }
    Ok(())
}

#[cfg(test)]
#[derive(Clone, Copy)]
enum Hitch {
    Plain,
    Resume(u32),
    Trim,
    Dissolve,
    Nested,
}

#[cfg(test)]
fn hitch_windows(case: Hitch) -> Result<Vec<amper_audio::CueWindow>, Error> {
    Ok(run_hitch(case, &[])?.0)
}

#[test]
fn hitch_renders_same_excerpt_across_presentations() -> Result<(), Error> {
    // A tick spans 400 stereo frames at 48 kHz. Align on voice admission,
    // since a completely crossed sound starts after the hitch.
    let (_, plain) = run_hitch(Hitch::Plain, &[4])?;
    for case in [Hitch::Dissolve, Hitch::Plain] {
        let (_, crossed) = run_hitch(case, &[4])?;
        assert_eq!(crossed.len(), 1600);
        if matches!(case, Hitch::Dissolve) {
            for (i, sample) in crossed[..800].iter().enumerate() {
                let expected = plain[i] * i as f32 / 3200.;
                assert!((sample - expected).abs() < 1e-5);
            }
        }
        assert!(crossed[..800].iter().any(|v| v.abs() > 0.001));
        assert!(crossed[800..].iter().all(|v| *v == 0.));
        for schedule in [&[1, 3][..], &[1, 1, 1, 1]] {
            let (_, samples) = run_hitch(case, schedule)?;
            assert_eq!(samples.len(), crossed.len());
            for (i, (got, want)) in samples.iter().zip(&crossed).enumerate() {
                assert!(
                    (got - want).abs() < 1e-5,
                    "{schedule:?} sample {i}: {got} vs {want}"
                );
            }
        }
    }
    Ok(())
}

#[cfg(test)]
fn run_hitch(
    case: Hitch,
    schedule: &[u32],
) -> Result<(Vec<amper_audio::CueWindow>, Vec<f32>), Error> {
    let events = Events::open(None, r#"{"version":2,"fps":120,"clips":{}}"#.into())?;
    let t = Timeline::new(events, Default::default());
    let mut scene = t.preview();
    let mut panel = Sequencer::open(t, PathBuf::new(), Default::default())?;
    let shot = |start, tracks| Clip {
        start,
        length: 10,
        offset: 0,
        content: Content::Nested(Sequence {
            fps: 120,
            duration: 10,
            tracks,
        }),
    };
    let sound = Clip {
        start: 0,
        length: if matches!(case, Hitch::Trim | Hitch::Resume(_)) {
            10
        } else {
            2
        },
        offset: 0,
        content: Content::Audio("bank.json#music".into()),
    };

    let row = if matches!(case, Hitch::Nested) {
        // At parent tick 14 the outer fade is four ticks in and the inner
        // outgoing fade is two ticks in.
        let mut outgoing = shot(0, vec![vec![Clip { start: 4, ..sound }]]);
        outgoing.length = 8;
        let mut next = shot(2, vec![]);
        next.length = 8;
        vec![outgoing, next]
    } else {
        vec![sound]
    };
    let mut incoming = shot(10, vec![row]);
    let row = if matches!(case, Hitch::Trim | Hitch::Resume(_)) {
        incoming.offset = 4;
        incoming.length = 3;
        vec![incoming]
    } else {
        vec![
            shot(if matches!(case, Hitch::Plain) { 0 } else { 8 }, vec![]),
            incoming,
        ]
    };
    panel.data = Sequence {
        fps: 120,
        duration: 20,
        tracks: vec![row],
    };
    panel.data.validate()?;
    panel.timeline.frame = 9.;
    panel.timeline.playing = true;
    let step = match case {
        Hitch::Resume(tick) => (14 - tick) as f32,
        Hitch::Trim => 5.,
        Hitch::Dissolve | Hitch::Plain => 4.,
        Hitch::Nested => 8.,
    };
    panel.timeline.dt.set(step / 120.);
    let mut editor = Editor::default();
    let mut draw = |panel: &mut Sequencer, cursor: Option<Vec2>| {
        panel.draw(
            &mut PanelCx {
                resource_bounds: None,
                scene: &mut scene,
                editor: &mut editor,
                frame: &mut DevOverlay::default(),
                cursor,
                pressed: cursor.is_some(),
                held: cursor.is_some(),
                released: false,
                focused: &mut true,
                keys: &[],
                wheel: 0.,
            },
            Bounds {
                width: 950.,
                height: 266.,
                ..Default::default()
            },
        )
    };

    if !schedule.is_empty() {
        let root = test_bank()?;
        let mut playback = crate::editor::viewport::cinematic::Playback::default();
        let mut audio = amper_audio::Audio::offline(4)?;
        let mut samples = Vec::new();
        for (i, step) in schedule.iter().enumerate() {
            panel.timeline.dt.set(*step as f32 / 120.);
            draw(&mut panel, None)?;
            playback.present_audio(
                &mut audio,
                &mut panel.shot.requests.borrow_mut(),
                root.path(),
            )?;
            audio.update(
                amper_client_core::FrameTime {
                    now: f64::from(panel.timeline.frame) / 120.,
                    ..Default::default()
                },
                glam::Vec3::ZERO,
                &[],
            );
            let ticks = schedule
                .get(i + 1)
                .copied()
                .unwrap_or(4 - samples.len() as u32 / 400);
            let mut out = vec![[0.; 2]; ticks as usize * 400];
            if !out.is_empty() {
                assert!(audio.render_offline(&mut out));
                samples.extend(out.iter().map(|frame| frame[0]));
            }
        }
        return Ok((vec![], samples));
    }
    if let Hitch::Resume(tick) = case {
        panel.timeline.playing = false;
        draw(&mut panel, Some(Vec2::new(116. + 40.5 * tick as f32, 55.)))?;
        assert_eq!(panel.timeline.frame, tick as f32);
        draw(&mut panel, Some(Vec2::new(30., 14.)))?;
        assert_eq!(panel.timeline.frame as u32, 14);
    } else {
        draw(&mut panel, None)?;
    }
    let mut requests = panel.shot.requests.borrow_mut();
    let windows = requests
        .starts
        .iter()
        .map(|(_, window)| window.clone())
        .collect();
    let root = test_bank()?;
    let mut playback = crate::editor::viewport::cinematic::Playback::default();
    let mut audio = amper_audio::Audio::null(4, 8);
    playback.present_audio(&mut audio, &mut requests, root.path())?;
    assert_eq!(
        audio
            .drain_calls()
            .filter(|call| matches!(call, amper_audio::AudioCall::Play(_, _, _, Some(_))))
            .count(),
        1
    );
    Ok((windows, vec![]))
}

#[test]
fn nested_audio_crossfade_keeps_one_voice() -> Result<(), Error> {
    check_voice(false, None)
}

#[test]
fn hitch_at_end_allows_crossed_voice_to_finish() -> Result<(), Error> {
    check_voice(true, None)
}

#[test]
fn hitch_drag_cancels_pending_audio() -> Result<(), Error> {
    check_voice(true, Some(Vec2::new(300., 86.)))
}

#[test]
fn hitch_seek_cancels_pending_audio() -> Result<(), Error> {
    check_voice(true, Some(Vec2::new(300., 55.)))
}

#[cfg(test)]
fn test_bank() -> Result<tempfile::TempDir, Error> {
    let root = tempfile::tempdir()?;
    std::fs::write(
        root.path().join("bank.json"),
        br#"{"sounds":{"music":{"files":["tone.ogg"],"bus":"ui"}}}"#,
    )?;
    std::fs::write(
        root.path().join("tone.ogg"),
        include_bytes!("../../../../../amper_audio/tests/fixtures/tone.ogg"),
    )?;
    Ok(root)
}

#[cfg(test)]
fn check_voice(cross_end: bool, interrupt: Option<Vec2>) -> Result<(), Error> {
    let events = Events::open(None, r#"{"version":2,"fps":120,"clips":{}}"#.into())?;
    let t = Timeline::new(events, Default::default());
    let mut scene = t.preview();
    let mut panel = Sequencer::open(t, PathBuf::new(), Default::default())?;
    let shot = |start, tracks| Clip {
        start,
        length: 10,
        offset: 0,
        content: Content::Nested(Sequence {
            fps: 120,
            duration: 10,
            tracks,
        }),
    };
    let sound = Clip {
        start: 0,
        length: 10,
        offset: 0,
        content: Content::Audio("bank.json#music".into()),
    };
    panel.data = Sequence {
        fps: 120,
        duration: 16,
        tracks: vec![vec![shot(0, vec![]), shot(6, vec![vec![sound]])]],
    };
    if cross_end {
        let incoming = &mut panel.data.tracks[0][1];
        incoming.start = 14;
        incoming.offset = 4;
        incoming.length = 6;
        panel.data.duration = 20;
    }
    panel.data.validate()?;
    panel.timeline.frame = if cross_end { 13. } else { 5. };
    panel.timeline.playing = true;
    panel
        .timeline
        .dt
        .set(if cross_end { 7. / 120. } else { 1. / 120. });
    let mut editor = Editor::default();
    let root = test_bank()?;
    let mut playback = crate::editor::viewport::cinematic::Playback::default();
    let mut audio = amper_audio::Audio::null(4, 8);
    let mut voices = Vec::new();
    for i in 0..=4 {
        panel.draw(
            &mut PanelCx {
                resource_bounds: None,
                scene: &mut scene,
                editor: &mut editor,
                frame: &mut DevOverlay::default(),
                cursor: interrupt,
                pressed: interrupt.is_some(),
                held: interrupt.is_some(),
                released: false,
                focused: &mut true,
                keys: &[],
                wheel: 0.,
            },
            Bounds {
                width: 950.,
                height: 266.,
                ..Default::default()
            },
        )?;
        playback.present_audio(
            &mut audio,
            &mut panel.shot.requests.borrow_mut(),
            root.path(),
        )?;
        audio.update(
            amper_client_core::FrameTime {
                now: f64::from(i) / 120.,
                ..Default::default()
            },
            glam::Vec3::ZERO,
            &[],
        );
        if interrupt.is_some() {
            assert!(
                !audio
                    .drain_calls()
                    .any(|call| matches!(call, amper_audio::AudioCall::Play(..)))
            );
            return Ok(());
        }
        voices.extend(audio.drain_calls().filter_map(|call| match call {
            amper_audio::AudioCall::Play(_, _, _, handle) => handle,
            amper_audio::AudioCall::Stop(..) => panic!("premature stop at presentation {i}"),
            _ => None,
        }));
        assert_eq!(voices.len(), 1);
        assert_eq!(audio.active_voices(amper_audio::Bus::Ui), 1);
        // Source gain stays constant. The mixer applies the dissolve per sample.
        assert_eq!(audio.voice_mix(voices[0]).unwrap().gain, 1.);
    }
    Ok(())
}

#[test]
fn saved_sequence_follows_rename_and_history() -> Result<(), Error> {
    let dir = tempfile::tempdir()?;
    let path = dir.path().join("stage.json");
    let file = path.with_extension("sequence.json");
    let mut e = amper_edit::Entity::default();
    e.components
        .insert("Appearance".into(), crate::editor::appearance());
    let scene = JsonScene::new(path.clone(), [("a".into(), e.clone())].into());
    scene.save()?;
    let mut scene = JsonScene::load_checked(&path)?;
    let mut t = Timeline::open(&scene)?;
    t.insert(
        amper_assets::tracks::Target {
            node: "a".into(),
            component: Some("Appearance".into()),
            property: "visible".into(),
        },
        &e,
    )?;
    let open =
        |s: &JsonScene| Sequencer::open(Timeline::open(s)?, file.clone(), Default::default());
    let mut panel = open(&scene)?;
    let mut nested = panel.data.clone();
    for content in [
        Content::Activation("a".into(), true),
        Content::Animation {
            entity: "a".into(),
            clip: "a".into(),
        },
    ] {
        nested.tracks.push(vec![Clip {
            start: 0,
            length: 2,
            offset: 0,
            content,
        }]);
    }
    panel.data.tracks.push(vec![Clip {
        start: 0,
        length: 2,
        offset: 0,
        content: Content::Nested(nested),
    }]);
    panel.save()?;
    let original = panel.data;
    let saved = std::fs::read(&file)?;
    let anim = path.with_extension("anim.json");
    let keys = std::fs::read(&anim)?;
    let mut h = amper_edit::History::default();
    amper_edit::tree::rename(&mut scene, &mut h, "a", "lead")?;
    let draft = open(&scene)?.data;
    assert_ne!(draft, original);
    assert_eq!(std::fs::read(&file)?, saved);
    std::fs::write(&file, b"external")?;
    assert!(scene.save().is_err());
    assert_eq!(std::fs::read(&anim)?, keys);
    std::fs::write(&file, saved)?;
    scene.save()?;
    let updated = open(&JsonScene::load_checked(&path)?)?.data;
    assert_eq!(updated, draft);
    let property = |seq: &Sequence| match &seq.tracks[2][0].content {
        Content::Property(track) => assert_eq!(track.target.node, "lead"),
        _ => panic!("Expected property track"),
    };
    property(&updated);
    let Content::Nested(child) = &updated.tracks[3][0].content else {
        panic!("Expected child sequence")
    };
    property(child);
    assert_eq!(
        child.tracks[3][0].content,
        Content::Activation("lead".into(), true)
    );
    assert_eq!(
        child.tracks[4][0].content,
        Content::Animation {
            entity: "lead".into(),
            clip: "a".into()
        }
    );
    h.undo(&mut scene)?;
    scene.save()?;
    assert_eq!(open(&scene)?.data, original);
    h.redo(&mut scene)?;
    scene.save()?;
    assert_eq!(open(&scene)?.data, updated);
    Ok(())
}

#[test]
fn discard_rename_does_not_leave_new_sequence_in_draft_namespace() -> Result<(), Error> {
    check_discard(false)
}
#[test]
fn discard_reused_destination_does_not_target_previous_owner() -> Result<(), Error> {
    check_discard(true)
}
#[cfg(test)]
fn check_discard(reuse: bool) -> Result<(), Error> {
    let dir = tempfile::tempdir()?;
    let path = dir.path().join("stage.json");
    let file = path.with_extension("sequence.json");
    let mut e = amper_edit::Entity::default();
    e.components
        .insert("Appearance".into(), crate::editor::appearance());
    let mut doc = amper_edit::Document::from([("a".into(), e.clone())]);
    if reuse {
        doc.insert("lead".into(), e.clone());
    }
    JsonScene::new(path.clone(), doc).save()?;
    let mut scene = JsonScene::load_checked(&path)?;
    Timeline::open(&scene)?.insert(
        Target {
            node: "a".into(),
            component: Some("Appearance".into()),
            property: "visible".into(),
        },
        &e,
    )?;
    let open =
        |s: &JsonScene| Sequencer::open(Timeline::open(s)?, file.clone(), Default::default());
    let mut h = amper_edit::History::default();
    if reuse {
        amper_edit::tree::rename(&mut scene, &mut h, "lead", "spare")?;
    }
    amper_edit::tree::rename(&mut scene, &mut h, "a", "lead")?;
    let mut panel = open(&scene)?;
    panel.save()?;
    let saved = panel.data;
    assert_eq!(open(&scene)?.data, saved);
    drop(scene);
    let mut scene = JsonScene::load_checked(&path)?;
    assert!(!file.exists());
    assert_ne!(open(&scene)?.data, saved);
    if reuse {
        amper_edit::tree::rename(&mut scene, &mut h, "lead", "spare")?;
    }
    amper_edit::tree::rename(&mut scene, &mut h, "a", "lead")?;
    open(&scene)?.save()?;
    scene.save()?;
    assert!(file.exists());
    assert_eq!(open(&JsonScene::load_checked(&path)?)?.data, saved);
    Ok(())
}

#[test]
fn saved_subtitle_survives_undo_of_unrelated_creation_and_close() -> Result<(), Error> {
    let dir = tempfile::tempdir()?;
    let path = dir.path().join("scene.json");
    let file = path.with_extension("sequence.json");
    let scene = JsonScene::new(path.clone(), Default::default());
    scene.save()?;
    let manifest = dir.path().join("project.json");
    std::fs::write(&manifest, r#"{"scene_roots":["."]}"#)?;
    let project = EditorProject::load(&manifest)?;
    let mut host = Headless::new(HeadlessConfig::default(), |cx| {
        Desktop::new(
            cx,
            project,
            Box::new(JsonScene::load_checked(&path)?),
            vec![],
        )
    })?;
    let open = |s: &dyn SceneAdapter| {
        Sequencer::open(Timeline::open(s)?, file.clone(), Default::default())
    };
    let d = host.game();
    open(d.scene.as_ref())?.save()?;
    d.editor
        .history
        .set(d.scene.as_mut(), "extra", Some(Default::default()))?;
    let mut panel = open(d.scene.as_ref())?;
    panel.data.tracks[1][0].content = Content::Subtitle("Revised".into());
    panel.save()?;
    drop(panel);
    d.editor.step_history(d.scene.as_mut(), false)?;
    if !d.allow_close() {
        d.finish_close(true)?;
    }
    drop(host);
    let reopened = open(&JsonScene::load_checked(path)?)?;
    assert_eq!(
        reopened.data.tracks[1][0].content,
        Content::Subtitle("Revised".into())
    );
    Ok(())
}
