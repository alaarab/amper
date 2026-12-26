//! Inspect the running World without retaining any of its values.
use crate::{Rules, Script, Value};
use amper_edit::rules::{Problem, Snapshot, Version};
use std::path::{Path, PathBuf};

pub(super) struct Reload {
    folder: Option<PathBuf>,
    /// What was wrong in the last files that Koob compiled.
    problems: Vec<Problem>,
    /// Why Koob couldn't look for changes in the last poll.
    unread: Option<Problem>,
}

/// Whether every file in the folder can be found, as Koob does before it compiles.
fn found(path: &Path) -> std::io::Result<()> {
    if !path.is_dir() {
        return path.metadata().map(drop);
    }
    for entry in std::fs::read_dir(path)? {
        let entry = entry?;
        let path = entry.path();
        if entry.file_type()?.is_dir() || path.extension().is_some_and(|e| e == "koob") {
            found(&path)?;
        }
    }
    Ok(())
}

impl Reload {
    pub(super) fn new(folder: Option<&Path>) -> Self {
        Self {
            folder: folder.map(Path::to_owned),
            problems: vec![],
            unread: None,
        }
    }

    pub(super) fn record<T>(&mut self, result: &Result<Option<T>, String>) {
        match result {
            // An unchanged poll after a failed save still runs the previous rules.
            Ok(None) => self.unread = None,
            Ok(Some(_)) => {
                self.problems.clear();
                self.unread = None;
            }
            Err(error) => {
                let folder = self.folder.as_deref().unwrap_or(Path::new(""));
                if found(folder).is_err() {
                    self.unread = Some(Problem {
                        location: None,
                        message: error.clone(),
                    });
                    return;
                }
                self.unread = None;
                self.problems = error
                    .lines()
                    .filter_map(|line| {
                        let (path, rest) = line.split_once(".koob:")?;
                        let (number, text) = rest.split_once(':')?;
                        let path = PathBuf::from(format!("{path}.koob"));
                        let file = path
                            .strip_prefix(folder)
                            .unwrap_or_else(|_| Path::new(path.file_name().unwrap_or_default()));
                        Some(Problem {
                            location: Some((
                                file.to_string_lossy().replace('\\', "/"),
                                number.parse().ok()?,
                            )),
                            message: text.trim().into(),
                        })
                    })
                    .collect();
                if self.problems.is_empty() {
                    self.problems.push(Problem {
                        location: None,
                        message: error.clone(),
                    });
                }
            }
        }
    }
}

impl Rules {
    /// A read-only snapshot for the editor. Call from the game's `debug_rules` hook.
    pub fn inspect(&self) -> Snapshot {
        let unread = self.reload.unread.iter();
        let problems: Vec<_> = unread.chain(&self.reload.problems).cloned().collect();
        let version = if self.reload.folder.is_none() {
            Version::BuiltIn
        } else if problems.is_empty() {
            Version::Live
        } else {
            Version::Previous
        };
        let world = self
            .script
            .fields("World")
            .unwrap_or_default()
            .into_iter()
            .filter_map(|(key, _)| {
                let value = self.world.get(&key).ok()?;
                Some((key, preview(&self.script, value, 0)))
            })
            .collect();
        Snapshot {
            version,
            problems,
            world,
        }
    }
}

// Don't expand an entire scene or table to display one line.
fn preview(script: &Script, value: Value, depth: usize) -> String {
    let Value::Object(object) = value else {
        return match value {
            Value::Text(text) if text.len() > 120 => {
                format!("{:?}…", &text[..text.floor_char_boundary(120)])
            }
            _ => format!("{value:?}"),
        };
    };
    let kind = object.type_name();
    if !object.case().is_empty() {
        return object.case().to_owned();
    }
    let fields = script.fields(&kind);
    if depth >= 2 {
        return if fields.is_some() {
            kind
        } else {
            format!("{} items", object.len())
        };
    }
    let child = |path: &str| {
        object
            .get(path)
            .map(|v| preview(script, v, depth + 1))
            .unwrap_or_default()
    };
    let text = if let Some(fields) = fields {
        let mut parts = fields
            .iter()
            .take(4)
            .map(|(name, _)| format!("{name} = {}", child(name)))
            .collect::<Vec<_>>();
        if fields.len() > parts.len() {
            parts.push("…".into());
        }
        format!("{{{}}}", parts.join(", "))
    } else {
        let list = kind.ends_with("[]");
        let mut parts = (0..object.len().min(3))
            .map(|i| {
                if list {
                    child(&i.to_string())
                } else {
                    format!(
                        "{} = {}",
                        child(&format!("keys.{i}")),
                        child(&format!("values.{i}"))
                    )
                }
            })
            .collect::<Vec<_>>();
        if object.len() > parts.len() {
            parts.push("…".into());
        }
        if list {
            format!("[{}]", parts.join(", "))
        } else {
            format!("{{{}}}", parts.join(", "))
        }
    };
    if text.len() > 240 {
        format!("{}…", &text[..text.floor_char_boundary(240)])
    } else {
        text
    }
}
