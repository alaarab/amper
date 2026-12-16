//! Borrow tokens from the original sidecar. Moving a marker replaces one number.
use amper_assets::{AnimSidecar, Marker};
use amper_client::Error;
use serde_json::value::RawValue;
use std::{collections::BTreeMap, fs, io::Write, path::PathBuf};

pub(super) struct Events {
    pub(super) path: Option<PathBuf>,
    pub(super) draft: Option<amper_edit::tree::AnimationDraft>,
    pub(super) unsaved_paths: std::collections::BTreeSet<String>,
    source: String,
    new_file: bool,
    undo: Vec<String>,
    redo: Vec<String>,
    pub data: AnimSidecar,
}

fn fields(raw: &RawValue) -> serde_json::Result<BTreeMap<String, &RawValue>> {
    serde_json::from_str(raw.get())
}

impl Events {
    /// Parse a sidecar while retaining its original text and optional destination for edits.
    ///
    /// # Errors
    ///
    /// Rejects invalid animation sidecar JSON.
    pub fn open(path: Option<PathBuf>, source: String) -> Result<Self, Error> {
        Ok(Self {
            draft: None,
            unsaved_paths: Default::default(),
            new_file: false,
            undo: Vec::new(),
            redo: Vec::new(),
            path,
            data: AnimSidecar::from_json(source.as_bytes())?,
            source,
        })
    }

    /// Read an existing sidecar or start an empty 30 fps document if the file is missing.
    ///
    /// # Errors
    ///
    /// Propagates other file access, path resolution and parsing failures.
    pub fn load(path: PathBuf) -> Result<Self, Error> {
        match fs::read_to_string(&path) {
            Ok(source) => Self::open(Some(path.canonicalize()?), source),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                let mut events = Self::open(
                    Some(path),
                    "{\n  \"version\": 1, \"fps\": 30, \"clips\": {}\n}\n".into(),
                )?;
                events.new_file = true;
                Ok(events)
            }
            Err(e) => Err(e.into()),
        }
    }

    /// Move an existing event by zero-based index or append a marker with `None`. New clips use
    /// the duration in seconds.
    ///
    /// # Errors
    ///
    /// Reports missing events, invalid edits or publication failures.
    pub fn save(
        &mut self,
        name: &str,
        duration: f32,
        index: Option<usize>,
        marker: Marker,
    ) -> Result<(), Error> {
        let root: &RawValue = serde_json::from_str(&self.source)?;
        let container = fields(root)?["clips"];
        let clips = fields(container)?;
        let clip = clips.get(name).copied();
        let events = clip
            .map(fields)
            .transpose()?
            .and_then(|f| f.get("events").copied());
        let (token, replace) = if let Some(i) = index {
            let list: Vec<&RawValue> = serde_json::from_str(events.ok_or("No events")?.get())?;
            (
                fields(list.get(i).ok_or("Missing event")?)?["frame"].get(),
                serde_json::to_string(&marker.frame)?,
            )
        } else {
            let container = events.or(clip).unwrap_or(container).get();
            let at = container[..container.len() - 1].trim_end().len();
            let comma = if at > 1 { "," } else { "" };
            let item = serde_json::to_string(&marker)?;
            let insert = if events.is_some() {
                item
            } else if clip.is_some() {
                format!(r#""events":[{item}]"#)
            } else {
                let frames = (duration * f32::from(self.data.fps)).ceil() as u32;
                let key = serde_json::to_string(name)?;
                format!(r#"{key}:{{"frames":{frames},"events":[{item}]}}"#)
            };
            (&container[at..at], format!("{comma}{insert}"))
        };
        let start = token.as_ptr() as usize - self.source.as_ptr() as usize;
        let mut next = self.source.clone();
        next.replace_range(start..start + token.len(), &replace);
        self.commit(name, duration, next)
    }

    /// Rename the indexed event or delete it when no replacement name is supplied.
    ///
    /// # Errors
    ///
    /// Reports parsing, validation or publication failures.
    ///
    /// # Panics
    ///
    /// Panics if the clip, event, or required fields are missing.
    pub fn edit_event(
        &mut self,
        name: &str,
        duration: f32,
        i: usize,
        rename: Option<&str>,
    ) -> Result<(), Error> {
        let root: &RawValue = serde_json::from_str(&self.source)?;
        let clip = fields(fields(root)?["clips"])?[name];
        let list: Vec<&RawValue> = serde_json::from_str(fields(clip)?["events"].get())?;
        let offset = |v: &RawValue| v.get().as_ptr() as usize - self.source.as_ptr() as usize;
        let mut next = self.source.clone();
        if let Some(value) = rename {
            let token = fields(list[i])?["name"];
            next.replace_range(
                offset(token)..offset(token) + token.get().len(),
                &serde_json::to_string(value)?,
            );
        } else {
            let start = if i > 0 {
                offset(list[i - 1]) + list[i - 1].get().len()
            } else {
                offset(list[i])
            };
            let end = if i == 0 && list.len() > 1 {
                offset(list[1])
            } else {
                offset(list[i]) + list[i].get().len()
            };
            next.replace_range(start..end, "");
        }
        self.commit(name, duration, next)
    }

    /// Delete one zero-based contact interval and remove the track when its last interval
    /// disappears.
    ///
    /// # Errors
    ///
    /// Reports invalid interval indices, malformed data or publication failures.
    ///
    /// # Panics
    ///
    /// Panics if the named clip or contact track is absent.
    pub fn remove_span(
        &mut self,
        name: &str,
        duration: f32,
        key: &str,
        index: usize,
    ) -> Result<(), Error> {
        let root: &RawValue = serde_json::from_str(&self.source)?;
        let clip = fields(fields(root)?["clips"])?[name];
        let track = fields(fields(clip)?["contacts"])?[key];
        let pairs: Vec<&RawValue> = serde_json::from_str(track.get())?;
        if index >= pairs.len() {
            return Err("Missing interval".into());
        }
        if pairs.len() == 1 {
            return self.contacts(name, duration, key, Vec::new());
        }
        let start = |i: usize| pairs[i].get().as_ptr() as usize - self.source.as_ptr() as usize;
        let end = |i: usize| start(i) + pairs[i].get().len();
        let range = if index == 0 {
            start(0)..start(1)
        } else {
            end(index - 1)..end(index)
        };
        let mut next = self.source.clone();
        next.replace_range(range, "");
        self.commit(name, duration, next)
    }
    /// Create a track of frame pairs using clip duration in seconds. For an existing track,
    /// edit endpoints in place, append one pair without changing earlier pairs, or supply an
    /// empty list to clear it. Use [`Self::remove_span`] for individual deletions.
    ///
    /// # Errors
    ///
    /// Rejects other changes in track length, malformed data, invalid intervals or failed writes.
    pub fn contacts(
        &mut self,
        name: &str,
        duration: f32,
        key: &str,
        spans: Vec<[f32; 2]>,
    ) -> Result<(), Error> {
        let key_json = serde_json::to_string(key)?;
        let list = serde_json::to_string(&spans)?;
        let value = format!("{{{key_json}:{list}}}");
        let root: &RawValue = serde_json::from_str(&self.source)?;
        let container = fields(root)?["clips"];
        let clip = fields(container)?.get(name).copied();
        let field = clip
            .map(fields)
            .transpose()?
            .and_then(|f| f.get("contacts").copied());
        let (token, replace) = if let Some(v) = field {
            let map = fields(v)?;
            let object = v.get();
            if let Some(track) = map.get(key) {
                if spans.is_empty() {
                    // Find the member by its raw value, even for escaped names.
                    let pos = |t: &RawValue| t.get().as_ptr() as usize - object.as_ptr() as usize;
                    let begin = pos(track);
                    let end = begin + track.get().len();
                    let prev = map
                        .values()
                        .filter(|v| pos(v) < begin)
                        .map(|v| pos(v) + v.get().len())
                        .max();
                    let range = if let Some(prev) = prev {
                        prev..end
                    } else if let Some(comma) = object[end..].find(',') {
                        1..end + comma + 1
                    } else {
                        1..end
                    };
                    (&object[range], String::new())
                } else {
                    let old = &self.data.clips[name].contacts[key];
                    if old.len() == spans.len() {
                        let pairs: Vec<[&RawValue; 2]> = serde_json::from_str(track.get())?;
                        let mut updated = track.get().to_owned();
                        for ((pair, before), after) in pairs.iter().zip(old).zip(&spans).rev() {
                            for k in [1, 0] {
                                if before[k] != after[k] {
                                    let raw = pair[k].get();
                                    let start =
                                        raw.as_ptr() as usize - track.get().as_ptr() as usize;
                                    updated.replace_range(
                                        start..start + raw.len(),
                                        &serde_json::to_string(&after[k])?,
                                    );
                                }
                            }
                        }
                        (track.get(), updated)
                    } else if spans.len() == old.len() + 1 && spans.starts_with(old) {
                        let raw = track.get();
                        let at = raw[..raw.len() - 1].trim_end().len();
                        let comma = if old.is_empty() { "" } else { "," };
                        let item = serde_json::to_string(&spans[old.len()])?;
                        (&raw[at..at], format!("{comma}{item}"))
                    } else {
                        return Err("Edit one interval at a time".into());
                    }
                }
            } else {
                let at = object[..object.len() - 1].trim_end().len();
                let comma = if at > 1 { "," } else { "" };
                (&object[at..at], format!("{comma}{key_json}:{list}"))
            }
        } else {
            let object = clip.unwrap_or(container).get();
            let at = object[..object.len() - 1].trim_end().len();
            let comma = if at > 1 { "," } else { "" };
            let entry = if clip.is_some() {
                format!(r#""contacts":{value}"#)
            } else {
                let frames = (duration * f32::from(self.data.fps)).ceil() as u32;
                let id = serde_json::to_string(name)?;
                format!(r#"{id}:{{"frames":{frames},"contacts":{value}}}"#)
            };
            (&object[at..at], format!("{comma}{entry}"))
        };
        let start = token.as_ptr() as usize - self.source.as_ptr() as usize;
        let mut next = self.source.clone();
        next.replace_range(start..start + token.len(), &replace);
        self.commit(name, duration, next)
    }
    fn commit(&mut self, name: &str, duration: f32, next: String) -> Result<(), Error> {
        let data = AnimSidecar::from_json(next.as_bytes())?;
        data.validate_events(name, duration)?;
        if next != self.source {
            let previous = self.publish(next, data)?;
            if self.undo.len() == 32 {
                self.undo.remove(0);
            }
            self.undo.push(previous);
            self.redo.clear();
        } else if let Some(path) = &self.path
            && !self.draft.as_ref().is_some_and(|draft| draft.is_pending())
            && std::fs::read_to_string(path)? != self.source
        {
            return Err("Sidecar changed on disk. Reopen before editing.".into());
        }
        Ok(())
    }
    /// Undo one published track edit or redo it when `redo` is true.
    ///
    /// # Errors
    ///
    /// Fails if the requested history is empty or the previous text cannot be parsed or
    /// published.
    pub fn history(&mut self, redo: bool) -> Result<(), Error> {
        let next = if redo { &self.redo } else { &self.undo }
            .last()
            .ok_or("No more track edits")?
            .clone();
        let data = AnimSidecar::from_json(next.as_bytes())?;
        let previous = self.publish(next, data)?;
        if redo {
            self.redo.pop();
            self.undo.push(previous);
        } else {
            self.undo.pop();
            self.redo.push(previous);
        }
        Ok(())
    }
    fn publish(&mut self, next: String, data: AnimSidecar) -> Result<String, Error> {
        if let Some(path) = &self.path
            && let Some(draft) = &self.draft
            && data
                .clips
                .values()
                .flat_map(|clip| &clip.tracks)
                .any(|track| self.unsaved_paths.contains(&track.target.node))
        {
            draft.stage(
                path,
                (!self.new_file).then_some(self.source.as_bytes()),
                next.as_bytes(),
            )?;
            self.new_file = false;
        } else if let Some(path) = &self.path
            && let Some(draft) = &self.draft
            && !self.new_file
        {
            draft.edit(path, self.source.as_bytes(), next.as_bytes())?;
        } else if let Some(path) = &self.path {
            let mut tmp =
                tempfile::NamedTempFile::new_in(path.parent().ok_or("Missing directory")?)?;
            tmp.write_all(next.as_bytes())?;
            if self.new_file {
                tmp.persist_noclobber(path)?;
                if let Some(draft) = &self.draft {
                    draft.created(next.as_bytes())?;
                }
                self.new_file = false;
            } else {
                tmp.as_file()
                    .set_permissions(fs::metadata(path)?.permissions())?;
                if fs::read_to_string(path)? != self.source {
                    return Err("Sidecar changed on disk. Reopen before editing.".into());
                }
                tmp.persist(path)?;
            }
        }
        if let Some(draft) = &self.draft
            && let Some(clip) = data.clips.get("Scene")
        {
            let previous = self.data.clips.get("Scene");
            for track in &clip.tracks {
                let target = &track.target;
                let old =
                    previous.and_then(|clip| clip.tracks.iter().find(|t| t.target == *target));
                if old.is_none()
                    || (self.unsaved_paths.contains(&target.node) && old != Some(track))
                {
                    draft.record_binding(
                        target.node.clone(),
                        target.component.clone(),
                        target.property.clone(),
                        old.map(|_| self.source.as_bytes()),
                    )?;
                }
            }
        }
        self.data = data;
        Ok(std::mem::replace(&mut self.source, next))
    }
}

#[test]
fn edits_round_trip() -> Result<(), Error> {
    let dir = tempfile::tempdir()?;
    let path = dir.path().join("sample.anim.json");
    let original = r#"{ "version":1,"fps":30, "extra":1.00,"clips":{"a":{"frames":30, "events":[{"frame":5,"name":"hit","extra":true}]},"b":{"frames":30}}}"#;
    fs::write(&path, original)?;
    let mut events = Events::open(Some(path.clone()), original.into())?;
    let hit = Marker {
        name: "hit".into(),
        frame: 7.5,
    };
    events.save("a", 1., Some(0), hit.clone())?;
    assert_eq!(fs::read_to_string(&path)?, original.replace(":5,", ":7.5,"));
    assert!(events.save("a", 1., None, hit.clone()).is_err());
    events.save("b", 1., None, hit.clone())?;
    events.save(
        "a",
        1.,
        None,
        Marker {
            name: "marker".into(),
            frame: 1.,
        },
    )?;
    let reload = AnimSidecar::from_json(&fs::read(&path)?)?;
    assert_eq!(reload.clips["b"].events, std::slice::from_ref(&hit));
    assert_eq!(reload.clips["a"].events[1].name, "marker");
    fs::write(&path, original)?;
    assert!(events.save("b", 1., Some(0), hit).is_err());
    assert_eq!(fs::read_to_string(path)?, original);
    Ok(())
}

#[test]
fn first_event_creates_a_sidecar_without_clobbering() -> Result<(), Error> {
    let dir = tempfile::tempdir()?;
    let path = dir.path().join("new.anim.json");
    let mut events = Events::load(path.clone())?;
    let mut concurrent = Events::load(path.clone())?;
    let hit = Marker {
        name: "hit".into(),
        frame: 12.,
    };
    events.save("new", 1., None, hit.clone())?;
    assert!(concurrent.save("other", 1., None, hit.clone()).is_err());
    let reload = Events::load(path)?;
    assert_eq!(reload.data.clips["new"].events, [hit]);
    Ok(())
}

#[test]
fn rename_delete_and_contacts_preserve_neighbors() -> Result<(), Error> {
    let source = r#"{"version":1,"fps":30,"clips":{"a":{"frames":30,"events":[{"name":"one","frame":1,"extra":42}, {"name":"two","frame":4}],"extra":1.00}}}"#;
    let mut events = Events::open(None, source.into())?;
    events.edit_event("a", 1., 0, Some("start"))?;
    assert_eq!(events.source, source.replace("one", "start"));
    events.history(false)?;
    assert_eq!(events.source, source);
    events.history(true)?;
    assert_eq!(events.source, source.replace("one", "start"));
    events.contacts("a", 1., "left", vec![[2., 8.]])?;
    events.edit_event("a", 1., 1, None)?;
    assert!(events.source.contains(r#""extra":42"#));
    assert!(events.source.contains(r#""extra":1.00"#));
    events.edit_event("a", 1., 0, None)?;
    assert!(events.data.clips["a"].events.is_empty());
    assert_eq!(events.data.clips["a"].contacts["left"], [[2., 8.]]);
    events.contacts("b", 1., "right", vec![[0., 3.]])?;
    assert!(events.contacts("b", 1., "right", vec![[4., 3.]]).is_err());
    assert_eq!(events.data.clips["b"].contacts["right"], [[0., 3.]]);
    Ok(())
}

#[test]
fn contact_diffs_leave_other_tokens_intact() -> Result<(), Error> {
    let source = r#"{"version":1,"fps":30,"clips":{"a":{"frames":30,"contacts":{"right":[[1.00, 2.000]], "left": [[3,4], [6,8]]}}}}"#;
    let mut events = Events::open(None, source.into())?;
    events.contacts("a", 1., "left", vec![[3., 4.], [6., 8.], [12., 15.]])?;
    assert!(events.source.contains("[[3,4], [6,8],[12.0,15.0]]"));
    events.remove_span("a", 1., "left", 2)?;
    assert_eq!(events.source, source);
    events.contacts("a", 1., "left", vec![[3., 4.], [6., 9.]])?;
    assert_eq!(events.source, source.replace(",8]", ",9.0]"));
    events.contacts("a", 1., "left", vec![])?;
    assert!(events.source.contains(r#""right":[[1.00, 2.000]]"#));
    events.history(false)?;
    events.contacts("a", 1., "right", vec![])?;
    assert!(events.source.contains(r#""left": [[3,4], [6,9.0]]"#));
    Ok(())
}

#[test]
fn duplicate_intervals_delete_only_the_selected_tokens() -> Result<(), Error> {
    let source = r#"{"version":1,"fps":30,"clips":{"a":{"frames":30,"contacts":{"left":[[3,4], [3.00,4.00]]}}}}"#;
    for (index, removed) in [(0, "[3,4], "), (1, ", [3.00,4.00]")] {
        let mut events = Events::open(None, source.into())?;
        events.remove_span("a", 1., "left", index)?;
        assert_eq!(events.source, source.replace(removed, ""));
    }
    Ok(())
}

impl Events {
    /// Only replace the tracks array and schema number. Other clips and
    /// exporter-specific fields keep their original spelling and whitespace.
    pub fn tracks(
        &mut self,
        name: &str,
        frames: u32,
        tracks: &[amper_assets::tracks::ValueTrack],
    ) -> Result<(), Error> {
        let root = fields(serde_json::from_str(&self.source)?)?;
        let clips = root["clips"];
        let clip = fields(clips)?.get(name).copied();
        let old = clip
            .map(fields)
            .transpose()?
            .and_then(|c| c.get("tracks").copied());
        let rows = tracks
            .iter()
            .map(serde_json::to_string)
            .collect::<Result<Vec<_>, _>>()?;
        let list = format!("[\n      {}\n    ]", rows.join(",\n      "));
        let (token, text) = if let Some(t) = old {
            (t.get(), list)
        } else {
            let obj = clip.unwrap_or(clips).get();
            let end = obj[..obj.len() - 1].trim_end().len();
            let comma = if end > 1 { "," } else { "" };
            let entry = if clip.is_some() {
                format!(r#""tracks":{list}"#)
            } else {
                let id = serde_json::to_string(name)?;
                format!(r#"{id}:{{"frames":{frames},"tracks":{list}}}"#)
            };
            (&obj[end..end], format!("{comma}{entry}"))
        };
        let mut edits = vec![(token, text), (root["version"].get(), "2".to_string())];
        if let Some(clip) = clip
            && self.data.clips[name].frames != frames
        {
            let fields = fields(clip)?;
            let token = fields.get("frames").ok_or("Clip has no frame count")?;
            edits.push((token.get(), frames.to_string()));
        }
        edits.sort_by_key(|(t, _)| t.as_ptr());
        let mut next = self.source.clone();
        for (token, text) in edits.into_iter().rev() {
            let start = token.as_ptr() as usize - self.source.as_ptr() as usize;
            next.replace_range(start..start + token.len(), &text);
        }
        self.commit(name, frames as f32 / f32::from(self.data.fps), next)
    }
}
