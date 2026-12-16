//! Project-local editor extensions. Only owned data crosses the helper boundary.
use amper_edit::{Component, History, SceneAdapter, Value};
use serde::Deserialize;
use sha2::{Digest, Sha256};
use std::sync::Arc;
use std::{
    collections::{BTreeMap, BTreeSet},
    fs,
    io::{self, Error, Result},
    path::{Path, PathBuf},
    process::Command,
    time::Duration,
};

pub mod imports;
mod transaction;
pub use transaction::*;
pub const API: u32 = 1;
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Manifest {
    pub name: String,
    pub version: String,
    pub engine: String,
    pub api: u32,
    pub library: Option<String>,
    pub extensions: Option<Extensions>,
}
#[derive(Default, Deserialize, Clone)]
#[serde(default, deny_unknown_fields)]
pub struct Extensions {
    pub widgets: Vec<WidgetSpec>,
    pub docks: Vec<Dock>,
    pub tools: Vec<Tool>,
    pub gizmos: Vec<Gizmo>,
    pub components: BTreeMap<String, Template>,
    pub import_options: bool,
    pub options: BTreeMap<String, Vec<String>>,
    pub imports: BTreeSet<String>,
}
#[derive(Deserialize, Clone)]
#[serde(deny_unknown_fields)]
pub struct WidgetSpec {
    pub script: Option<String>,
    pub name: String,
    pub side: Side,
    pub extent: f32,
    pub property: Option<[String; 2]>,
    pub action: Option<String>,
}
#[derive(Deserialize, Clone)]
#[serde(deny_unknown_fields)]
pub struct Template {
    pub icon: Icon,
    pub fields: Component,
}
#[derive(Deserialize, Clone, Copy)]
pub enum Icon {
    Mesh,
    Light,
    Prefab,
    Entity,
}
#[derive(Deserialize, Clone)]
#[serde(deny_unknown_fields)]
pub struct Dock {
    pub title: String,
    pub side: Side,
    pub text: String,
    #[serde(default)]
    pub buttons: Vec<String>,
    #[serde(default)]
    pub on_selection: bool,
}
#[derive(Deserialize, Clone, Copy)]
pub enum Side {
    Left,
    Right,
    Bottom,
}
#[derive(Deserialize, Clone)]
#[serde(deny_unknown_fields)]
pub struct Handle {
    pub id: String,
    pub segment: usize,
    pub property: [String; 2],
    #[serde(default)]
    pub secondary: bool,
}
#[derive(Deserialize, Clone)]
#[serde(deny_unknown_fields)]
pub struct Gizmo {
    #[serde(default)]
    pub handles: Vec<Handle>,
    pub component: Option<String>,
    pub click: Option<String>,
    pub handle: Option<[String; 2]>,
    pub color: [f32; 4],
    pub lines: Vec<[[f32; 3]; 2]>,
}
#[derive(Deserialize, Clone)]
#[serde(deny_unknown_fields)]
pub struct Tool {
    pub label: String,
    pub shortcut: Option<String>,
    pub property: Option<[String; 2]>,
    pub action: Action,
}
#[derive(Deserialize, Clone)]
pub enum Action {
    Native(String),
    Script(String),
    Transaction(String),
    #[serde(skip)]
    Scene(String, Arc<Snapshot>),
    #[serde(skip)]
    Bound(String, Arc<Snapshot>),
    Translate([f32; 3]),
    Set(Value),
    Step(f64),
}
impl Tool {
    pub fn apply(
        &self,
        scene: &mut dyn SceneAdapter,
        history: &mut History,
        id: &str,
    ) -> Result<()> {
        let mut e = scene
            .read(id)
            .ok_or_else(|| Error::other("Select a node"))?;
        self.edit(&mut e)?;
        history.set(scene, id, Some(e))
    }
    pub fn edit(&self, e: &mut amper_edit::Entity) -> Result<()> {
        self.edit_node("", e)
    }
    pub fn edit_node(&self, id: &str, e: &mut amper_edit::Entity) -> Result<()> {
        self.widget_edit(id, e, &serde_json::Value::Null)
    }
    pub fn widget_edit(
        &self,
        id: &str,
        e: &mut amper_edit::Entity,
        actions: &serde_json::Value,
    ) -> Result<()> {
        match (&self.action, &self.property) {
            (Action::Bound(name, library), _) => {
                let file = tempfile::NamedTempFile::new()?;
                serde_json::to_writer(
                    file.as_file(),
                    &serde_json::json!({"event":"tool","actions":actions,"id":id,"tool":name,"entity":e,"property":self.property,"state_dir":library._dir.path()}),
                )?;
                let path = file
                    .path()
                    .to_str()
                    .ok_or_else(|| Error::other("Expected UTF-8 path"))?;
                let response = invoke(&library.path, &format!("@{path}"))?;
                let edited: amper_edit::Entity = serde_json::from_slice(&response)?;
                e.components = edited.components;
                e.transform = edited.transform;
            }
            (Action::Script(src), _) => transaction::script(src, e)?,
            (Action::Translate(delta), None) => e.transform.translation += glam::Vec3::from(*delta),
            (action, Some([component, key])) => {
                let field = e
                    .components
                    .get_mut(component)
                    .and_then(|c| c.get_mut(key))
                    .ok_or_else(|| Error::other("Missing property"))?;
                match (action, &mut field.value) {
                    (Action::Set(v), old)
                        if std::mem::discriminant(v) == std::mem::discriminant(old) =>
                    {
                        *old = v.clone()
                    }
                    (Action::Step(step), Value::Number(v)) => *v += step,
                    _ => return Err(Error::other("Incompatible property type")),
                }
            }
            _ => return Err(Error::other("Invalid tool target")),
        }
        Ok(())
    }
}
fn valid(s: &str) -> bool {
    !s.is_empty()
        && s.bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
}
fn manifest(dir: &Path) -> Result<Manifest> {
    let file = dir.join("plugin.json");
    if !file.is_file() || file.metadata()?.len() > 1024 * 1024 {
        return Err(Error::other("Expected plugin.json up to 1 MiB"));
    }
    let m: Manifest = serde_json::from_slice(&fs::read(file)?)?;
    if !valid(&m.name)
        || m.api != API
        || semver::Version::parse(&m.version).is_err()
        || !semver::VersionReq::parse(&m.engine)
            .map_err(Error::other)?
            .matches(&semver::Version::parse(env!("CARGO_PKG_VERSION")).map_err(Error::other)?)
        || m.library.is_some() == m.extensions.is_some()
    {
        return Err(Error::other("Invalid package or incompatible engine/API"));
    }
    Ok(m)
}
/// Run only in a disposable child. The symbol returns a static NUL-terminated JSON string.
/// An optional input path requests conversion to a JSON scene.
#[allow(
    unsafe_code,
    reason = "Only the disposable native helper invokes the plugin C ABI"
)]
fn probe(library: &Path, output: &Path, input: &str) -> Result<()> {
    let arg = std::ffi::CString::new(input)?;
    // SAFETY: enabling a native package trusts its code and its v1 C ABI contract.
    unsafe {
        let lib = libloading::Library::new(library).map_err(Error::other)?;
        let entry = lib
            .get::<unsafe extern "C" fn(*const std::ffi::c_char) -> *const std::ffi::c_char>(
                b"amper_plugin_v1",
            )
            .map_err(Error::other)?;
        let ptr = entry(arg.as_ptr());
        if ptr.is_null() {
            return Err(Error::other("Plugin rejected request"));
        }
        fs::write(output, std::ffi::CStr::from_ptr(ptr).to_bytes())
    }
}
fn invoke(lib: &Path, input: &str) -> Result<Vec<u8>> {
    let dir = tempfile::tempdir()?;
    let file = dir.path().join("result");
    let mut child = Command::new(std::env::current_exe()?)
        .arg("plugin")
        .arg("__probe")
        .arg(lib)
        .arg(&file)
        .arg(input)
        .spawn()?;
    for _ in 0..200 {
        if let Some(status) = child.try_wait()? {
            if !status.success() {
                return Err(Error::other(format!("Plugin failed ({status})")));
            }
            if file.metadata()?.len() > 4 * 1024 * 1024 {
                return Err(Error::other("Plugin response too large"));
            }
            return fs::read(file);
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    child.kill()?;
    for _ in 0..20 {
        if child.try_wait()?.is_some() {
            break;
        }
        std::thread::sleep(Duration::from_millis(5));
    }
    Err(Error::new(
        io::ErrorKind::TimedOut,
        "Plugin timed out after 2 seconds",
    ))
}

/// A private copy keeps the last successful binary live across failed rebuilds.
pub struct Snapshot {
    digest: String,
    _dir: tempfile::TempDir,
    path: PathBuf,
}
impl Snapshot {
    pub fn selection(
        &self,
        dock: String,
        scene: Vec<String>,
        selected: amper_edit::Document,
    ) -> Result<String> {
        let file = tempfile::NamedTempFile::new()?;
        serde_json::to_writer(
            file.as_file(),
            &serde_json::json!({"event":"selection","dock":dock,"scene":scene,"selected":selected,"state_dir":self._dir.path()}),
        )?;
        let path = file
            .path()
            .to_str()
            .ok_or_else(|| Error::other("Expected UTF-8 path"))?;
        let text: String = serde_json::from_slice(&invoke(&self.path, &format!("@{path}"))?)?;
        Ok(text.chars().take(256).collect())
    }
}
fn snapshot(dir: &Path, library: &str, approve: bool) -> Result<Arc<Snapshot>> {
    let source = dir.join(library).canonicalize()?;
    if !source.starts_with(dir.canonicalize()?) || !source.is_file() {
        return Err(Error::other("Expected a library inside the package"));
    }
    let tmp = tempfile::tempdir()?;
    let path = tmp.path().join(
        source
            .file_name()
            .ok_or_else(|| Error::other("Missing filename"))?,
    );
    fs::copy(&source, &path)?;
    let mut hash = Sha256::new();
    hash.update(source.as_os_str().as_encoded_bytes());
    hash.update([0]);
    use std::io::BufRead;
    let mut reader = io::BufReader::new(fs::File::open(&path)?);
    let mut left = reader.get_ref().metadata()?.len();
    while left > 0 {
        let buf = reader.fill_buf()?;
        if buf.is_empty() {
            return Err(Error::other("Truncated library"));
        }
        hash.update(buf);
        let n = buf.len();
        reader.consume(n);
        left = left.saturating_sub(n as u64);
    }
    let home = std::env::var_os("HOME")
        .or_else(|| std::env::var_os("USERPROFILE"))
        .ok_or_else(|| Error::other("Missing home directory"))?;
    let trust = PathBuf::from(home).join(".config/amper/trusted-plugins");
    let marker = trust.join(
        hash.finalize()
            .iter()
            .map(|b| format!("{b:02x}"))
            .collect::<String>(),
    );
    if approve {
        fs::create_dir_all(trust)?;
        fs::write(&marker, b"approved")?;
    } else if !marker.is_file() {
        return Err(Error::other(
            "Untrusted binary. Run amper plugin trust PROJECT NAME",
        ));
    }
    Ok(Arc::new(Snapshot {
        _dir: tmp,
        path,
        digest: marker.file_name().unwrap().to_string_lossy().into_owned(),
    }))
}
pub fn native(dir: &Path) -> bool {
    manifest(dir).is_ok_and(|m| m.library.is_some())
}
#[derive(Default, Clone)]
pub struct Registry {
    pub active: BTreeMap<String, Extensions>,
    libraries: BTreeMap<String, Arc<Snapshot>>,
}
impl Registry {
    pub fn session(&self, name: &str) -> Option<Arc<Snapshot>> {
        self.libraries.get(name).cloned()
    }
    pub fn unload(&mut self, name: &str) {
        self.active.remove(name);
        self.libraries.remove(name);
    }
    pub fn reload(&mut self, dir: &Path) -> Result<()> {
        self.reload_checked(dir, &BTreeSet::new())
    }
    pub fn reload_checked(&mut self, dir: &Path, reserved: &BTreeSet<String>) -> Result<()> {
        let m = manifest(dir)?;
        if dir.file_name() != Some(m.name.as_ref()) {
            return Err(Error::other("Package name must match folder"));
        }
        let mut path = None;
        let mut ext = if let Some(lib) = m.library {
            let p = snapshot(dir, &lib, false)?;
            let ext = serde_json::from_slice(&invoke(&p.path, "")?)?;
            path = Some(p);
            ext
        } else {
            m.extensions.unwrap()
        };
        if ext.components.keys().any(|k| reserved.contains(k)) {
            return Err(Error::other("Component already registered"));
        }
        if ext
            .imports
            .iter()
            .any(|x| !valid(x) || x.to_lowercase() != *x)
        {
            return Err(Error::other("Expected lowercase file extension"));
        }
        if ext.docks.iter().any(|d| d.on_selection && path.is_none())
            || ext
                .gizmos
                .iter()
                .filter_map(|g| g.click.as_ref())
                .any(|label| !ext.tools.iter().any(|t| &t.label == label))
        {
            return Err(Error::other("Invalid callback"));
        }
        if ext.gizmos.iter().any(|g| {
            let mut ids = BTreeSet::new();
            let mut segments = BTreeSet::new();
            (g.click.is_some() && g.handle.is_some())
                || g.handles.iter().any(|h| {
                    !valid(&h.id)
                        || !ids.insert(&h.id)
                        || h.segment >= g.lines.len()
                        || !segments.insert((h.segment, h.secondary))
                })
        }) || ext.gizmos.len() > 128
            || ext.docks.iter().any(|d| {
                d.buttons.len() > 4
                    || d.buttons
                        .iter()
                        .any(|b| !ext.tools.iter().any(|t| &t.label == b))
            })
        {
            return Err(Error::other("Invalid dock button or gizmo count"));
        }
        if ext.options.len() > 16
            || ext
                .options
                .iter()
                .any(|(k, v)| !ext.import_options || !valid(k) || v.is_empty() || v.len() > 64)
        {
            return Err(Error::other("Invalid importer options"));
        }
        if !ext.imports.is_empty() && path.is_none() {
            return Err(Error::other("Imports require a native library"));
        }
        let mut properties = BTreeSet::new();
        let mut widget_names = BTreeSet::new();
        if ext.widgets.len() > 8
            || ext.widgets.iter().any(|w| {
                w.script.as_ref().map_or(path.is_none(), |source| {
                    amper_script::Program::compile(source).is_err()
                }) || !widget_names.insert(&w.name)
                    || !valid(&w.name)
                    || !(16.0..=512.0).contains(&w.extent)
                    || w.property.as_ref().is_some_and(|k| !properties.insert(k))
                    || w.action
                        .as_ref()
                        .is_some_and(|a| !ext.tools.iter().any(|t| t.label == *a))
            })
        {
            return Err(Error::other("Invalid native widget"));
        }
        for tool in &mut ext.tools {
            if let Action::Script(src) = &tool.action {
                amper_script::Program::compile(src).map_err(Error::other)?;
            }
            if let Action::Transaction(name) = &tool.action {
                tool.action = Action::Scene(
                    name.clone(),
                    path.clone()
                        .ok_or_else(|| Error::other("Transaction requires a library"))?,
                );
            }
            if let Action::Native(name) = &tool.action {
                tool.action = Action::Bound(
                    name.clone(),
                    path.clone()
                        .ok_or_else(|| Error::other("Native tool requires a library"))?,
                );
            }
        }
        let mut shortcuts = BTreeSet::new();
        if ext.gizmos.iter().map(|g| g.lines.len()).sum::<usize>() > 1024
            || ext.tools.len() > 32
            || ext.docks.len() > 4
            || ext
                .components
                .iter()
                .any(|(name, t)| !valid(name) || t.fields.values().any(|f| !f.valid()))
            || ext.tools.iter().any(|t| {
                t.label.is_empty()
                    || (!matches!(
                        t.action,
                        Action::Bound(..) | Action::Scene(..) | Action::Script(_)
                    ) && matches!(t.action, Action::Translate(_)) == t.property.is_some())
                    || t.property.as_ref().is_some_and(|k| !properties.insert(k))
                    || t.shortcut.as_ref().is_some_and(|s| {
                        !matches!(s.as_str(), "F10" | "F11" | "F12") || !shortcuts.insert(s)
                    })
            })
        {
            return Err(Error::other("Invalid contribution, shortcut or size limit"));
        }
        for (name, other) in &self.active {
            if name != &m.name
                && (other
                    .tools
                    .iter()
                    .filter_map(|t| t.property.as_ref())
                    .chain(other.widgets.iter().filter_map(|w| w.property.as_ref()))
                    .any(|k| properties.contains(k))
                    || !ext.imports.is_disjoint(&other.imports)
                    || ext
                        .components
                        .keys()
                        .any(|k| other.components.contains_key(k))
                    || ext
                        .tools
                        .iter()
                        .filter_map(|t| t.shortcut.as_ref())
                        .any(|s| other.tools.iter().any(|t| t.shortcut.as_ref() == Some(s))))
            {
                return Err(Error::other(format!("Registration conflicts with {name}")));
            }
        }
        self.unload(&m.name);
        if let Some(p) = path {
            self.libraries.insert(m.name.clone(), p);
        }
        self.active.insert(m.name, ext);
        Ok(())
    }
}
pub fn settings(root: &Path) -> Result<BTreeSet<String>> {
    match fs::read(root.join("plugins.json")) {
        Ok(data) => {
            let set: BTreeSet<String> = serde_json::from_slice(&data)?;
            if !set.iter().all(|n| valid(n)) {
                return Err(Error::other("Invalid plugin name in plugins.json"));
            }
            Ok(set)
        }
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(Default::default()),
        Err(e) => Err(e),
    }
}
pub fn enable(root: &Path, name: &str, on: bool) -> Result<()> {
    if !valid(name) {
        return Err(Error::other("Invalid plugin name"));
    }
    let mut set = settings(root)?;
    if on {
        manifest(&root.join("addons").join(name))?;
        set.insert(name.into());
    } else {
        set.remove(name);
    }
    let mut tmp = tempfile::NamedTempFile::new_in(root)?;
    serde_json::to_writer_pretty(&mut tmp, &set)?;
    tmp.persist(root.join("plugins.json"))?;
    Ok(())
}
pub fn installed(root: &Path) -> Result<BTreeSet<String>> {
    let mut names = settings(root)?;
    let addons = root.join("addons");
    if addons.exists() {
        for entry in fs::read_dir(addons)? {
            let p = entry?.path();
            if p.join("plugin.json").is_file()
                && let Some(n) = p.file_name().and_then(|s| s.to_str())
                && valid(n)
            {
                names.insert(n.into());
            }
        }
    }
    Ok(names)
}
fn copy(src: &Path, dst: &Path) -> Result<()> {
    for entry in fs::read_dir(src)? {
        let e = entry?;
        if e.file_name() == ".git" || e.file_name() == "target" {
            continue;
        }
        let to = dst.join(e.file_name());
        if e.file_type()?.is_dir() {
            fs::create_dir(&to)?;
            copy(&e.path(), &to)?;
        } else if e.file_type()?.is_file() {
            fs::copy(e.path(), to)?;
        } else {
            return Err(Error::other("Links and special files are unsupported"));
        }
    }
    Ok(())
}
pub fn install(root: &Path, source: &Path) -> Result<()> {
    if source.is_symlink() {
        return Err(Error::other("Package root must not be a symlink"));
    }
    let m = manifest(source)?;
    let parent = root.join("addons");
    fs::create_dir_all(&parent)?;
    let dst = parent.join(m.name);
    if dst.try_exists()? || parent.canonicalize()?.starts_with(source.canonicalize()?) {
        return Err(Error::other("Destination exists or is inside source"));
    }
    let tmp = tempfile::tempdir_in(parent)?;
    copy(source, tmp.path())?;
    fs::rename(tmp.path(), dst)
}
pub fn command(args: &[String]) -> Result<()> {
    match args {
        [op, lib, out, input] if op == "__probe" => probe(Path::new(lib), Path::new(out), input),
        [op, root, name] if op == "trust" && valid(name) => {
            let dir = Path::new(root).join("addons").join(name);
            let library = manifest(&dir)?
                .library
                .ok_or_else(|| Error::other("No native library"))?;
            snapshot(&dir, &library, true)?;
            Ok(())
        }
        [op, root, src] if op == "install" => install(Path::new(root), Path::new(src)),
        [op, root, name] if matches!(op.as_str(), "enable" | "disable") => {
            enable(Path::new(root), name, op == "enable")
        }
        [op, root, input, output] if op == "import" => {
            let mut r = Registry::default();
            let root = Path::new(root);
            let input = Path::new(input).canonicalize()?;
            for name in settings(root)? {
                if !valid(&name) {
                    continue;
                }
                if let Err(e) = r.reload(&root.join("addons").join(&name)) {
                    eprintln!("{name}: {e}");
                    continue;
                }
                if input
                    .extension()
                    .and_then(|s| s.to_str())
                    .is_some_and(|x| r.active[&name].imports.contains(&x.to_ascii_lowercase()))
                {
                    let bytes = invoke(
                        &r.libraries[&name].path,
                        input
                            .to_str()
                            .ok_or_else(|| Error::other("Expected UTF-8 path"))?,
                    )?;
                    return publish(Path::new(output), &bytes);
                }
            }
            Err(Error::other("No enabled importer"))
        }
        _ => Err(Error::other(
            "amper plugin install PROJECT FOLDER | enable/disable/trust PROJECT NAME | import PROJECT INPUT OUTPUT",
        )),
    }
}

fn publish(output: &Path, bytes: &[u8]) -> Result<()> {
    use std::io::Write;
    amper_edit::JsonScene::parse(output.to_owned(), bytes)?;
    let mut file = tempfile::NamedTempFile::new_in(output.parent().unwrap_or(Path::new(".")))?;
    file.write_all(bytes)?;
    file.persist_noclobber(output)?;
    Ok(())
}

#[test]
fn imports_are_validated_before_publication() -> Result<()> {
    let tmp = tempfile::tempdir()?;
    let out = tmp.path().join("scene.json");
    let entity = serde_json::to_string(&amper_edit::Entity::default())?;
    let duplicate = format!(r#"{{"a":{entity},"a":{entity}}}"#);
    assert!(publish(&out, duplicate.as_bytes()).is_err());
    let mut bad = amper_edit::Entity::default();
    bad.transform.scale.x = 0.;
    assert!(publish(&out, &serde_json::to_vec(&serde_json::json!({"bad":bad}))?).is_err());
    assert!(!out.exists());
    publish(&out, b"{}")?;
    assert!(publish(&out, b"{}").is_err());
    Ok(())
}
