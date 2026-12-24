//! Desktop project library. Only explicitly opening a scene starts the editor.
#![allow(clippy::disallowed_methods, reason = "outside simulation")]
use amper_edit::{JsonScene, project::EditorProject};
use serde::{Deserialize, Serialize};
use std::{
    fs, io,
    path::{Path, PathBuf},
};
pub mod create;
mod thumbnail;
mod ui;
pub use ui::run;

#[derive(Clone, Serialize, Deserialize)]
struct Project {
    root: PathBuf,
    name: String,
    scene: PathBuf,
    template: String,
    favorite: bool,
}
impl Project {
    fn read(root: &Path) -> io::Result<Self> {
        let root = root.canonicalize()?;
        let project = EditorProject::load(&root.join("project.json"))?;
        let scene = Self::first_scene(&project)?;
        let meta: serde_json::Value = fs::read(root.join("starter.json"))
            .ok()
            .and_then(|s| serde_json::from_slice(&s).ok())
            .unwrap_or_default();
        let name = meta["name"].as_str().map(String::from).unwrap_or_else(|| {
            root.file_name()
                .unwrap_or_default()
                .to_string_lossy()
                .into_owned()
        });
        Ok(Self {
            root,
            name,
            scene,
            template: meta["template"].as_str().unwrap_or("project").into(),
            favorite: false,
        })
    }
    fn first_scene(project: &EditorProject) -> io::Result<PathBuf> {
        let main = Path::new("main.json");
        if project
            .scene(main)
            .and_then(JsonScene::load_checked)
            .is_ok()
        {
            return Ok(main.to_owned());
        }
        let mut names = Vec::new();
        for folder in &project.scene_roots {
            walk(folder, |path| {
                if path.extension().is_some_and(|e| e == "json")
                    && let Ok(name) = path.strip_prefix(folder)
                {
                    names.push(name.to_owned())
                }
            });
        }
        names.sort();
        names
            .into_iter()
            .find(|name| {
                project
                    .scene(name)
                    .and_then(JsonScene::load_checked)
                    .is_ok()
            })
            .ok_or_else(|| io::Error::other("No valid scene in the project's scene roots"))
    }
    fn open(&mut self) -> io::Result<()> {
        self.scene = Self::read(&self.root)?.scene;
        create::link_engine(&self.root)?;
        let manifest = self.root.join("project.json");
        JsonScene::load_checked(EditorProject::load(&manifest)?.scene(&self.scene)?)?;
        std::process::Command::new(std::env::current_exe()?)
            .arg("editor")
            .arg(manifest)
            .arg(&self.scene)
            .spawn()?;
        Ok(())
    }
}

fn walk(folder: &Path, mut visit: impl FnMut(&Path)) {
    let mut stack = vec![folder.to_owned()];
    while let Some(dir) = stack.pop() {
        let Ok(entries) = fs::read_dir(dir) else {
            continue;
        };
        for entry in entries.flatten() {
            let Ok(kind) = entry.file_type() else {
                continue;
            };
            if kind.is_dir() {
                let name = entry.file_name();
                if !name.to_string_lossy().starts_with('.')
                    && name != "target"
                    && name != "node_modules"
                {
                    stack.push(entry.path())
                }
            } else if kind.is_file() {
                visit(&entry.path())
            }
        }
    }
}

#[derive(Default, Serialize, Deserialize, Clone)]
struct Library {
    projects: Vec<Project>,
    folder: String,
    tier: String,
    alphabetical: bool,
    #[serde(skip)]
    original: Option<Vec<u8>>,
    #[serde(skip)]
    explicit_add: Option<PathBuf>,
    #[serde(skip)]
    recovery: String,
}
impl Library {
    fn path() -> io::Result<PathBuf> {
        let config = std::env::var_os("XDG_CONFIG_HOME")
            .or_else(|| std::env::var_os("APPDATA"))
            .map(PathBuf::from)
            .or_else(|| std::env::home_dir().map(|p| p.join(".config")))
            .ok_or_else(|| io::Error::other("Missing home folder"))?;
        Ok(config.join("amper/projects.json"))
    }
    fn load() -> io::Result<Self> {
        Self::read_from(&Self::path()?)
    }
    fn read_from(path: &Path) -> io::Result<Self> {
        let mut lib = Self {
            folder: std::env::current_dir()?.display().to_string(),
            tier: "medium".into(),
            ..Default::default()
        };
        let bytes = match fs::read(path) {
            Ok(bytes) => bytes,
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(lib),
            Err(e) => return Err(e),
        };
        match serde_json::from_slice(&bytes) {
            Ok(saved) => lib = saved,
            Err(_) => {
                let backup = tempfile::Builder::new()
                    .prefix("projects-damaged-")
                    .suffix(".json")
                    .tempfile_in(path.parent().unwrap())?;
                fs::write(backup.path(), &bytes)?;
                let (_, file) = backup.keep()?;
                lib.recovery = format!(
                    "Could not read the library. Original saved at {}. Import or scan to rebuild.",
                    file.display()
                );
            }
        }
        lib.original = Some(bytes);
        Ok(lib)
    }
    fn save(&mut self) -> io::Result<()> {
        self.write_to(&Self::path()?)
    }
    fn write_to(&mut self, path: &Path) -> io::Result<()> {
        let dir = path.parent().unwrap();
        fs::create_dir_all(dir)?;
        let lock = fs::File::options()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .open(path.with_extension("lock"))?;
        // A write takes milliseconds, and a program started meanwhile can hold a released lock until it runs.
        let start = std::time::Instant::now();
        while let Err(e) = lock.try_lock() {
            if let fs::TryLockError::Error(e) = e {
                return Err(e);
            }
            if start.elapsed() > std::time::Duration::from_secs(1) {
                return Err(io::Error::other("Library busy. Retry the change."));
            }
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        let current = match fs::read(path) {
            Ok(bytes) => Some(bytes),
            Err(e) if e.kind() == io::ErrorKind::NotFound => None,
            Err(e) => return Err(e),
        };
        if self.original != current {
            // Replay local changes on the latest library. Preserve independent CLI additions.
            let base: Self = self
                .original
                .as_deref()
                .and_then(|v| serde_json::from_slice(v).ok())
                .unwrap_or_default();
            let mut latest = Self::read_from(path)?;
            if !latest.recovery.is_empty() {
                return Err(io::Error::other(latest.recovery));
            }
            for old in &base.projects {
                if !self.projects.iter().any(|p| p.root == old.root) {
                    latest.projects.retain(|p| p.root != old.root)
                }
            }
            for p in self.projects.iter_mut() {
                if let Some(old) = base.projects.iter().find(|o| o.root == p.root)
                    && let Some(other) = latest.projects.iter().find(|o| o.root == p.root)
                {
                    if p.favorite == old.favorite {
                        p.favorite = other.favorite
                    }
                    if p.name == old.name {
                        p.name = other.name.clone()
                    }
                }
            }
            self.projects.retain(|p| {
                self.explicit_add.as_ref() == Some(&p.root)
                    || !base.projects.iter().any(|o| o.root == p.root)
                    || latest.projects.iter().any(|o| o.root == p.root)
            });
            for p in latest.projects {
                if !self.projects.iter().any(|o| o.root == p.root) {
                    self.projects.push(p)
                }
            }
            if self.folder == base.folder {
                self.folder = latest.folder
            }
            if self.tier == base.tier {
                self.tier = latest.tier
            }
            if self.alphabetical == base.alphabetical {
                self.alphabetical = latest.alphabetical
            }
        }
        let tmp = tempfile::NamedTempFile::new_in(dir)?;
        let bytes = serde_json::to_vec_pretty(self)?;
        fs::write(tmp.path(), &bytes)?;
        tmp.persist(path)?;
        self.explicit_add = None;
        self.original = Some(bytes);
        Ok(())
    }
    fn add(&mut self, mut p: Project) {
        self.explicit_add = Some(p.root.clone());
        if let Some(i) = self.projects.iter().position(|old| old.root == p.root) {
            let old = self.projects.remove(i);
            p.favorite = old.favorite;
            p.name = old.name;
        }
        self.projects.insert(0, p);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn creation_preserves_existing_files_and_rejects_traversal() -> io::Result<()> {
        let dir = tempfile::tempdir()?;
        for name in ["", "..", "../other", "a/b", "a\\b", "."] {
            assert!(create::create(dir.path(), name, "blank", "low").is_err());
        }
        let p = create::create(dir.path(), "New project", "blank", "high")?;
        assert!(create::create(dir.path(), "New project", "top-down", "medium").is_err());
        assert_eq!(Project::read(&p.root)?.template, "blank");
        assert!(fs::read_to_string(p.root.join("src/main.rs"))?.contains("high"));
        Ok(())
    }
    #[test]
    fn reimport_preserves_alias_and_favorite_and_removal_keeps_files() -> io::Result<()> {
        let dir = tempfile::tempdir()?;
        let mut library = Library::default();
        let mut p = create::create(dir.path(), "game", "third-person", "medium")?;
        p.name = "alias".into();
        p.favorite = true;
        library.add(p.clone());
        library.add(Project::read(&p.root.join("."))?);
        assert_eq!(library.projects.len(), 1);
        assert_eq!(library.projects[0].name, "alias");
        assert!(library.projects[0].favorite);
        library.projects.remove(0);
        assert!(p.root.join("project.json").exists());
        Ok(())
    }
    #[test]
    fn discovers_nested_scenes_and_ignores_invalid_documents() -> io::Result<()> {
        let dir = tempfile::tempdir()?;
        let p = create::create(dir.path(), "game", "top-down", "low")?;
        let scenes = p.root.join("scenes");
        fs::create_dir(scenes.join("levels"))?;
        fs::rename(scenes.join("main.json"), scenes.join("levels/one.json"))?;
        fs::write(scenes.join("main.json"), "broken")?;
        assert_eq!(Project::read(&p.root)?.scene, Path::new("levels/one.json"));
        Ok(())
    }
}

#[cfg(test)]
#[test]
fn concurrent_additions_and_corrupt_library_recovery() -> io::Result<()> {
    let tmp = tempfile::tempdir()?;
    let path = tmp.path().join("projects.json");
    let mut a = Library::read_from(&path)?;
    let mut b = a.clone();
    a.add(create::create(tmp.path(), "a", "blank", "low")?);
    b.add(create::create(tmp.path(), "b", "blank", "low")?);
    a.write_to(&path)?;
    b.write_to(&path)?;
    assert_eq!(Library::read_from(&path)?.projects.len(), 2);
    fs::write(&path, "broken")?;
    let mut recovered = Library::read_from(&path)?;
    assert!(!recovered.recovery.is_empty());
    assert_eq!(fs::read_to_string(&path)?, "broken");
    recovered.write_to(&path)?;
    assert!(Library::read_from(&path)?.recovery.is_empty());
    Ok(())
}

#[cfg(test)]
#[test]
fn explicit_reimport_after_concurrent_removal_preserves_identity() -> io::Result<()> {
    let temp = tempfile::tempdir()?;
    let path = temp.path().join("library.json");
    let mut a = Library::read_from(&path)?;
    let p = create::create(temp.path(), "target", "blank", "low")?;
    a.add(p.clone());
    a.write_to(&path)?;
    let mut b = Library::read_from(&path)?;
    a.projects.clear();
    a.add(create::create(temp.path(), "other", "blank", "low")?);
    a.write_to(&path)?;
    b.add(p.clone());
    b.write_to(&path)?;
    assert_eq!(b.projects[0].root, p.root);
    assert_eq!(b.projects.len(), 2);
    Ok(())
}
