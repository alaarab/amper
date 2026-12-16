//! Manifest directories resolve relative to the project file.
use std::{
    collections::BTreeSet,
    io,
    path::{Path, PathBuf},
};
#[derive(serde::Deserialize, Debug)]
#[serde(deny_unknown_fields)]
/// Project directories used by the editor to discover scenes and resources.
pub struct EditorProject {
    /// Directories declared for finding editable scenes.
    pub scene_roots: Vec<PathBuf>,
    #[serde(default)]
    /// Asset search paths including resolved package assets on native hosts.
    pub asset_roots: Vec<PathBuf>,
    #[serde(default)]
    /// Prefab search directories including native package contributions.
    pub prefab_dirs: Vec<PathBuf>,
}

impl EditorProject {
    /// Reads the JSON manifest and resolves directories relative to its location.
    ///
    /// # Errors
    /// Fails on file, manifest or native package resolution errors.
    pub fn load(path: &Path) -> io::Result<Self> {
        let mut data: serde_json::Value = serde_json::from_slice(&std::fs::read(path)?)?;
        if let Some(fields) = data.as_object_mut() {
            fields.remove("editor_settings");
        }
        let mut project: Self = serde_json::from_value(data)?;
        let base = path.parent().unwrap_or(Path::new("."));
        for root in project
            .scene_roots
            .iter_mut()
            .chain(&mut project.asset_roots)
            .chain(&mut project.prefab_dirs)
        {
            *root = base.join(&*root);
        }
        #[cfg(not(target_arch = "wasm32"))]
        for package in crate::packages::resolve(path)?.into_values() {
            project.asset_roots.extend(package.assets);
            project.prefab_dirs.extend(package.prefabs);
        }
        Ok(project)
    }

    /// A relative path must identify exactly one file inside a declared root.
    pub fn scene(&self, name: &Path) -> io::Result<PathBuf> {
        if name.is_absolute() {
            return Err(io::Error::other("Expected a relative scene name"));
        }
        let mut paths = BTreeSet::new();
        for root in &self.scene_roots {
            let file = root.join(name);
            if file.is_file() {
                let path = file.canonicalize()?;
                if path.starts_with(root.canonicalize()?) {
                    paths.insert(path);
                }
            }
        }
        if paths.len() != 1 {
            return Err(io::Error::other(format!(
                "Expected one scene named {} inside scene_roots, found {}",
                name.display(),
                paths.len()
            )));
        }
        Ok(paths.into_iter().next().unwrap())
    }
}

#[cfg(all(test, not(target_arch = "wasm32")))]
#[test]
fn scene_resolution_requires_one_contained_file() -> io::Result<()> {
    let root = tempfile::tempdir()?;
    let path = root.path().join("project.json");
    std::fs::write(
        &path,
        r#"{"scene_roots":["a","a/.","b"],"asset_roots":["art"],"prefab_dirs":["props"]}"#,
    )?;
    let project = EditorProject::load(&path)?;
    assert_eq!(project.asset_roots, [root.path().join("art")]);
    assert_eq!(project.prefab_dirs, [root.path().join("props")]);
    let name = Path::new("room.json");
    let a = root.path().join("a");
    let b = root.path().join("b");
    std::fs::create_dir(&a)?;
    std::fs::create_dir(&b)?;
    std::fs::write(a.join(name), "{}")?;
    assert_eq!(project.scene(name)?, a.join(name).canonicalize()?);
    assert!(project.scene(&a.join(name)).is_err());
    assert!(project.scene(Path::new("../project.json")).is_err());
    #[cfg(unix)]
    {
        std::os::unix::fs::symlink(&path, a.join("escape"))?;
        assert!(project.scene(Path::new("escape")).is_err());
    }
    std::fs::write(b.join(name), "{}")?;
    assert!(project.scene(name).is_err());
    Ok(())
}
