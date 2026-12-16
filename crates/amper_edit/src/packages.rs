//! Project dependencies. Opening a project never downloads or runs a plugin.
use serde::Deserialize;
use std::{
    collections::BTreeMap,
    fs, io,
    path::{Path, PathBuf},
    process::{Command, Stdio},
    time::Duration,
};

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Dependency {
    version: String,
    path: Option<PathBuf>,
    git: Option<String>,
    rev: Option<String>,
}

// API 1 wire types from amper_plugin. Keep the dependency direction
// plugin -> edit, so resolving metadata never loads the plugin host.
use crate::{Component, Value};
use std::collections::BTreeSet;
/// Supported plugin interface version.
pub const API: u32 = 1;
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
/// Plugin identity and compatibility requirements. Supply exactly one of `library` or `extensions`.
pub struct Manifest {
    /// Plugin identifier used in settings.
    pub name: String,
    /// Release version of this plugin.
    pub version: String,
    /// Semantic version requirement matched against the engine release, including ranges.
    pub engine: String,
    /// Required plugin interface version.
    pub api: u32,
    /// Path to the native plugin library when using executable extensions.
    pub library: Option<String>,
    /// Declarative contributions for packages without a native library.
    pub extensions: Option<Extensions>,
}
#[derive(Default, Deserialize, Clone)]
#[serde(default, deny_unknown_fields)]
/// Editor contributions declared in the manifest.
pub struct Extensions {
    /// Up to four panels added to the workspace.
    pub docks: Vec<Dock>,
    /// Up to 32 commands available to the editor.
    pub tools: Vec<Tool>,
    /// Up to 128 viewport overlays sharing a limit of 1024 line segments.
    pub gizmos: Vec<Gizmo>,
    /// Named templates for custom components.
    pub components: BTreeMap<String, Template>,
    /// Import handlers require a native plugin. Leave this set empty in declarative manifests.
    pub imports: BTreeSet<String>,
}
#[derive(Deserialize, Clone)]
#[serde(deny_unknown_fields)]
/// Initial state of a custom component.
pub struct Template {
    /// Symbol shown in the scene tree.
    pub icon: Icon,
    /// Default values for new instances.
    pub fields: Component,
}
#[derive(Deserialize, Clone, Copy)]
/// Hierarchy symbol for a component.
pub enum Icon {
    /// Geometry symbol.
    Mesh,
    /// Light source symbol.
    Light,
    /// Reusable scene symbol.
    Prefab,
    /// Generic scene node symbol.
    Entity,
}
#[derive(Deserialize, Clone)]
#[serde(deny_unknown_fields)]
/// Panel contributed by an extension.
pub struct Dock {
    /// Tab caption.
    pub title: String,
    /// Preferred docking region.
    pub side: Side,
    /// Body displayed inside the panel.
    pub text: String,
    #[serde(default)]
    /// Up to four buttons referencing tools by label.
    pub buttons: Vec<String>,
    #[serde(default)]
    /// Selection callbacks require a native plugin. Declarative docks must leave this false.
    pub on_selection: bool,
}
#[derive(Deserialize, Clone, Copy)]
/// Placement of a plugin panel.
pub enum Side {
    /// Dock beside the left edge.
    Left,
    /// Dock beside the right edge.
    Right,
    /// Dock below the viewport.
    Bottom,
}
#[derive(Deserialize, Clone)]
#[serde(deny_unknown_fields)]
/// Line overlay in the scene viewport.
pub struct Gizmo {
    /// Restrict the overlay to this component.
    pub component: Option<String>,
    /// Optional tool label to invoke on a pointer hit.
    pub click: Option<String>,
    /// Red, green, blue and alpha channels.
    pub color: [f32; 4],
    /// Pairs of endpoints in three dimensions.
    pub lines: Vec<[[f32; 3]; 2]>,
}
#[derive(Deserialize, Clone)]
#[serde(deny_unknown_fields)]
/// Editor command contributed by a plugin.
pub struct Tool {
    /// Name shown in the editor.
    pub label: String,
    /// Optional shortcut, unique across registered tools. Use F10 through F12 for registration,
    /// even though package inspection also accepts F9.
    pub shortcut: Option<String>,
    /// Component and field targeted by the command.
    pub property: Option<[String; 2]>,
    /// Set and Step require a property unique to this tool. Translate must omit the property.
    pub action: Action,
}
#[derive(Deserialize, Clone)]
/// Change performed by an editor tool.
pub enum Action {
    /// Invoke a command from a loaded native library. Declarative manifests reject this action.
    Native(
        /// Command exported by the native plugin.
        String,
    ),
    /// Move the target entity.
    Translate(
        /// Displacement on the three scene axes.
        [f32; 3],
    ),
    /// Replace the field's value with one of the same variant, keeping its metadata.
    Set(
        /// New typed property value.
        Value,
    ),
    /// Add a signed increment to a `Value::Number` field. This excludes `Value::Int`.
    Step(
        /// Signed change applied per invocation.
        f64,
    ),
}
#[derive(Debug)]
/// Reusable project content and its metadata.
pub struct Package {
    /// Base directory for package paths.
    pub root: PathBuf,
    /// Installed package release.
    pub version: semver::Version,
    /// Assets supplied by this package.
    pub assets: Option<PathBuf>,
    /// Reusable scene definitions.
    pub prefabs: Option<PathBuf>,
    /// Library supplied by this package.
    pub library: Option<PathBuf>,
    /// Path to the package build manifest.
    pub cargo_manifest: Option<PathBuf>,
}

fn dependencies(project: &Path) -> io::Result<BTreeMap<String, Dependency>> {
    match fs::read(project.with_file_name("packages.json")) {
        Ok(bytes) => Ok(serde_json::from_slice(&bytes)?),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(BTreeMap::new()),
        Err(e) => Err(e),
    }
}

fn inspect(root: &Path, name: &str, requirement: &str) -> io::Result<Package> {
    let root = root.canonicalize()?;
    let inside = |p: &Path| -> io::Result<PathBuf> {
        let file = root.join(p).canonicalize()?;
        if !file.starts_with(&root) {
            return Err(io::Error::other("Package member escapes root"));
        }
        Ok(file)
    };
    let manifest = inside(Path::new("plugin.json"))?;
    if manifest.metadata()?.len() > 1024 * 1024 {
        return Err(io::Error::other("Oversized plugin.json"));
    }
    let m: Manifest = serde_json::from_slice(&fs::read(manifest)?)?;
    let version = semver::Version::parse(&m.version).map_err(io::Error::other)?;
    let matches =
        |s: &str, v: &semver::Version| semver::VersionReq::parse(s).is_ok_and(|req| req.matches(v));
    let engine = semver::Version::parse(env!("CARGO_PKG_VERSION")).map_err(io::Error::other)?;
    if let Some(ext) = &m.extensions {
        let mut properties = BTreeSet::new();
        let mut shortcuts = BTreeSet::new();
        let missing = |label: &String| !ext.tools.iter().any(|t| &t.label == label);
        if !ext.imports.is_empty()
            || ext.docks.len() > 4
            || ext.tools.len() > 32
            || ext.gizmos.len() > 128
            || ext
                .docks
                .iter()
                .any(|d| d.on_selection || d.buttons.len() > 4 || d.buttons.iter().any(missing))
            || ext
                .gizmos
                .iter()
                .any(|g| g.click.as_ref().is_some_and(missing))
            || ext.gizmos.iter().map(|g| g.lines.len()).sum::<usize>() > 1024
            || ext.components.iter().any(|(k, t)| {
                k.is_empty()
                    || !k
                        .bytes()
                        .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_'))
                    || t.fields.values().any(|f| !f.valid())
            })
            || ext.tools.iter().any(|t| {
                t.label.is_empty()
                    || matches!(t.action, Action::Native(_))
                    || matches!(t.action, Action::Translate(_)) == t.property.is_some()
                    || t.property.as_ref().is_some_and(|p| !properties.insert(p))
                    || t.shortcut.as_ref().is_some_and(|s| {
                        !matches!(s.as_str(), "F9" | "F10" | "F11" | "F12") || !shortcuts.insert(s)
                    })
            })
        {
            return Err(io::Error::other(format!(
                "Invalid API 1 contributions in {name}"
            )));
        }
    }
    if m.name != name
        || m.api != API
        || m.library.is_some() == m.extensions.is_some()
        || !matches(&m.engine, &engine)
        || !matches(requirement, &version)
    {
        return Err(io::Error::other(format!(
            "Incompatible package {name} {version}, expected {requirement} for engine {engine} API 1"
        )));
    }
    let member = |p: &str, dir: bool| -> io::Result<Option<PathBuf>> {
        if !root.join(p).try_exists()? {
            return Ok(None);
        }
        let file = inside(Path::new(p))?;
        if if dir { !file.is_dir() } else { !file.is_file() } {
            return Err(io::Error::other("Wrong package member type"));
        }
        Ok(Some(file))
    };
    let library = m
        .library
        .as_deref()
        .map(Path::new)
        .map(inside)
        .transpose()?;
    if library.as_ref().is_some_and(|p| !p.is_file()) {
        return Err(io::Error::other("Invalid plugin library"));
    }
    Ok(Package {
        assets: member("assets", true)?,
        prefabs: member("prefabs", true)?,
        cargo_manifest: member("Cargo.toml", false)?,
        library,
        root,
        version,
    })
}

fn git(path: &Path, args: &[&str]) -> io::Result<()> {
    let mut child = Command::new("git")
        .current_dir(path)
        .env("GIT_TERMINAL_PROMPT", "0")
        .env("GIT_ALLOW_PROTOCOL", "https:file")
        .args(args)
        .stdin(Stdio::null())
        .spawn()?;
    for _ in 0..1200 {
        if let Some(status) = child.try_wait()? {
            return if status.success() {
                Ok(())
            } else {
                Err(io::Error::other(format!(
                    "git {} failed ({status})",
                    args[0]
                )))
            };
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    child.kill()?;
    for _ in 0..20 {
        if child.try_wait()?.is_some() {
            break;
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    Err(io::Error::new(
        io::ErrorKind::TimedOut,
        "Git package operation exceeded 60 seconds",
    ))
}

/// Resolve installed packages offline.
pub fn resolve(project: &Path) -> io::Result<BTreeMap<String, Package>> {
    load(project, false)
}
/// Explicitly install missing pinned dependencies before resolving.
pub fn install(project: &Path) -> io::Result<BTreeMap<String, Package>> {
    load(project, true)
}

fn load(project: &Path, fetch: bool) -> io::Result<BTreeMap<String, Package>> {
    let mut result = BTreeMap::new();
    for (name, dep) in dependencies(project)? {
        if name.is_empty()
            || !name
                .bytes()
                .all(|c| c.is_ascii_alphanumeric() || matches!(c, b'-' | b'_'))
        {
            return Err(io::Error::other("Invalid package name"));
        }
        let root = match (dep.path, dep.git, dep.rev) {
            (Some(path), None, None) => project.with_file_name(path),
            (None, Some(url), Some(rev))
                if rev.len() == 40
                    && rev.bytes().all(|c| c.is_ascii_hexdigit())
                    && (url.starts_with("https://") || url.starts_with("file://")) =>
            {
                let cache = project.with_file_name(".amper-packages").join(&rev);
                let dest = cache.join(&name);
                if fetch && !dest.try_exists()? {
                    fs::create_dir_all(&cache)?;
                    let temp = tempfile::tempdir_in(&cache)?;
                    git(temp.path(), &["init", "-q"])?;
                    git(
                        temp.path(),
                        &["fetch", "-q", "--depth=1", "--no-tags", &url, &rev],
                    )?;
                    git(temp.path(), &["checkout", "-q", "--detach", &rev])?;
                    inspect(temp.path(), &name, &dep.version)?;
                    let digest = tree_digest(temp.path(), &rev)?;
                    fs::write(temp.path().join(".git/amper-content"), digest)?;
                    fs::rename(temp.path(), &dest)?;
                }
                if !dest.is_dir() {
                    return Err(io::Error::other(format!(
                        "Install {name} with packages::install first"
                    )));
                }
                if !fs::read_to_string(dest.join(".git/HEAD"))?
                    .trim()
                    .eq_ignore_ascii_case(&rev)
                {
                    return Err(io::Error::other("Package revision changed"));
                }
                verify_cache(&dest, &rev)?;
                dest
            }
            _ => {
                return Err(io::Error::other(format!(
                    "Expected a path or HTTPS/file Git URL and full commit for {name}"
                )));
            }
        };
        let package = inspect(&root, &name, &dep.version)?;
        result.insert(name, package);
    }
    Ok(result)
}

#[test]
fn path_and_git_packages_share_metadata_and_work_offline() -> io::Result<()> {
    std::fs::create_dir_all(Path::new(env!("CARGO_MANIFEST_DIR")).join("../../.scratch"))?;
    let dir = tempfile::tempdir_in(Path::new(env!("CARGO_MANIFEST_DIR")).join("../../.scratch"))?;
    let source = dir.path().join("tools");
    fs::create_dir_all(source.join("assets"))?;
    fs::write(source.join("assets/icon"), "image")?;
    fs::write(source.join("Cargo.toml"), "[package]")?;
    fs::write(
        source.join("plugin.json"),
        r#"{"name":"tools","api":1,"version":"1.2.3","engine":">=0.2, <0.4","extensions":{}}"#,
    )?;
    let project = dir.path().join("project.json");
    fs::write(&project, r#"{"scene_roots":[]}"#)?;
    let deps = dir.path().join("packages.json");
    fs::write(&deps, r#"{"tools":{"version":"^1","path":"tools"}}"#)?;
    assert!(resolve(&project)?["tools"].cargo_manifest.is_some());
    assert_eq!(
        crate::project::EditorProject::load(&project)?
            .asset_roots
            .len(),
        1
    );
    fs::write(&deps, r#"{"tools":{"version":"^2","path":"tools"}}"#)?;
    assert!(resolve(&project).is_err());
    git(&source, &["init", "-q", "-b", "main"])?;
    git(&source, &["add", "."])?;
    git(
        &source,
        &[
            "-c",
            "user.name=test",
            "-c",
            "user.email=test@example.org",
            "commit",
            "-qm",
            "sample",
        ],
    )?;
    let rev = fs::read_to_string(source.join(".git/refs/heads/main"))?;
    fs::write(
        &deps,
        serde_json::to_vec(
            &serde_json::json!({"tools":{"version":"=1.2.3","git":format!("file://{}",source.display()),"rev":rev.trim()}}),
        )?,
    )?;
    assert!(resolve(&project).is_err());
    install(&project)?;
    fs::remove_dir_all(source)?;
    assert!(
        resolve(&project)?["tools"]
            .assets
            .as_ref()
            .unwrap()
            .join("icon")
            .is_file()
    );
    let assets = resolve(&project)?["tools"].assets.clone().unwrap();
    fs::write(assets.join("icon"), "changed")?;
    assert!(resolve(&project).is_err());
    Ok(())
}

fn tree_digest(root: &Path, rev: &str) -> io::Result<Vec<u8>> {
    use sha2::{Digest, Sha256};
    fn walk(dir: &Path, hash: &mut Sha256, root: bool) -> io::Result<()> {
        let mut files = fs::read_dir(dir)?.collect::<io::Result<Vec<_>>>()?;
        files.sort_by_key(|entry| entry.file_name());
        for entry in files {
            if root && entry.file_name() == ".git" {
                continue;
            }
            let ty = entry.file_type()?;
            if !ty.is_file() && !ty.is_dir() {
                return Err(io::Error::other("Unsupported package link"));
            }
            let name = entry.file_name();
            let bytes = name.as_encoded_bytes();
            hash.update((bytes.len() as u64).to_le_bytes());
            hash.update(bytes);
            hash.update([ty.is_dir() as u8]);
            if ty.is_dir() {
                walk(&entry.path(), hash, false)?;
            } else {
                hash.update(entry.metadata()?.len().to_le_bytes());
                use std::io::Read;
                let mut file = fs::File::open(entry.path())?;
                let mut buf = [0; 8192];
                for _ in 0..=entry.metadata()?.len() {
                    let n = file.read(&mut buf)?;
                    if n == 0 {
                        break;
                    }
                    hash.update(&buf[..n]);
                }
            }
        }
        hash.update(0_u64.to_le_bytes());
        Ok(())
    }
    let mut hash = Sha256::new();
    hash.update(rev.as_bytes());
    walk(root, &mut hash, true)?;
    Ok(hash.finalize().to_vec())
}
fn verify_cache(root: &Path, rev: &str) -> io::Result<()> {
    if tree_digest(root, rev)? != fs::read(root.join(".git/amper-content"))? {
        return Err(io::Error::other(format!(
            "Modified Git package {}. Move it aside and reinstall.",
            root.display()
        )));
    }
    Ok(())
}
