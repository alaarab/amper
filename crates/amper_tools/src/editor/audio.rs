//! The Audio and Assets tabs share one bottom dock.
use super::*;
use amper_audio::{
    Audio, BusLayout,
    Effect::{self, *},
    Emit, Insert, Strip,
};
use std::{io, path::PathBuf};
type Color = [f32; 4];
const TEXT: Color = [0.86, 0.91, 0.98, 1.];
const DIM: Color = [0.58, 0.68, 0.81, 1.];
const GREEN: Color = [0.28, 0.9, 0.69, 1.];
const BLUE: Color = [0.38, 0.76, 1., 1.];
const RED: Color = [1., 0.46, 0.4, 1.];
const GOLD: Color = [1., 0.76, 0.3, 1.];
const RULE: Color = [0.22, 0.31, 0.42, 1.];

fn choices() -> [(&'static str, Effect); 13] {
    [
        ("Reverb", Reverb { decay: 0.8 }),
        (
            "Delay",
            Delay {
                seconds: 0.24,
                feedback: 0.45,
            },
        ),
        ("Chorus", Chorus { rate: 1.2 }),
        ("EQ 6", Eq6([0.; 6])),
        ("EQ 10", Eq10([0.; 10])),
        (
            "Compress",
            Compressor {
                threshold_db: -18.,
                ratio: 4.,
            },
        ),
        ("Limiter", Limiter { ceiling_db: -1. }),
        ("Low pass", LowPass(1600.)),
        ("High pass", HighPass(200.)),
        ("Band pass", BandPass(800.)),
        ("Distort", Distortion { drive: 3. }),
        ("Phaser", Phaser { rate: 0.6 }),
        ("Pitch", PitchShift { semitones: 5. }),
    ]
}
fn title(fx: &Effect) -> &'static str {
    choices()
        .into_iter()
        .find(|(_, x)| std::mem::discriminant(x) == std::mem::discriminant(fx))
        .unwrap()
        .0
}
fn line(cx: &mut PanelCx<'_>, p: Vec2, d: Vec2, w: f32, c: Color) {
    cx.frame.lines.push((p, p + d, w, c));
}
fn label(cx: &mut PanelCx<'_>, p: Vec2, t: impl Into<String>, color: Color) {
    cx.frame.labels.push((p, t.into(), color));
}
fn button(cx: &mut PanelCx<'_>, p: Vec2, w: f32, t: &str, color: Color) -> bool {
    let hover = cx
        .cursor
        .is_some_and(|v| v.cmpge(p).all() && v.cmplt(p + Vec2::new(w, 25.)).all());
    if hover {
        line(cx, p + Vec2::Y * 23., Vec2::X * (w - 3.), 2., color);
    }
    let max = (w / 9.) as usize;
    label(
        cx,
        p + Vec2::new(3., 2.),
        t.chars().take(max).collect::<String>(),
        if hover { TEXT } else { color },
    );
    hover && cx.pressed
}
fn load(path: &Path) -> io::Result<BusLayout> {
    let layout: BusLayout = serde_json::from_slice(&std::fs::read(path)?)?;
    layout
        .validate()
        .map_err(|e| io::Error::other(e.to_string()))?;
    if !layout
        .0
        .iter()
        .map(|s| &s.name)
        .take(5)
        .eq(BusLayout::default().0.iter().map(|s| &s.name))
    {
        return Err(io::Error::other("Expected built-in buses first"));
    }
    Ok(layout)
}
fn save(path: &Path, layout: &BusLayout) -> io::Result<()> {
    layout
        .validate()
        .map_err(|e| io::Error::other(e.to_string()))?;
    let mut tmp = tempfile::NamedTempFile::new_in(path.parent().unwrap())?;
    serde_json::to_writer_pretty(&mut tmp, layout)?;
    tmp.persist(path)?;
    Ok(())
}
pub(super) struct AudioDock {
    browser: AssetBrowser,
    path: PathBuf,
    open: bool,
    layout: BusLayout,
    saved: BusLayout,
    undo: Vec<BusLayout>,
    redo: Vec<BusLayout>,
    problem: Option<String>,
    status: String,
    offset: usize,
    selected: usize,
    row: usize,
    menu: bool,
    drag: Option<usize>,
    rename: Option<(usize, String)>,
    gesture: bool,
    parameter: Option<usize>,
    room: Option<usize>,
    source: usize,
    clips: Vec<PathBuf>,
    looping: bool,
    last_meter: std::time::Instant,
    voice: Option<amper_audio::VoiceHandle>,
    audio: Option<Audio>,
    peaks: [[f32; 2]; 64],
}
impl AudioDock {
    /// Load `audio-buses.json` beside the assets, falling back to defaults for missing or invalid
    /// layouts and displaying errors other than a missing file. Capture mode stages sample effects
    /// and levels.
    pub fn new(browser: AssetBrowser, root: &Path, capture: bool) -> Self {
        let path = root.join("audio-buses.json");
        let (mut layout, problem) = match load(&path) {
            Ok(layout) => (layout, None),
            Err(e) if e.kind() == io::ErrorKind::NotFound => (BusLayout::default(), None),
            Err(e) => (BusLayout::default(), Some(e.to_string())),
        };
        let mut peaks = [[0.; 2]; 64];
        if capture {
            for (i, fx) in [(0, 6), (1, 4), (2, 0), (2, 1), (4, 5)] {
                let mut insert = Insert::new(choices()[fx].1.clone());
                if i == 2 {
                    insert.wet = 0.3;
                }
                layout.0[i].effects.push(insert);
            }
            layout.0[1].db = -8.;
            layout.0[2].db = -3.;
            if let Ok(mut renderer) = layout.prepare() {
                for (i, left, right) in [(1, 0.52, 0.61), (2, 0.81, 0.63), (4, 0.31, 0.34)] {
                    renderer.input(i, &[amper_audio::StereoFrame { left, right }; 128]);
                }
                renderer.render(&mut [amper_audio::StereoFrame::ZERO; 128], 48000.);
                for (i, peak) in peaks.iter_mut().enumerate().take(layout.0.len()) {
                    *peak = renderer.peak(i);
                }
            }
        }
        Self {
            browser,
            path,
            open: capture,
            saved: layout.clone(),
            layout,
            problem,
            status: String::new(),
            undo: vec![],
            redo: vec![],
            offset: 0,
            selected: 2,
            row: 0,
            menu: false,
            drag: None,
            rename: None,
            gesture: false,
            parameter: None,
            room: None,
            source: 0,
            clips: vec![],
            looping: false,
            last_meter: std::time::Instant::now(),
            voice: None,
            audio: None,
            peaks,
        }
    }
    fn persist(&mut self) -> io::Result<()> {
        if self.layout != self.saved {
            if let Some(e) = &self.problem {
                return Err(io::Error::other(e.clone()));
            }
            save(&self.path, &self.layout)?;
            self.saved = self.layout.clone();
        }
        Ok(())
    }
    fn room_center(&self) -> Option<Vec3> {
        self.room
            .and_then(|j| self.layout.0.get(self.selected)?.areas.get(j))
            .map(|room| Vec3::from_array(room.center))
    }
    fn audition(&mut self) -> Result<(), Error> {
        let center = self.room_center();
        if center.is_some() && self.selected == 0 {
            return Err("Choose a separate return bus to audition an area".into());
        }
        let dry = if center.is_some() {
            "master"
        } else {
            &self.layout.0[self.selected].name
        };
        // Use a private bank so testing a bus cannot replace the project's cues.
        if self.audio.is_none() {
            let mut audio = Audio::with_capacity(4);
            audio.enable_output()?;
            audio.apply_layout(&self.layout)?;
            self.audio = Some(audio);
            self.voice = None;
        }
        let audio = self.audio.as_mut().unwrap();
        if let Some(h) = self.voice.take() {
            audio.stop(h, 0.005);
        }
        let bank = serde_json::json!({"preview":{"files":["ping.wav"],"bus":dry}});
        let mut wav = b"RIFF".to_vec();
        wav.extend(24036u32.to_le_bytes());
        wav.extend(b"WAVEfmt \x10\0\0\0\x01\0\x01\0\x80\xbb\0\0\x80\xbb\0\0\x01\0\x08\0data");
        wav.extend(24000u32.to_le_bytes());
        for i in 0..24000 {
            let t = i as f32 / 48000.;
            wav.push((128. + 48. * (t * 2764.6).sin() * (-8. * t).exp()) as u8);
        }
        if self.source > 0 {
            wav = std::fs::read(&self.clips[self.source - 1])?;
        }
        audio.load_bank_with(
            &DataPath::from_bytes("preview.json", serde_json::to_vec(&bank)?, 0),
            |_| Ok(wav.clone().into()),
        )?;
        let id = audio.sound("preview").ok_or("Preview unavailable")?;
        let at = center.map_or(Emit::Ui, Emit::World);
        if let Some(p) = center {
            audio.update(Default::default(), p, &[]);
        }
        self.voice = Some(
            if self.looping {
                audio.play_loop(id, at, &Default::default())
            } else {
                audio.play_one_shot(id, at, &Default::default())
            }
            .ok_or("Preview busy")?,
        );
        Ok(())
    }
    fn toolbar(&mut self, cx: &mut PanelCx<'_>, p: Vec2, width: f32) {
        let at = |x| p + Vec2::new(x, 0.);
        if button(cx, at(0.), 76., "Reload", BLUE) {
            if self.layout != self.saved {
                self.status = "Save or undo changes before reloading".into();
                return;
            }
            match load(&self.path) {
                Ok(layout) => {
                    self.problem = None;
                    self.saved = layout.clone();
                    self.layout = layout;
                    self.audio = None;
                    self.undo.clear();
                    self.redo.clear();
                    self.rename = None;
                    *cx.focused = false;
                    self.room = None;
                    self.peaks = [[0.; 2]; 64];
                }
                Err(e) => self.status = e.to_string(),
            }
        }
        if button(cx, at(78.), 65., "Copy", BLUE) {
            let root = self.path.parent().unwrap();
            let path = (1..=1000)
                .map(|i| root.join(format!("audio-buses-{i}.json")))
                .find(|p| !p.exists());
            if let Some(path) = path {
                match save(&path, &self.layout) {
                    Ok(()) => {
                        self.path = path;
                        self.saved = self.layout.clone();
                        self.problem = None;
                    }
                    Err(e) => self.status = e.to_string(),
                }
            }
        }
        if button(cx, at(144.), 76., "Layout", DIM) {
            if self.layout != self.saved {
                self.status = "Save or undo changes before switching layouts".into();
            } else {
                let mut paths: Vec<_> = std::fs::read_dir(self.path.parent().unwrap())
                    .into_iter()
                    .flatten()
                    .flatten()
                    .map(|e| e.path())
                    .filter(|p| {
                        p.file_name()
                            .and_then(|n| n.to_str())
                            .is_some_and(|n| n.starts_with("audio-buses") && n.ends_with(".json"))
                    })
                    .collect();
                paths.sort();
                if !paths.is_empty() {
                    let next = paths
                        .iter()
                        .position(|p| p == &self.path)
                        .map_or(0, |n| (n + 1) % paths.len());
                    match load(&paths[next]) {
                        Ok(layout) => {
                            self.path = paths[next].clone();
                            self.saved = layout.clone();
                            self.layout = layout;
                            self.problem = None;
                            self.audio = None;
                            self.rename = None;
                            *cx.focused = false;
                            self.room = None;
                            self.peaks = [[0.; 2]; 64];
                            self.undo.clear();
                            self.redo.clear();
                        }
                        Err(e) => self.status = e.to_string(),
                    }
                }
            }
        }
        if button(
            cx,
            at(224.),
            70.,
            "Area",
            if self.room.is_some() { GREEN } else { BLUE },
        ) {
            self.menu = false;
            self.room = if self.room.is_some() { None } else { Some(0) };
        }
        if button(
            cx,
            at(297.),
            55.,
            "Loop",
            if self.looping { GREEN } else { DIM },
        ) {
            self.looping = !self.looping;
            self.audio = None;
        }
        if button(cx, at(353.), 54., "Stop", RED) {
            self.audio = None;
            self.peaks = [[0.; 2]; 64];
        }
        if width > 535. {
            let name = self
                .source
                .checked_sub(1)
                .and_then(|i| self.clips.get(i))
                .and_then(|p| p.file_name()?.to_str())
                .unwrap_or("Test tone");
            if button(cx, at(408.), (width - 425.).min(168.), name, TEXT) {
                if self.clips.is_empty() {
                    collect_clips(self.path.parent().unwrap(), &mut self.clips, 0);
                    self.clips.sort();
                }
                self.source = (self.source + 1) % (self.clips.len() + 1);
                if self.clips.is_empty() {
                    self.status = "No project WAV, OGG, FLAC or MP3 clips found".into();
                }
            }
        }
        if width > 755. {
            label(
                cx,
                at(578.) + Vec2::Y * 2.,
                self.path.file_name().unwrap().to_string_lossy(),
                DIM,
            );
        }
    }
    fn draw(&mut self, cx: &mut PanelCx<'_>, b: Bounds) {
        let p = Vec2::new(b.x + 6., b.y + 3.);
        let at = |x, y| p + Vec2::new(x, y);
        if cx.pressed {
            self.status.clear();
        }
        self.toolbar(cx, p + Vec2::Y * 28., b.width);
        self.selected = self.selected.min(self.layout.0.len() - 1);
        let before = self.layout.clone();
        let decay = (-self.last_meter.elapsed().as_secs_f32() * 3.5).exp();
        self.last_meter = std::time::Instant::now();
        if let Some(a) = &self.audio {
            for (i, s) in self.layout.0.iter().enumerate() {
                if let Some(id) = a.bus(&s.name) {
                    for (v, new) in self.peaks[i].iter_mut().zip(a.take_peak(id)) {
                        *v = (*v * decay).max(new);
                    }
                }
            }
        }
        let mut history = false;

        if let Some((i, mut name)) = self.rename.take().filter(|(i, _)| *i < self.layout.0.len()) {
            *cx.focused = true;
            let mut finish = cx.pressed;
            let mut cancel = false;
            for k in cx.keys.iter().filter(|k| k.pressed) {
                match k.physical {
                    PhysicalKey::Code(Enter | NumpadEnter) => finish = true,
                    PhysicalKey::Code(Escape) => cancel = true,
                    PhysicalKey::Code(Backspace) => {
                        name.pop();
                    }
                    _ => {
                        if let Some(t) = &k.text {
                            name.extend(
                                t.chars()
                                    .filter(|c| !c.is_control())
                                    .take(24usize.saturating_sub(name.chars().count())),
                            );
                        }
                    }
                }
            }
            if finish || cancel {
                *cx.focused = false;
                if !cancel {
                    let value = name.trim();
                    let old = self.layout.0[i].name.clone();
                    if value != old
                        && !value.is_empty()
                        && !self.layout.0.iter().any(|s| s.name == value)
                    {
                        self.layout.0[i].name = value.into();
                        for strip in &mut self.layout.0 {
                            if strip.send.as_ref() == Some(&old) {
                                strip.send = Some(value.into());
                            }
                        }
                    } else if value != old {
                        self.status = "Choose a unique bus name".into();
                    }
                }
            } else {
                self.rename = Some((i, name));
            }
        }
        if button(
            cx,
            at(144., 0.),
            55.,
            "Save",
            if before == self.saved { DIM } else { GREEN },
        ) && let Err(e) = self.persist()
        {
            self.status = e.to_string();
        }
        if button(cx, at(201., 0.), 51., "Undo", DIM)
            && let Some(last) = self.undo.pop()
        {
            self.redo.push(before.clone());
            self.layout = last;
            history = true;
        }
        if button(cx, at(254., 0.), 51., "Redo", DIM)
            && let Some(next) = self.redo.pop()
        {
            self.undo.push(before.clone());
            self.layout = next;
            history = true;
        }
        if button(cx, at(309., 0.), 70., "+ Bus", BLUE) && self.layout.0.len() < 64 {
            let mut n = self.layout.0.len() - 4;
            while self.layout.0.iter().any(|s| s.name == format!("bus{n}")) {
                n += 1;
            }
            self.layout.0.push(Strip::new(format!("bus{n}")));
            self.selected = self.layout.0.len() - 1;
            self.offset = self.selected;
            self.row = 0;
        }
        self.selected = self.selected.min(self.layout.0.len() - 1);
        if b.width > 470.
            && button(cx, at(380., 0.), 74., "Listen", GREEN)
            && let Err(e) = self.audition()
        {
            self.status = e.to_string();
        }
        let count = ((b.width - 12.) / 148.).floor().max(1.) as usize;
        let w = ((b.width - 12.) / count as f32).min(186.);
        if b.width > 530. {
            if button(cx, at(b.width - 74., 0.), 29., "<", TEXT) {
                self.offset = self.offset.saturating_sub(1);
            }
            if button(cx, at(b.width - 42., 0.), 29., ">", TEXT) {
                self.offset += 1;
            }
        }
        if cx.wheel != 0. && cx.cursor.is_some_and(|q| q.y >= p.y && q.y < p.y + 108.) {
            self.offset = if cx.wheel > 0. {
                self.offset.saturating_sub(1)
            } else {
                self.offset + 1
            };
        }
        self.offset = self.offset.min(self.layout.0.len().saturating_sub(count));
        if let Some(e) = &self.problem {
            self.status = format!("Cannot load audio-buses.json: {e}");
        }
        let mut next_send = None;
        let mut add = None;
        let h = b.height - 144.;
        for (col, (i, s)) in self
            .layout
            .0
            .iter_mut()
            .enumerate()
            .skip(self.offset)
            .take(count)
            .enumerate()
        {
            let x = col as f32 * w;
            let pos = |u, v| at(x + u, v + 61.);
            let active = i == self.selected;
            line(
                cx,
                pos(0., -3.),
                Vec2::X * (w - 6.),
                if active { 3. } else { 1. },
                if active { BLUE } else { RULE },
            );
            line(cx, pos(w - 4., 2.), Vec2::Y * h, 1., RULE);
            let heading = if let Some((_, text)) = self.rename.as_ref().filter(|(id, _)| *id == i) {
                format!("{text}|")
            } else {
                format!("{:02}  {}", i + 1, s.name)
            };
            if button(
                cx,
                pos(4., 0.),
                w - 12.,
                &heading,
                if active { BLUE } else { TEXT },
            ) {
                if active && i >= 5 {
                    self.rename = Some((i, s.name.clone()));
                    *cx.focused = true;
                }
                self.selected = i;
                self.menu = false;
                self.row = 0;
            }
            for (j, (key, v, color)) in [
                ("S", &mut s.solo, GOLD),
                ("M", &mut s.mute, RED),
                ("Bypass", &mut s.bypass, BLUE),
            ]
            .into_iter()
            .enumerate()
            {
                let q = pos(4. + j as f32 * 36., 27.);
                if button(
                    cx,
                    q,
                    if j == 2 { 66. } else { 34. },
                    key,
                    if *v { color } else { DIM },
                ) {
                    *v = !*v;
                }
                if *v {
                    line(cx, q + Vec2::Y * 23., Vec2::X * 26., 2., color);
                }
            }
            let top = pos(12., 62.);
            let height = (h - 100.).max(40.);
            let level = |db: f32| height * (12. - db.clamp(-60., 12.)) / 72.;
            if cx.pressed
                && cx.cursor.is_some_and(|q| {
                    (q.x - top.x).abs() < 11. && (0.0..=height).contains(&(q.y - top.y))
                })
            {
                self.drag = Some(i);
            }
            if self.drag == Some(i)
                && let Some(q) = cx.cursor
            {
                let db = (12. - 72. * (q.y - top.y) / height).clamp(-60., 12.);
                s.db = if db <= -60. {
                    -80.
                } else {
                    (db * 10.).round() / 10.
                };
            }
            for tick in [0., -12., -24., -36., -48., -60.] {
                if tick >= -48. {
                    cx.frame.fitted_values.push((
                        top + Vec2::new(28., level(tick) - 10.),
                        format!("{tick:.0}"),
                        if tick == 0. { TEXT } else { DIM },
                        24.,
                    ));
                }
                line(
                    cx,
                    top + Vec2::new(-7., level(tick)),
                    Vec2::X * 12.,
                    1.,
                    if tick == 0. { DIM } else { RULE },
                );
            }
            line(cx, top, Vec2::Y * height, 3., RULE);
            line(
                cx,
                top + Vec2::new(-7., level(s.db)),
                Vec2::X * 15.,
                6.,
                TEXT,
            );
            for (ch, peak) in self.peaks[i].iter().enumerate() {
                let meter = top + Vec2::X * (15. + ch as f32 * 7.);
                line(cx, meter, Vec2::Y * height, 5., RULE);
                let db = 20. * peak.log10();
                for (lo, hi, color) in [(-60., -12., GREEN), (-12., 0., GOLD), (0., 12., RED)] {
                    if db > lo {
                        line(
                            cx,
                            meter + Vec2::Y * level(lo),
                            Vec2::Y * (level(db.min(hi)) - level(lo)),
                            5.,
                            color,
                        );
                    }
                }
            }
            let rows = (height / 26.) as usize;
            if cx.wheel != 0.
                && cx.cursor.is_some_and(|q| {
                    q.cmpge(pos(40., 55.)).all() && q.cmplt(pos(w - 4., h - 38.)).all()
                })
            {
                self.selected = i;
                self.row = if cx.wheel > 0. {
                    self.row.saturating_sub(1)
                } else {
                    (self.row + 1).min(s.effects.len().saturating_sub(1))
                };
                self.menu = false;
            }
            let first = if active {
                self.row.saturating_sub(rows.saturating_sub(2))
            } else {
                0
            };
            for (j, (index, ins)) in s
                .effects
                .iter()
                .enumerate()
                .skip(first)
                .take(rows.saturating_sub(1))
                .enumerate()
            {
                if button(
                    cx,
                    pos(68., 57. + 26. * j as f32),
                    w - 73.,
                    title(&ins.effect),
                    if !ins.enabled {
                        DIM
                    } else if active && index == self.row {
                        GREEN
                    } else {
                        TEXT
                    },
                ) {
                    self.selected = i;
                    self.row = index;
                    self.menu = false;
                    self.room = None;
                }
            }
            if button(
                cx,
                pos(
                    68.,
                    57. + 26. * s.effects.len().min(rows.saturating_sub(1)) as f32,
                ),
                w - 73.,
                "+ Effect",
                BLUE,
            ) {
                self.room = None;
                self.menu = !(self.menu && self.selected == i);
                self.selected = i;
            }
            if button(
                cx,
                pos(2., h - 35.),
                w - 70.,
                &format!("{:+.1} dB", s.db),
                DIM,
            ) {
                s.db = 0.;
            }
            if button(cx, pos(w - 66., h - 35.), 29., "-", DIM) {
                s.db = (s.db - 0.1).max(-80.);
            }
            if button(cx, pos(w - 34., h - 35.), 29., "+", DIM) {
                s.db = (s.db + 0.1).min(12.);
            }
            if i == 0 {
                label(cx, pos(4., h - 7.), "Output", DIM);
            } else if button(
                cx,
                pos(2., h - 9.),
                w - 8.,
                &format!("> {}", s.send.as_deref().unwrap_or("master")),
                BLUE,
            ) {
                next_send = Some(i);
            }
        }
        if let Some(i) = next_send {
            let next = self.layout.0[..i]
                .iter()
                .position(|s| Some(&s.name) == self.layout.0[i].send.as_ref())
                .unwrap_or(0)
                + 1;
            self.layout.0[i].send = (next < i).then(|| self.layout.0[next].name.clone());
        }
        if self.selected >= 5 && b.width > 645. && button(cx, at(458., 0.), 110., "Delete bus", RED)
        {
            let name = self.layout.0.remove(self.selected).name;
            for s in &mut self.layout.0 {
                if s.send.as_ref() == Some(&name) {
                    s.send = None;
                }
            }
            self.selected -= 1;
            self.row = 0;
            self.menu = false;
        }
        let selected = &mut self.layout.0[self.selected];
        let bottom = b.height - 60.;
        if let Some(index) = &mut self.room {
            let rooms = &mut selected.areas;
            *index = (*index).min(rooms.len().saturating_sub(1));
            if button(cx, at(0., bottom), 74., "+ Area", GREEN) {
                let mut room = amper_audio::Room::default();
                if let Some(e) = cx
                    .editor
                    .selection()
                    .next()
                    .and_then(|id| cx.scene.world_entity(id))
                {
                    room.center = e.transform.translation.to_array();
                }
                rooms.push(room);
                *index = rooms.len() - 1;
            }
            if !rooms.is_empty() {
                if button(
                    cx,
                    at(76., bottom),
                    100.,
                    &format!("Box {}/{}", *index + 1, rooms.len()),
                    BLUE,
                ) {
                    *index = (*index + 1) % rooms.len();
                }
                if button(cx, at(178., bottom), 78., "Remove", RED) {
                    rooms.remove(*index);
                }
                if let Some(room) = rooms.get_mut(*index) {
                    let mut priority = room.priority as f32;
                    let mut control = ControlsRow {
                        cx,
                        origin: at(0., bottom + 27.),
                        x: 0.,
                        index: 0,
                        drag: &mut self.parameter,
                    };
                    let w = (b.width - 12.) / 8. - 10.;
                    for (axis, n) in room.center.iter_mut().zip(["X", "Y", "Z"]) {
                        control.slider(n, axis, -100., 100., w);
                    }
                    for (axis, n) in room.size.iter_mut().zip(["W", "H", "D"]) {
                        control.slider(n, axis, 0.1, 100., w);
                    }
                    control.slider("Mix", &mut room.amount, 0., 1., w);
                    control.slider("Rank", &mut priority, -10., 10., w);
                    room.priority = priority.round() as i32;
                }
            } else {
                label(
                    cx,
                    at(86., bottom + 2.),
                    "Create a box at the selected object",
                    DIM,
                );
            }
        } else if self.menu {
            let col = (b.width - 12.) / 7.;
            for (j, (name, fx)) in choices().into_iter().enumerate() {
                if button(
                    cx,
                    at((j % 7) as f32 * col, bottom + (j / 7) as f32 * 26.),
                    col,
                    name,
                    BLUE,
                ) {
                    add = Some(fx);
                }
            }
            if let Some(fx) = add
                && selected.effects.len() < 32
            {
                let mut ins = Insert::new(fx);
                if matches!(ins.effect, Reverb { .. } | Delay { .. }) {
                    ins.wet = 0.3;
                }
                self.row = selected.effects.len();
                selected.effects.push(ins);
                self.menu = false;
            }
        } else if !selected.effects.is_empty() {
            self.row = self.row.min(selected.effects.len() - 1);
            let ins = &mut selected.effects[self.row];
            label(cx, at(2., bottom + 2.), title(&ins.effect), TEXT);
            if button(
                cx,
                at(100., bottom),
                53.,
                if ins.enabled { "On" } else { "Off" },
                GREEN,
            ) {
                ins.enabled = !ins.enabled;
            }
            if button(cx, at(155., bottom), 44., "Up", BLUE) && self.row > 0 {
                selected.effects.swap(self.row, self.row - 1);
                self.row -= 1;
            }
            if button(cx, at(201., bottom), 52., "Down", BLUE)
                && self.row + 1 < selected.effects.len()
            {
                selected.effects.swap(self.row, self.row + 1);
                self.row += 1;
            }
            if button(cx, at(260., bottom), 80., "Remove", RED) {
                selected.effects.remove(self.row);
            }
            if let Some(ins) = selected.effects.get_mut(self.row) {
                parameters(
                    cx,
                    at(2., bottom + 27.),
                    b.width - 16.,
                    ins,
                    &mut self.parameter,
                );
            }
        } else {
            label(
                cx,
                at(4., bottom + 8.),
                "Select + Effect to add an insert. Click a send to cycle buses.",
                DIM,
            );
        }
        if before != self.layout {
            if !history {
                if !self.gesture || cx.pressed {
                    self.gesture = cx.held;
                    self.undo.push(before);
                    if self.undo.len() > 80 {
                        self.undo.remove(0);
                    }
                }
                self.redo.clear();
            }
            if let Some(a) = &mut self.audio
                && a.apply_layout(&self.layout).is_err()
            {
                self.audio = None;
                if self.looping
                    && let Err(e) = self.audition()
                {
                    self.status = e.to_string();
                }
            }
        }
        if let Some(p) = self.room_center()
            && let Some(a) = &mut self.audio
            && let Some(h) = self.voice
        {
            a.move_source(h, p);
            a.update(Default::default(), p, &[]);
        }
        if !self.status.is_empty() {
            let msg = self
                .status
                .chars()
                .take((b.width / 10.) as usize)
                .collect::<String>();
            label(cx, p - Vec2::Y * 27., msg, RED);
        }
        if !cx.held {
            self.drag = None;
            self.parameter = None;
            self.gesture = false;
        }
    }
}

fn collect_clips(root: &Path, clips: &mut Vec<PathBuf>, depth: usize) {
    if depth > 5 {
        return;
    }
    for e in std::fs::read_dir(root).into_iter().flatten().flatten() {
        if clips.len() >= 128 {
            break;
        }
        let Ok(kind) = e.file_type() else { continue };
        if kind.is_dir() && !e.file_name().to_string_lossy().starts_with('.') {
            collect_clips(&e.path(), clips, depth + 1);
        } else if kind.is_file()
            && e.path().extension().is_some_and(|ext| {
                matches!(
                    ext.to_ascii_lowercase().to_str(),
                    Some("wav" | "ogg" | "flac" | "mp3")
                )
            })
        {
            clips.push(e.path());
        }
    }
}
struct ControlsRow<'a, 'b> {
    cx: &'a mut PanelCx<'b>,
    origin: Vec2,
    x: f32,
    index: usize,
    drag: &'a mut Option<usize>,
}
impl ControlsRow<'_, '_> {
    fn slider(&mut self, name: &str, value: &mut f32, lo: f32, hi: f32, w: f32) {
        let p = self.origin;
        let q = p + Vec2::X * self.x;
        let cx = &mut *self.cx;
        let hover = cx
            .cursor
            .filter(|v| v.cmpge(q).all() && v.cmplt(q + Vec2::new(w, 25.)).all());
        if hover.is_some() && cx.pressed {
            *self.drag = Some(self.index);
        }
        if let Some(v) = cx.cursor
            && *self.drag == Some(self.index)
            && (cx.pressed || cx.held)
        {
            *value = lo + (hi - lo) * ((v.x - q.x) / w).clamp(0., 1.);
        }
        if hover.is_some() {
            label(
                cx,
                p + Vec2::new(353., -27.),
                format!("{name}  {value:.2}"),
                TEXT,
            );
        }
        let text = if (65.0..90.).contains(&w) {
            format!("{name} {:.1}", value)
        } else if w < 90. {
            format!("{:+.0}", value)
        } else if hi > 1000. {
            format!("{name} {:.0}", value)
        } else {
            format!("{name} {:.2}", value)
        };
        label(cx, q, text, if hover.is_some() { GREEN } else { DIM });
        line(cx, q + Vec2::Y * 23., Vec2::X * w, 2., RULE);
        line(
            cx,
            q + Vec2::Y * 23.,
            Vec2::X * w * ((*value - lo) / (hi - lo)),
            2.,
            BLUE,
        );
        self.x += w + 10.;
        self.index += 1;
    }
}
fn parameters(
    cx: &mut PanelCx<'_>,
    p: Vec2,
    width: f32,
    ins: &mut Insert,
    drag: &mut Option<usize>,
) {
    let mut row = ControlsRow {
        cx,
        origin: p,
        x: 0.,
        index: 0,
        drag,
    };
    let mut slider =
        |name: &str, v: &mut f32, lo: f32, hi: f32, w: f32| row.slider(name, v, lo, hi, w);
    slider("Wet", &mut ins.wet, 0., 1., 100.);
    let t = &mut ins.tuning;
    let w = ((width - 110.)
        / if matches!(ins.effect, Compressor { .. }) {
            5.
        } else {
            3.
        }
        - 10.)
        .clamp(30., 180.);
    match &mut ins.effect {
        Reverb { decay } => {
            slider("Decay", decay, 0., 0.98, w);
            slider("Damp", &mut t.damping, 0., 0.99, w);
            slider("Room", &mut t.room_scale, 0.2, 1.35, w);
        }
        Delay { seconds, feedback } => {
            slider("Sec", seconds, 0.001, 2., w);
            slider("Feedback", feedback, 0., 0.98, w);
        }
        Chorus { rate } | Phaser { rate } => {
            slider("Hz", rate, 0.01, 15., w);
            slider("Depth", &mut t.depth, 0., 1., w);
        }
        Compressor {
            threshold_db,
            ratio,
        } => {
            slider("dB", threshold_db, -80., 0., w);
            slider("Ratio", ratio, 1., 100., w);
            slider("Atk ms", &mut t.attack_ms, 0.1, 100., w);
            slider("Rel ms", &mut t.release_ms, 1., 2000., w);
            slider("Gain", &mut t.makeup_db, -24., 24., w);
        }
        Limiter { ceiling_db } => {
            slider("dB", ceiling_db, -80., 0., w);
            slider("Rel ms", &mut t.release_ms, 1., 2000., w);
        }
        LowPass(hz) | HighPass(hz) | BandPass(hz) => {
            slider("Hz", hz, 10., 24000., w);
            slider("Q", &mut t.resonance, 0.1, 12., w);
        }
        Distortion { drive } => slider("Drive", drive, 1., 100., w),
        PitchShift { semitones } => slider("Semitones", semitones, -24., 24., w),
        Eq6(g) => {
            for (gain, band) in g.iter_mut().zip(["32", "100", "320", "1k", "3.2k", "10k"]) {
                slider(band, gain, -24., 24., (width - 110.) / 6. - 10.);
            }
        }
        Eq10(g) => {
            for (gain, band) in g.iter_mut().zip([
                "31", "63", "125", "250", "500", "1k", "2k", "4k", "8k", "16k",
            ]) {
                slider(band, gain, -24., 24., (width - 110.) / 10. - 10.);
            }
        }
    }
}
impl EditorPanel<PanelCx<'_>> for AudioDock {
    fn dock(&self) -> Dock {
        Dock::Bottom
    }
    fn unsaved(&self) -> bool {
        self.layout != self.saved || self.browser.unsaved()
    }
    fn save_resource(
        &mut self,
        s: &mut dyn SceneAdapter,
        h: &mut amper_edit::History,
    ) -> io::Result<()> {
        self.persist()?;
        self.browser.save_resource(s, h)
    }
    fn asset_grid_height(&self) -> Option<f32> {
        if self.open {
            None
        } else {
            self.browser.asset_grid_height()
        }
    }
    fn inspects_resource(&self) -> bool {
        !self.open && self.browser.inspects_resource()
    }
    fn extent(&self) -> f32 {
        if self.open {
            382.
        } else {
            self.browser.extent() + 30.
        }
    }
    fn show(&mut self, cx: &mut PanelCx<'_>, mut b: Bounds) {
        let p = Vec2::new(b.x, b.y);
        // The overlay paints panels after lines. Keep meter and fader ink above the background.
        if self.open {
            let rows = (b.height / 14.).ceil().max(1.) as usize;
            let step = b.height / rows as f32;
            for j in 0..rows {
                let y = (j as f32 + 0.5) * step;
                let background = if j < 2 || j >= rows.saturating_sub(4) {
                    [0.085, 0.113, 0.15, 1.]
                } else {
                    [0.055, 0.075, 0.105, 1.]
                };
                line(
                    cx,
                    p + Vec2::new(step * 0.5, y),
                    Vec2::X * (b.width - step),
                    step + 0.75,
                    background,
                );
            }
        } else {
            cx.frame.panels.push(Rect::new(p, Vec2::new(b.width, 30.)));
        }
        if button(
            cx,
            p + Vec2::new(5., 3.),
            70.,
            "Assets",
            if self.open { DIM } else { BLUE },
        ) {
            self.open = false;
            self.rename = None;
            *cx.focused = false;
            self.audio = None;
            return;
        }
        if button(
            cx,
            p + Vec2::new(78., 3.),
            68.,
            if self.layout == self.saved {
                "Audio"
            } else {
                "Audio *"
            },
            if self.open { BLUE } else { DIM },
        ) {
            self.open = true;
            return;
        }
        if self.open {
            self.draw(cx, b);
        } else {
            b.take(Dock::Bottom, 30.);
            b.y += 30.;
            self.browser.show(cx, b);
        }
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn bus_layout_roundtrip() {
        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path().join("mix.json");
        let mut layout = BusLayout::default();
        layout.0[3].effects = choices().into_iter().map(|(_, e)| Insert::new(e)).collect();
        layout.0[3].areas.push(amper_audio::Room::default());
        layout.0[3].send = Some("music".into());
        save(&path, &layout).unwrap();
        assert_eq!(load(&path).unwrap(), layout);
        layout.0[1].send = Some("ui".into());
        assert!(save(&path, &layout).is_err());
        assert!(load(&path).is_ok());
    }
}
