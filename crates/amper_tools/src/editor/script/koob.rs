//! Read-only source and the last inspection from the game.
use super::*;
use amper_edit::rules::{Problem, Snapshot, Version};
use std::{collections::BTreeMap, time::Instant};

#[derive(Default)]
pub(super) struct Panel {
    files: BTreeMap<String, PathBuf>,
    name: String,
    source: String,
    top: usize,
    column: usize,
    field: usize,
    last_error: Option<usize>,
    pub(super) scan: Option<Instant>,
}

fn files(root: &Path, nested: bool) -> BTreeMap<String, PathBuf> {
    let mut pending = vec![root.to_owned()];
    let mut result = BTreeMap::new();
    for _ in 0..1024 {
        let Some(dir) = pending.pop() else { break };
        if dir.is_symlink() {
            continue;
        }
        let Ok(entries) = std::fs::read_dir(dir) else {
            continue;
        };
        for entry in entries.flatten().take(1024) {
            let path = entry.path();
            let Ok(kind) = entry.file_type() else {
                continue;
            };
            if nested && kind.is_dir() {
                pending.push(path);
            } else if kind.is_file()
                && path.extension().is_some_and(|e| e == "koob")
                && entry.file_name() != "amper.koob"
                && let Ok(name) = path.strip_prefix(root)
            {
                result.insert(name.to_string_lossy().replace('\\', "/"), path);
            }
        }
    }
    result
}

impl Panel {
    pub(super) fn open(script: &Script) -> Option<Self> {
        let mut panel = Self::default();
        panel.refresh(&script.main, &script.open);
        (!panel.files.is_empty()
            || script.open.connected.get()
            || script.open.rules.borrow().is_some())
        .then_some(panel)
    }

    pub(super) fn refresh(&mut self, main: &Path, open: &PreviewState) {
        if self
            .scan
            .is_some_and(|t| t.elapsed() < Duration::from_millis(250))
        {
            return;
        }
        self.scan = Some(Instant::now());
        let scene = main.parent().unwrap_or(Path::new("."));
        let project = open.project.get().map_or(scene, PathBuf::as_path);
        self.files = files(&project.join("rules"), true);
        if self.files.is_empty() && scene != project {
            self.files = files(&scene.join("rules"), true);
        }
        if self.files.is_empty() {
            self.files = files(scene, false);
        }
        if !self.files.contains_key(&self.name) {
            self.name = self.files.keys().next().cloned().unwrap_or_default();
            self.last_error = None;
            self.top = 0;
            self.column = 0;
        }
        self.load();
    }

    fn load(&mut self) {
        self.source = self.files.get(&self.name).map_or_else(String::new, |p| {
            read(p)
                .map(|text| text.unwrap_or_default())
                .unwrap_or_else(|e| e.to_string())
        });
    }

    pub(super) fn next(&mut self) -> bool {
        let Some(name) = self.files.keys().find(|n| *n > &self.name) else {
            return false;
        };
        self.name.clone_from(name);
        self.top = 0;
        self.column = 0;
        self.last_error = None;
        self.load();
        true
    }

    pub(super) fn scroll(&mut self, code: KeyCode) {
        match code {
            ArrowUp => self.top = self.top.saturating_sub(1),
            ArrowDown => self.top += 1,
            ArrowLeft => self.column = self.column.saturating_sub(4),
            ArrowRight => self.column += 4,
            PageUp => self.field = self.field.saturating_sub(4),
            PageDown => self.field += 4,
            _ => {}
        }
    }

    pub(super) fn show(&mut self, cx: &mut PanelCx<'_>, b: Bounds, snapshot: Option<&Snapshot>) {
        let origin = Vec2::new(b.x, b.y);
        cx.frame
            .panels
            .push(Rect::new(origin, Vec2::new(b.width, b.height)));
        let cyan = [0.31, 0.83, 1., 1.];
        let red = [1., 0.47, 0.44, 1.];
        let white = [0.91, 0.92, 1., 1.];
        let split = b.width * 0.65;
        let rows = ((b.height - 108.) / 21.).max(1.) as usize;
        let world = snapshot.map_or(&[][..], |s| s.world.as_slice());
        let errors = snapshot.map_or(&[][..], |s| s.problems.as_slice());
        let here = |p: &Problem| {
            p.location
                .as_ref()
                .filter(|(file, _)| file == &self.name)
                .map(|(_, line)| *line)
        };
        let error = errors.iter().find_map(here);
        if error != self.last_error {
            if let Some(line) = error {
                self.top = line.saturating_sub(3);
                self.column = 0;
            }
            self.last_error = error;
        }
        if cx.wheel != 0. {
            let offset = if cx.cursor.is_some_and(|pt| pt.x >= b.x + split) {
                &mut self.field
            } else {
                &mut self.top
            };
            *offset = offset.saturating_add_signed(if cx.wheel > 0. { -3 } else { 3 });
        }
        self.field = self.field.min(world.len().saturating_sub(rows));
        self.top = self
            .top
            .min(self.source.lines().count().saturating_sub(rows));
        let mut label = |x, y, s: &str, color| {
            cx.frame.labels.push((
                origin + Vec2::new(x, y),
                s.chars().take(((b.width - x) / 10.) as usize).collect(),
                color,
            ));
        };
        let mode = match snapshot.map(|s| s.version) {
            Some(Version::Live) => "Live",
            Some(Version::BuiltIn) => "Built in",
            Some(Version::Previous) => "Previous rules • reload failed",
            None => "No game data",
        };
        label(
            12.,
            6.,
            &format!("Koob   {mode}   No stepping   F6 Next   Esc Back"),
            cyan,
        );
        let mut names = if self.name.is_empty() {
            "No local rule files".into()
        } else {
            format!("[{}]", self.name)
        };
        for name in self.files.keys().filter(|n| **n != self.name) {
            if names.len() > (split / 8.) as usize {
                break;
            }
            names.push_str("   ");
            names.push_str(name);
        }
        let fit = |text: &str| {
            text.chars()
                .take(((split - 24.) / 10.) as usize)
                .collect::<String>()
        };
        label(12., 30., &fit(&names), white);
        label(split, 30., "World   PgUp / PgDn", cyan);
        for (i, (key, value)) in world.iter().skip(self.field).take(rows).enumerate() {
            label(
                split,
                56. + i as f32 * 21.,
                &format!("{key} = {value}"),
                white,
            );
        }
        for (i, body) in self.source.lines().enumerate().skip(self.top).take(rows) {
            let bad = errors.iter().any(|p| here(p) == Some(i + 1));
            let mark = if bad { '!' } else { ' ' };
            let body = body
                .chars()
                .skip(self.column)
                .take((split / 10.) as usize)
                .collect::<String>();
            cx.frame.code.push((
                origin + Vec2::new(12., 56. + (i - self.top) as f32 * 21.),
                fit(&format!("{mark}{:>4}  {body}", i + 1)),
                if bad { red } else { white },
            ));
        }
        if let Some(p) = errors
            .iter()
            .find(|p| here(p).is_some_and(|line| (self.top + 1..=self.top + rows).contains(&line)))
            .or(errors.first())
        {
            let prefix = p
                .location
                .as_ref()
                .map_or_else(String::new, |(file, line)| format!("{file}:{line}  "));
            label(12., b.height - 34., &format!("{prefix}{}", p.message), red);
        } else {
            label(
                12.,
                b.height - 34.,
                "Read only   Edit the files on disk. The game polls for changes.",
                cyan,
            );
        }
    }
}
