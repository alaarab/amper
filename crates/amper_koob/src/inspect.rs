//! Inspect the running World without retaining any of its values.
use crate::{Rules, Script, Value};
use amper_edit::rules::{Problem, Snapshot, Version};
use std::path::{Path, PathBuf};

pub(super) struct Reload {
    pub(super) folder: Option<PathBuf>,
    /// What is wrong in the files as they are now. `Rules::poll` says it only once.
    problems: Vec<Problem>,
}

impl Reload {
    pub(super) fn new(folder: Option<&Path>) -> Self {
        Self {
            folder: folder.map(Path::to_owned),
            problems: vec![],
        }
    }

    pub(super) fn record<T>(&mut self, result: &Result<Option<T>, String>) {
        match result {
            // With no change, the files are the ones that run.
            Ok(_) => self.problems.clear(),
            Err(error) => {
                let folder = self.folder.as_deref().unwrap_or(Path::new(""));
                self.problems = error
                    .lines()
                    .filter_map(|line| {
                        let (path, rest) = line.split_once(".koob:")?;
                        let (number, text) = rest.split_once(':')?;
                        let path = PathBuf::from(format!("{path}.koob"));
                        // An imported file elsewhere keeps its whole path. The folder can have
                        // one of the same name.
                        let whole = || std::path::absolute(&path).unwrap_or_else(|_| path.clone());
                        let file = path
                            .strip_prefix(folder)
                            .map_or_else(|_| whole(), Path::to_owned);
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
        let version = if self.reload.folder.is_none() {
            Version::BuiltIn
        } else if self.reload.problems.is_empty() {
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
            problems: self.reload.problems.clone(),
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

#[test]
fn a_mistake_outside_of_the_folder_keeps_its_whole_path() {
    let whole = std::path::absolute("shared/points.koob").unwrap();
    let whole = whole.to_string_lossy().replace('\\', "/");
    for folder in ["rules", "./rules", "x/../rules"] {
        let mut reload = Reload::new(Some(Path::new(folder)));
        let error = format!("shared/points.koob:1: one\n{folder}/points.koob:2: two\n2 errors");
        reload.record::<()>(&Err(error));
        let places: Vec<_> = reload
            .problems
            .into_iter()
            .map(|p| p.location.unwrap())
            .collect();
        assert_eq!(
            places,
            [(whole.clone(), 1), ("points.koob".into(), 2)],
            "{folder}"
        );
    }
}
