//! Read-only source and the last inspection from the game.
use super::*;
use amper_edit::rules::{Problem, Version};
use std::{collections::BTreeMap, time::Instant};

#[derive(Default)]
pub(super) struct Panel {
    files: BTreeMap<String, PathBuf>,
    name: String,
    source: String,
    /// Why there is no source.
    unread: String,
    /// A folder had more in it than `files` looks at.
    cut: bool,
    top: usize,
    column: usize,
    field: usize,
    last_error: Option<usize>,
    pub(super) scan: Option<Instant>,
}

/// Koob has no limit. This one is for the editor, which reads the file again and again.
const LARGEST: u64 = 4 << 20;
const ENTRIES: usize = 1024;

/// The files that Koob loads, and whether there are more.
fn files(root: &Path, nested: bool) -> (BTreeMap<String, PathBuf>, bool) {
    let mut pending = vec![root.to_owned()];
    let mut result = BTreeMap::new();
    let mut cut = false;
    for _ in 0..ENTRIES {
        let Some(dir) = pending.pop() else { break };
        let Ok(entries) = std::fs::read_dir(dir) else {
            continue;
        };
        for (i, entry) in entries.flatten().enumerate() {
            if i == ENTRIES {
                cut = true;
                break;
            }
            let path = entry.path();
            // This doesn't follow links, so none can lead back. The root itself may be one.
            let Ok(kind) = entry.file_type() else {
                continue;
            };
            if nested && kind.is_dir() {
                pending.push(path);
            } else if (kind.is_file() || kind.is_symlink() && path.is_file())
                && path.extension().is_some_and(|e| e == "koob")
                && entry.file_name() != "amper.koob"
                && let Ok(name) = path.strip_prefix(root)
            {
                result.insert(name.to_string_lossy().replace('\\', "/"), path);
            }
        }
    }
    (result, cut || !pending.is_empty())
}

impl Panel {
    pub(super) fn open(script: &Script) -> Option<Self> {
        let mut panel = Self::default();
        panel.refresh(&script.main, &script.open);
        (!panel.files.is_empty() || script.open.rules.borrow().is_some()).then_some(panel)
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
        (self.files, self.cut) = files(&project.join("rules"), true);
        // What one folder left out is still missing if the files come from the next.
        for (root, nested) in [(scene.join("rules"), true), (scene.to_owned(), false)] {
            if self.files.is_empty() && !(nested && scene == project) {
                let (files, cut) = files(&root, nested);
                self.files = files;
                self.cut |= cut;
            }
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
        self.source.clear();
        self.unread.clear();
        let Some(path) = self.files.get(&self.name) else {
            return;
        };
        let read = || {
            if path.metadata()?.len() > LARGEST {
                let error = "This file is over 4 MiB, too large to show. The game still loads it.";
                return Err(io::Error::other(error));
            }
            std::fs::read_to_string(path)
        };
        match read() {
            Ok(text) => self.source = text,
            Err(e) => self.unread = e.to_string(),
        }
    }

    #[cfg(test)]
    pub(super) fn name(&self) -> &str {
        &self.name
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

    pub(super) fn show(&mut self, cx: &mut PanelCx<'_>, b: Bounds, open: &PreviewState) {
        let snapshot = open.rules.borrow();
        let snapshot = snapshot.as_ref();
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
        let held = if open.held.get() {
            " • paused, nothing reloads until it goes on"
        } else {
            ""
        };
        label(
            12.,
            6.,
            &format!("Koob   {mode}{held}   No stepping   F6 Next   Esc Back"),
            cyan,
        );
        let mut names = if self.name.is_empty() {
            "No local rule files".into()
        } else {
            format!("[{}]", self.name)
        };
        if self.cut {
            names = format!("Not all files: over {ENTRIES} entries   {names}");
        }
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
        if !self.unread.is_empty() {
            label(12., 56., &fit(&self.unread), red);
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
        } else if let Some(trouble) = &*open.trouble.borrow() {
            label(12., b.height - 34., &format!("No rules: {trouble}"), red);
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
