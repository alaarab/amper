use super::*;
const TYPES: [&str; 11] = [
    "Camera",
    "Subtitle",
    "Animation",
    "Audio",
    "Activation",
    "Event",
    "Signal",
    "Property",
    "Nested",
    "Duration",
    "FPS",
];
#[derive(Default)]
pub(super) struct Author {
    kind: usize,
    text: String,
    open: bool,
    replace: bool,
}
impl Sequencer {
    fn commit_change(&mut self, before: Sequence) -> Result<(), Error> {
        if let Err(e) = self.data.validate() {
            self.data = before;
            return Err(e.into());
        }
        self.undo.push(before);
        self.redo.clear();
        self.changed();
        self.selected = None;
        Ok(())
    }
    fn insert_clip(&mut self) -> Result<(), Error> {
        let a = &self.author;
        let source = a.text.trim();
        let before = self.data.clone();
        let tick = (self.timeline.frame as u32).min(self.data.duration - 1);
        let mut length = (u32::from(self.data.fps) * 2).min(self.data.duration - tick);
        let content = match TYPES[a.kind] {
            "Duration" => {
                self.data.duration = source.parse()?;
                return self.commit_change(before);
            }
            "FPS" => {
                self.data.fps = source.parse()?;
                return self.commit_change(before);
            }
            "Camera" => {
                let view = self.shot.view.get();
                Content::Camera {
                    from: view,
                    to: view,
                    span: length.saturating_sub(1).max(1),
                }
            }
            _ if source.is_empty() => return Err("Enter a value".into()),
            "Audio" => Content::Audio(source.into()),
            "Activation" => {
                let (id, on) = source
                    .rsplit_once(' ')
                    .ok_or("Enter node true or node false")?;
                Content::Activation(id.into(), on.parse()?)
            }
            "Animation" => {
                let (id, clip) = source
                    .split_once(' ')
                    .ok_or("Enter node and animation name")?;
                Content::Animation {
                    entity: id.into(),
                    clip: clip.into(),
                }
            }
            "Event" => {
                length = 1;
                Content::Event(source.into())
            }
            "Signal" => {
                length = 1;
                Content::Signal(source.into())
            }
            "Property" => Content::Property(
                self.timeline
                    .tracks()
                    .get(
                        source
                            .parse::<usize>()?
                            .checked_sub(1)
                            .ok_or("Use 1 for the first F8 track")?,
                    )
                    .ok_or("No such F8 track")?
                    .clone(),
            ),
            "Nested" => {
                if source.contains(['/', '\\']) {
                    return Err("Choose a sibling sequence".into());
                }
                let child: Sequence = serde_json::from_slice(&std::fs::read(
                    self.path.with_file_name(format!("{source}.sequence.json")),
                )?)?;
                length = child.duration.min(self.data.duration - tick);
                Content::Nested(child)
            }
            _ => Content::Subtitle(source.into()),
        };
        let clip = Clip {
            start: tick,
            length,
            offset: 0,
            content,
        };
        if let Some((r, i)) = self.selected {
            if a.replace {
                let old = &mut self.data.tracks[r][i];
                if matches!(
                    (&old.content, &clip.content),
                    (Content::Camera { .. }, Content::Camera { .. })
                ) {
                    return Ok(());
                }
                if std::mem::discriminant(&old.content) != std::mem::discriminant(&clip.content) {
                    old.offset = 0;
                }
                if matches!(clip.content, Content::Signal(_) | Content::Event(_)) {
                    old.length = 1;
                    old.offset = 0
                }
                old.content = clip.content;
            } else {
                self.data.tracks[r].push(clip);
                self.data.tracks[r].sort_by_key(|c| c.start)
            }
        } else {
            self.data.tracks.push(vec![clip]);
            self.scroll = self.data.tracks.len().saturating_sub(3)
        }
        self.commit_change(before)
    }
    pub(super) fn author(&mut self, c: &mut PanelCx<'_>, b: Bounds) -> Result<bool, Error> {
        let a = &mut self.author;
        let mut cx = Context {
            frame: c.frame,
            cursor: c.cursor,
            pressed: c.pressed,
            held: c.held,
            wheel: c.wheel,
        };
        let pos = |x, y| Vec2::new(b.x + x, b.y + y);
        if !a.open {
            if cx.button(pos(4., 39.), 106., "+ Track", false) {
                self.selected = None;
                a.open = true;
                a.replace = false;
                a.text.clear()
            } else if let Some((r, i)) = self.selected {
                let clip = &self.data.tracks[r][i];
                if cx.button(pos(8., b.height - 37.), 70., "Insert", false) {
                    a.open = true;
                    a.replace = false;
                    a.text.clear()
                } else if cx.button(pos(84., b.height - 37.), 62., "Edit", false) {
                    a.open = true;
                    a.replace = true;
                    let (kind, name) = title(&clip.content);
                    a.kind = TYPES
                        .iter()
                        .position(|v| *v == kind)
                        .ok_or("Unknown clip kind")?;
                    a.text = match &clip.content {
                        Content::Animation { entity, clip } => format!("{entity} {clip}"),
                        Content::Activation(id, on) => format!("{id} {on}"),
                        Content::Camera { .. } | Content::Property(_) | Content::Nested(_) => {
                            String::new()
                        }
                        _ => name.to_string(),
                    };
                } else if cx.button(pos(152., b.height - 37.), 64., "Split", false) {
                    let tick = self.timeline.frame as u32;
                    if tick <= clip.start || tick >= clip.end() {
                        return Err("Scrub inside the clip first".into());
                    }
                    let before = self.data.clone();
                    let mut right = clip.clone();
                    right.offset += tick - right.start;
                    right.length = right.end() - tick;
                    right.start = tick;
                    self.data.tracks[r][i].length = tick - self.data.tracks[r][i].start;
                    self.data.tracks[r].insert(i + 1, right);
                    self.commit_change(before)?;
                    return Ok(true);
                } else if cx.button(pos(222., b.height - 37.), 96., "Duplicate", false) {
                    let before = self.data.clone();
                    let mut next = clip.clone();
                    next.start = next.end();
                    self.data.tracks[r].insert(i + 1, next);
                    self.commit_change(before)?;
                    return Ok(true);
                }
            }
            if !a.open {
                return Ok(false);
            }
            *c.focused = true;
            self.timeline.playing = false;
        }
        let mut submit = false;
        for key in c.keys.iter().filter(|k| k.pressed) {
            match key.physical {
                PhysicalKey::Code(Escape) => {
                    a.open = false;
                    return Ok(true);
                }
                PhysicalKey::Code(Enter) => submit = true,
                PhysicalKey::Code(Backspace) => {
                    a.text.pop();
                }
                PhysicalKey::Code(Tab) => {
                    a.kind = (a.kind + 1) % TYPES.len();
                    a.text.clear()
                }
                _ => {
                    if let Some(t) = &key.text {
                        a.text.extend(t.chars().filter(|c| !c.is_control()));
                    }
                }
            }
        }
        cx.label(pos(12., 8.), "Clip inspector    /    Tab cycles type", TEXT);
        for (i, kind) in TYPES.iter().enumerate() {
            if cx.button(
                pos(10. + (i % 5) as f32 * 109., 33. + (i / 5) as f32 * 35.),
                104.,
                kind,
                i == a.kind,
            ) {
                a.kind = i;
                a.text.clear()
            }
        }
        let hint = [
            "Current editor camera",
            "Caption",
            "Node and clip separated by a space",
            "Bank file#sound",
            "Node followed by true or false",
            "Event name",
            "Signal name",
            "F8 track number, starting at 1",
            "Sibling file without .sequence.json",
            "Sequence length in ticks",
            "Ticks per second",
        ][a.kind];
        cx.frame.fitted_values.push((
            pos(12., 142.),
            format!("{hint}    {}_", a.text),
            GOLD,
            b.width - 24.,
        ));
        cx.frame.fitted_values.push((
            pos(12., 172.),
            self.timeline.status.clone(),
            MUTED,
            b.width - 24.,
        ));
        submit |= cx.button(pos(12., b.height - 40.), 96., "Apply", true);
        if cx.button(pos(120., b.height - 40.), 90., "Cancel", false) {
            a.open = false;
            return Ok(true);
        }
        if submit {
            self.insert_clip()?;
            self.author.open = false
        }
        Ok(true)
    }
}
