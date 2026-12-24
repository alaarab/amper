use super::*;
use std::collections::{BTreeMap, BTreeSet};

/// Cargo applies patches only from the root manifest, so every project repeats the engine's own.
const PATCH: &str = "[patch.crates-io]\nwgpu-hal = { path = \".amper/vendor/wgpu-hal\" }\n";
pub const TEMPLATES: [&str; 6] = [
    "blank",
    "third-person",
    "top-down",
    "platformer",
    "multiplayer",
    "vr",
];
pub const TIERS: [&str; 3] = ["low", "medium", "high"];

pub fn cli(args: &[String]) -> io::Result<()> {
    if let [flag, root] = args
        && flag == "--link"
    {
        return link_engine(Path::new(root));
    }
    let usage = "usage: amper new --link PROJECT | amper new NAME [--template blank|third-person|top-down|platformer|multiplayer|vr] [--renderer low|medium|high] [--folder PARENT]";
    let Some((name, opts)) = args.split_first() else {
        return Err(io::Error::other(usage));
    };
    if name == "--help" {
        println!("{usage}");
        return Ok(());
    }
    let (mut folder, mut template, mut tier) = (".", "blank", "medium");
    for opt in opts.chunks(2) {
        let [flag, value] = opt else {
            return Err(io::Error::other(usage));
        };
        match flag.as_str() {
            "--template" => template = value,
            "--folder" => folder = value,
            "--renderer" => tier = value,
            _ => return Err(io::Error::other(usage)),
        }
    }
    let project = create(Path::new(folder), name, template, tier)?;
    println!("Created {}. Run cargo run there.", project.root.display());
    if let Err(e) = Library::load().and_then(|mut l| {
        l.add(project);
        l.save()
    }) {
        eprintln!("Could not update recent projects: {e}")
    }
    Ok(())
}

fn engine() -> PathBuf {
    std::env::var_os("AMPER_ENGINE")
        .map(PathBuf::from)
        .unwrap_or_else(|| Path::new(env!("CARGO_MANIFEST_DIR")).join("../.."))
}

/// Only opt-in starters need a local checkout. Never overwrite a user's directory.
pub(super) fn link_engine(root: &Path) -> io::Result<()> {
    if !root.join("starter.json").is_file()
        || !fs::read_to_string(root.join("Cargo.toml"))
            .unwrap_or_default()
            .contains(".amper/crates/")
    {
        return Ok(());
    }
    let link = root.join(".amper");
    if link.join("crates/amper_client/Cargo.toml").is_file() {
        if let Some(requested) = std::env::var_os("AMPER_ENGINE")
            && link.canonicalize()? != fs::canonicalize(requested)?
        {
            return Err(io::Error::other(
                "The existing .amper link points to a different checkout. Remove the link or unset AMPER_ENGINE.",
            ));
        }
        advise(root, &link);
        return Ok(());
    }
    link_checkout(&link, &engine())?;
    advise(root, &link);
    Ok(())
}

fn advise(root: &Path, engine: &Path) {
    for line in mismatches(root, revision(engine).as_deref()) {
        eprintln!("{line}");
    }
}

/// What may keep a project from building against the linked checkout. Cargo itself refuses another
/// engine version, so these are hints.
fn mismatches(root: &Path, linked: Option<&str>) -> Vec<String> {
    let mut found = Vec::new();
    let manifest = fs::read_to_string(root.join("Cargo.toml")).unwrap_or_default();
    if !manifest.contains("wgpu-hal") {
        found.push(format!(
            "Add these lines to Cargo.toml, or the engine will not compile:\n{PATCH}"
        ));
    }
    let meta: serde_json::Value = fs::read(root.join("starter.json"))
        .ok()
        .and_then(|bytes| serde_json::from_slice(&bytes).ok())
        .unwrap_or_default();
    if let (Some(recorded), Some(linked)) = (meta["revision"].as_str(), linked)
        && recorded != linked
    {
        found.push(format!(
            "This project was made with engine revision {recorded}. The linked checkout is at {linked}. \
             Check out the first one, or set \"revision\" in starter.json after testing the new one."
        ));
    }
    found
}

/// The commit an engine checkout is at. None without Git or outside a clone.
fn revision(engine: &Path) -> Option<String> {
    // An unpacked archive inside another repository must not report that repository's commit.
    if !engine.join(".git").exists() {
        return None;
    }
    let output = std::process::Command::new("git")
        .arg("-C")
        .arg(engine)
        .args(["rev-parse", "--verify", "HEAD"])
        .output()
        .ok()?;
    let text = String::from_utf8(output.stdout).ok()?;
    output.status.success().then(|| text.trim().to_owned())
}

fn parse(path: &Path) -> io::Result<toml_edit::Document<String>> {
    toml_edit::Document::parse(fs::read_to_string(path)?)
        .map_err(|e| io::Error::other(format!("{}: {e}", path.display())))
}

/// The engine crates a project builds: the ones it names and what those need, with the features
/// that are on. `direct` holds each named crate and the features asked for beside its defaults.
fn engine_crates(engine: &Path, direct: &[(&str, &[&str])]) -> io::Result<BTreeSet<String>> {
    let shared = parse(&engine.join("Cargo.toml"))?;
    let shared = &shared["workspace"]["dependencies"];
    let mut manifests = BTreeMap::new();
    let mut seen = BTreeSet::new();
    // A crate with one of its features, or with `None` for the crate itself.
    let mut open: Vec<(String, Option<String>)> = Vec::new();
    for (name, features) in direct {
        let features = features
            .iter()
            .chain(&["default"])
            .map(|f| Some(f.to_string()));
        open.extend(
            [None]
                .into_iter()
                .chain(features)
                .map(|f| (name.to_string(), f)),
        );
    }
    while let Some((name, feature)) = open.pop() {
        if !seen.insert((name.clone(), feature.clone())) {
            continue;
        }
        if !manifests.contains_key(&name) {
            let manifest = parse(&engine.join("crates").join(&name).join("Cargo.toml"))?;
            manifests.insert(name.clone(), manifest);
        }
        let manifest = &manifests[&name];
        let targets = manifest.get("target").and_then(|v| v.as_table_like());
        let targets = targets.into_iter().flat_map(|t| t.iter()).map(|(_, t)| t);
        let needs: Vec<_> = std::iter::once(manifest.as_item())
            .chain(targets)
            .filter_map(|table| table.get("dependencies")?.as_table_like())
            .flat_map(|table| table.iter())
            .filter(|(need, _)| need.starts_with("amper_"))
            .collect();
        let flag = |value: &toml_edit::Item, key| value.get(key).and_then(|v| v.as_bool());
        // The crate behind a dependency, with the features the manifest turns on.
        let turn_on = |open: &mut Vec<_>, need: &str, value: &toml_edit::Item| {
            open.push((need.to_owned(), None));
            let inherited = (flag(value, "workspace") == Some(true)).then(|| &shared[need]);
            let default = flag(value, "default-features")
                .or_else(|| flag(inherited?, "default-features"))
                .unwrap_or(true);
            if default {
                open.push((need.to_owned(), Some("default".into())));
            }
            for source in [Some(value), inherited].into_iter().flatten() {
                let features = source.get("features").and_then(|v| v.as_array());
                for feature in features.into_iter().flatten().filter_map(|v| v.as_str()) {
                    open.push((need.to_owned(), Some(feature.to_owned())));
                }
            }
        };
        let Some(feature) = feature else {
            for (need, value) in needs {
                if flag(value, "optional") != Some(true) {
                    turn_on(&mut open, need, value);
                }
            }
            continue;
        };
        let listed = manifest
            .get("features")
            .and_then(|v| v.get(&feature)?.as_array());
        for item in listed.into_iter().flatten().filter_map(|v| v.as_str()) {
            let (need, inner) = match (item.strip_prefix("dep:"), item.split_once('/')) {
                (Some(need), _) => (need, None),
                (_, Some((need, inner))) => (need, Some(inner)),
                _ => {
                    open.push((name.clone(), Some(item.to_owned())));
                    continue;
                }
            };
            // `need?/inner` does not turn `need` on. No such feature brings in another crate.
            for (_, value) in needs.iter().filter(|(name, _)| *name == need) {
                turn_on(&mut open, need, value);
                open.extend(inner.map(|inner| (need.to_owned(), Some(inner.to_owned()))));
            }
        }
    }
    Ok(seen.into_iter().map(|(name, _)| name).collect())
}

fn link_checkout(link: &Path, checkout: &Path) -> io::Result<()> {
    let checkout = checkout.canonicalize()?;
    crate_dir(&checkout, "amper_client")?;
    if link.is_symlink() && !link.try_exists()? {
        #[cfg(unix)]
        fs::remove_file(link)?;
        #[cfg(windows)]
        fs::remove_dir(link)?;
    }
    #[cfg(unix)]
    std::os::unix::fs::symlink(checkout, link)?;
    #[cfg(windows)]
    std::os::windows::fs::symlink_dir(checkout, link)?;
    Ok(())
}

pub(super) fn create(parent: &Path, name: &str, template: &str, tier: &str) -> io::Result<Project> {
    if name.is_empty()
        || name.trim() != name
        || name.ends_with('.')
        || name
            .chars()
            .any(|c| c.is_control() || "/\\:*?\"<>|".contains(c))
        || !TEMPLATES.contains(&template)
        || !TIERS.contains(&tier)
    {
        return Err(io::Error::other(
            "Choose a valid folder name, template and renderer tier",
        ));
    }
    fs::create_dir_all(parent)?;
    let dest = parent.canonicalize()?.join(name);
    if dest.try_exists()? {
        return Err(io::Error::other(
            "Choose a new folder. Destination already exists.",
        ));
    }
    let tmp = tempfile::tempdir_in(parent)?;
    let dir = tmp.path();
    let engine = engine().canonicalize()?;
    let starters = engine.join("templates");
    let starter = starters.join(template);
    let src = dir.join("src");
    let web = if matches!(template, "multiplayer" | "vr") {
        starter.join("index.html")
    } else {
        starters.join("shared/index.html")
    };
    fs::copy(web, dir.join("index.html"))?;
    if template == "vr" {
        fs::copy(
            engine.join("crates/amper_xr/webxr.mjs"),
            dir.join("webxr.mjs"),
        )?;
    }
    fs::create_dir(&src)?;
    fs::create_dir(dir.join("scenes"))?;
    fs::copy(starter.join("main.json"), dir.join("scenes/main.json"))?;
    fs::copy(starter.join("README.md"), dir.join("README.md"))?;
    fs::write(
        dir.join("project.json"),
        "{\n  \"scene_roots\": [\"scenes\"],\n  \"asset_roots\": [\"assets\"]\n}\n",
    )?;
    let assets = dir.join("assets");
    fs::create_dir(&assets)?;
    if template != "blank" {
        for folder in [starters.join("shared/assets"), starter.join("assets")] {
            for entry in fs::read_dir(folder)? {
                let entry = entry?;
                let path = entry.path();
                if entry.file_type()?.is_file()
                    && matches!(
                        path.extension().and_then(|v| v.to_str()),
                        Some("json" | "glb" | "png" | "wav" | "wgsl" | "ttf")
                    )
                {
                    fs::copy(&path, assets.join(entry.file_name()))?;
                }
            }
        }
    }
    let mut meta = serde_json::json!({"name":name,"template":template,"renderer":tier});
    if let Some(revision) = revision(&engine) {
        meta["revision"] = revision.into();
    }
    fs::write(
        dir.join("starter.json"),
        serde_json::to_string_pretty(&meta)? + "\n",
    )?;
    let examples = engine.join("crates/amper_client/examples");
    let mut cargo = String::from(
        "[package]\nname = \"starter\"\nversion = \"0.1.0\"\nedition = \"2024\"\n\n[workspace]\nexclude = [\".amper\"]\n\n[dependencies]\n",
    );
    let mut crates = vec![];
    let title = format!("const TITLE: &str = {name:?};\n");
    if matches!(template, "platformer" | "vr" | "multiplayer") {
        fs::copy(starters.join("layout.rs"), src.join("layout.rs"))?;
        cargo.push_str("serde_json = \"1\"\n");
    }
    if matches!(template, "platformer" | "multiplayer") {
        cargo.push_str("eframe = { version = \"0.32\", default-features = false, features = [\"default_fonts\",\"glow\",\"x11\",\"wayland\"] }\n");
    }
    let main = match template {
        "platformer" => {
            crates.extend(["amper_2d", "amper_physics"]);
            fs::copy(starter.join("tilemap.json"), dir.join("tilemap.json"))?;
            cargo.push_str("png = \"0.18\"\n");
            format!(
                "{title}const TIER: &str = {tier:?};\n{}",
                fs::read_to_string(starter.join("main.rs"))?
            )
        }
        "vr" => {
            crates.extend(["amper_xr", "amper_physics", "amper_input"]);
            cargo
                .push_str("openxr = \"0.23\"\nbytemuck = \"1\"\nglam = \"0.34\"\nwgpu = \"30\"\npollster = \"0.4\"\n");
            fs::copy(starter.join("grab.wgsl"), src.join("grab.wgsl"))?;
            fs::read_to_string(starter.join("main.rs"))?.replace(
                "Preset::Medium",
                &format!(
                    "Preset::{}",
                    match tier {
                        "low" => "Low",
                        "high" => "High",
                        _ => "Medium",
                    }
                ),
            )
        }
        "multiplayer" => {
            crates.extend([
                "amper_client",
                "amper_net",
                "amper_assets",
                "amper_core",
                "amper_derive",
                "amper_lobby",
            ]);
            let online = examples.join("online_flow");
            fs::copy(online.join("live.rs"), src.join("live.rs"))?;
            fs::copy(examples.join("net_game/rules.rs"), src.join("rules.rs"))?;
            fs::copy(
                engine.join("tests/art/bobbin/export/bobbin.glb"),
                dir.join("assets/bobbin.glb"),
            )?;
            for file in ["Inter-Regular.ttf", "Inter-LICENSE"] {
                fs::copy(
                    examples.join("assets").join(file),
                    dir.join("assets").join(file),
                )?;
            }
            fs::copy(starter.join("loopback.rs"), src.join("loopback.rs"))?;
            format!(
                "const TIER: &str = {tier:?};\n{}",
                fs::read_to_string(starter.join("main.rs"))?
            )
        }
        _ => {
            use sha2::{Digest, Sha256};
            // Keep a fixed-size, filesystem-safe identity even for long Unicode titles.
            let digest = Sha256::digest(name.as_bytes());
            let id = u128::from_be_bytes(digest[..16].try_into().unwrap());
            let key = format!("starter-{id:032x}");
            crates.push("amper_client");
            cargo.push_str(
                "serde = { version = \"1\", features = [\"derive\"] }\nserde_json = \"1\"\n",
            );
            fs::copy(
                examples.join("practice/actions.json"),
                src.join("actions.json"),
            )?;
            let kit = match template {
                "third-person" => "include_bytes!(\"../assets/pip.glb\")",
                _ => "&[]",
            };
            let graph = if template == "third-person" {
                "include_bytes!(\"../assets/motion.json\")"
            } else {
                "&[]"
            };
            let tokens = if template == "top-down" {
                "include_bytes!(\"../assets/tokens.json\")"
            } else {
                "&[]"
            };
            let audio = if template == "blank" {
                "fn sounds(_: &mut InitCx<'_>) -> Result<(), Error> { Ok(()) }".into()
            } else {
                fs::read_to_string(starters.join("shared/audio.rs"))?
            };
            format!(
                "{title}const SETTINGS_KEY: &str = {key:?};\nconst TOKENS: &[u8] = {tokens};\nconst PIP: &[u8] = {kit};\nconst GRAPH: &[u8] = {graph};\nconst FOLLOW: bool = {};\nconst TIER: &str = {tier:?};\n{audio}\n{}",
                template == "third-person",
                fs::read_to_string(starters.join("game.rs"))?
            )
        }
    };
    let manifest = parse(&engine.join("Cargo.toml"))?;
    let version = manifest["workspace"]["package"]["version"]
        .as_str()
        .ok_or_else(|| io::Error::other("The Amper checkout names no version"))?;
    let mut built = vec![];
    for &dep in &crates {
        let path = crate_dir(&engine, dep)?;
        let (features, enabled): (_, &[&str]) =
            if dep == "amper_client" && template == "multiplayer" {
                (", features = [\"net-server\"]", &["net-server"])
            } else {
                ("", &[])
            };
        built.push((dep, enabled));
        cargo += &format!(
            "{dep} = {{ version = \"={version}\", path = {}{features} }}\n",
            serde_json::to_string(&path)?
        );
    }
    if template == "platformer" {
        cargo.push_str("\n[target.'cfg(target_arch = \"wasm32\")'.dependencies]\nwasm-bindgen-futures = \"0.4\"\nweb-sys = { version = \"0.3\", features = [\"Window\",\"Document\",\"HtmlCanvasElement\"] }\n");
    } else if matches!(template, "blank" | "top-down" | "third-person") {
        cargo.push_str(
            r#"
[features]
default = ["webgpu"]
webgpu = ["amper_client/webgpu"]
webgl2 = ["amper_client/webgl2"]
"#,
        );
        fs::create_dir(dir.join(".cargo"))?;
        fs::write(
            dir.join(".cargo/config.toml"),
            r#"[target.wasm32-unknown-unknown]
rustflags = ["--cfg=web_sys_unstable_apis"]
"#,
        )?;
    }
    cargo.push('\n');
    cargo.push_str(PATCH);
    cargo.push_str(include_str!("../../../../templates/profiles.toml"));
    // The last table in the profiles is [profile.dev.package]. Keep engine lines in backtraces.
    for name in engine_crates(&engine, &built)? {
        cargo += &format!("{name} = {{ debug = \"line-tables-only\" }}\n");
    }
    fs::write(src.join("main.rs"), main)?;
    fs::write(dir.join("Cargo.toml"), cargo)?;
    // Seed dependency resolution with the versions validated by this checkout.
    fs::copy(engine.join("Cargo.lock"), dir.join("Cargo.lock"))?;
    fs::write(dir.join(".gitignore"), "/target/\n/.amper\n")?;
    link_engine(dir)?;
    use std::io::Write;
    writeln!(
        fs::OpenOptions::new()
            .append(true)
            .open(dir.join("README.md"))?,
        "\n## On another machine\n\nOpen this starter in the Amper project manager or run `amper new --link .` before `cargo run`. Set `AMPER_ENGINE` to your local engine checkout to override the editor's build location. Keep the generated `.amper` link out of Git."
    )?;
    let mut project = Project::read(dir)?;
    publish(dir, &dest)?;
    project.root = dest;
    Ok(project)
}

fn crate_dir(engine: &Path, dep: &str) -> io::Result<String> {
    let path = engine.join("crates").join(dep);
    if !path.join("Cargo.toml").exists() {
        return Err(io::Error::other(format!(
            "This starter requires {dep} in the Amper checkout"
        )));
    }
    Ok(format!(".amper/crates/{dep}"))
}

// Unlike rename(2), refuse even an empty destination created while staging.
fn publish(staged: &Path, dest: &Path) -> io::Result<()> {
    #[cfg(any(target_os = "linux", target_vendor = "apple"))]
    {
        use rustix::fs::{CWD, RenameFlags, renameat_with};
        renameat_with(CWD, staged, CWD, dest, RenameFlags::NOREPLACE)?;
    }
    #[cfg(windows)]
    fs::rename(staged, dest)?;
    #[cfg(not(any(windows, target_os = "linux", target_vendor = "apple")))]
    {
        fs::create_dir(dest)?;
        for entry in fs::read_dir(staged)? {
            let entry = entry?;
            fs::rename(entry.path(), dest.join(entry.file_name()))?;
        }
    }
    Ok(())
}
#[cfg(test)]
#[test]
fn publication_refuses_even_an_empty_destination() -> io::Result<()> {
    let parent = tempfile::tempdir()?;
    let staged = tempfile::tempdir_in(parent.path())?;
    fs::write(staged.path().join("file"), "data")?;
    let dest = parent.path().join("occupied");
    fs::create_dir(&dest)?;
    assert!(publish(staged.path(), &dest).is_err());
    assert_eq!(fs::read_dir(dest)?.count(), 0);
    Ok(())
}

#[cfg(test)]
#[test]
fn game_projects_copy_their_kit_and_shared_audio_without_authoring_files() -> io::Result<()> {
    let parent = tempfile::tempdir()?;
    for (template, file) in [
        ("third-person", "pip.glb"),
        ("top-down", "tokens.json"),
        ("multiplayer", "court.json"),
    ] {
        let project = create(parent.path(), template, template, "medium")?;
        let assets = project.root.join("assets");
        assert_eq!(
            fs::read(assets.join(file))?,
            fs::read(
                engine()
                    .join("templates")
                    .join(template)
                    .join("assets")
                    .join(file)
            )?
        );
        assert!(assets.join("pickup.wav").is_file());
        assert!(!assets.join("build.py").exists());
        assert!(project.root.join("index.html").is_file());
    }
    let blank = create(parent.path(), "blank", "blank", "low")?;
    assert_eq!(fs::read_dir(blank.root.join("assets"))?.count(), 0);
    Ok(())
}

#[test]
fn every_template_has_shipping_profile() -> io::Result<()> {
    let dir = tempfile::tempdir()?;
    for template in TEMPLATES {
        let project = create(dir.path(), template, template, "medium")?;
        let cargo = fs::read_to_string(project.root.join("Cargo.toml"))?;
        let doc = toml_edit::Document::parse(cargo).unwrap();
        let profile = &doc["profile"]["shipping"];
        assert_eq!(profile["inherits"].as_str(), Some("release"));
        assert_eq!(profile["lto"].as_str(), Some("fat"));
        assert_eq!(profile["codegen-units"].as_integer(), Some(1));
        assert_eq!(profile["strip"].as_str(), Some("symbols"));
    }
    Ok(())
}

#[test]
fn critic_portable_starters() -> io::Result<()> {
    let dir = tempfile::tempdir()?;
    for template in TEMPLATES {
        let project = create(dir.path(), template, template, "medium")?;
        let cargo = fs::read_to_string(project.root.join("Cargo.toml"))?;
        assert!(cargo.contains("exclude = [\".amper\"]"));
        assert!(cargo.contains("path = \".amper/crates/"));
        #[cfg(unix)]
        fs::remove_file(project.root.join(".amper"))?;
        #[cfg(windows)]
        fs::remove_dir(project.root.join(".amper"))?;
        let moved = dir.path().join(format!("moved-{template}"));
        fs::rename(&project.root, &moved)?;
        cli(&["--link".into(), moved.to_string_lossy().into_owned()])?;
        for path in cargo.split("path = \"").skip(1) {
            let relative = path.split('"').next().unwrap();
            assert!(relative.starts_with(".amper/crates/") || relative == ".amper/vendor/wgpu-hal");
            assert!(moved.join(relative).join("Cargo.toml").is_file());
        }
        assert!(!cargo.contains(&*engine().canonicalize()?.to_string_lossy()));
    }
    Ok(())
}

#[test]
fn generated_browser_projects_select_one_backend() -> io::Result<()> {
    let parent = tempfile::tempdir()?;
    for template in ["blank", "top-down", "third-person"] {
        let project = create(parent.path(), template, template, "medium")?;
        let cargo = fs::read_to_string(project.root.join("Cargo.toml"))?;
        assert!(cargo.contains("default = [\"webgpu\"]"));
        for backend in ["webgpu", "webgl2"] {
            assert!(cargo.contains(&format!("{backend} = [\"amper_client/{backend}\"]")));
        }
        assert!(!cargo.contains(", features = [\"webgpu\"]"));
    }
    Ok(())
}

#[test]
fn generated_browser_projects_supply_wasm_flags() -> io::Result<()> {
    let parent = tempfile::tempdir()?;
    for template in ["blank", "top-down", "third-person"] {
        let project = create(parent.path(), template, template, "medium")?;
        let config = fs::read_to_string(project.root.join(".cargo/config.toml"))?;
        assert!(config.contains(
            "[target.wasm32-unknown-unknown]\nrustflags = [\"--cfg=web_sys_unstable_apis\"]"
        ));
    }
    Ok(())
}

#[test]
fn generated_settings_keys_are_stable_and_distinct() -> io::Result<()> {
    let mut keys = std::collections::BTreeSet::new();
    for name in [
        "Saffron Station",
        "Saffron-Station",
        "Studio.Game",
        "Étoile",
        "星",
    ] {
        let mut previous = None;
        for template in ["blank", "top-down", "third-person"] {
            let parent = tempfile::tempdir()?;
            let project = create(parent.path(), name, template, "medium")?;
            let main = fs::read_to_string(project.root.join("src/main.rs"))?;
            assert!(main.contains(&format!("const TITLE: &str = {name:?};")));
            assert!(main.contains("settings_key: SETTINGS_KEY,"));
            let key = main
                .split_once("const SETTINGS_KEY: &str = \"")
                .unwrap()
                .1
                .split('"')
                .next()
                .unwrap()
                .to_owned();
            assert!(
                !key.is_empty()
                    && key
                        .bytes()
                        .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_'))
            );
            if let Some(old) = previous.replace(key.clone()) {
                assert_eq!(key, old);
            } else {
                assert!(keys.insert(key));
            }
        }
    }
    Ok(())
}

#[test]
fn generated_projects_build_the_engine_they_were_made_with() -> io::Result<()> {
    let dir = tempfile::tempdir()?;
    for template in TEMPLATES {
        let project = create(dir.path(), template, template, "medium")?;
        let doc = parse(&project.root.join("Cargo.toml"))?;
        let patch = doc["patch"]["crates-io"]["wgpu-hal"]["path"]
            .as_str()
            .unwrap();
        assert!(project.root.join(patch).join("Cargo.toml").is_file());
        let lines = &doc["profile"]["dev"]["package"];
        assert_eq!(lines["*"]["debug"].as_bool(), Some(false));
        for (name, dep) in doc["dependencies"].as_table_like().unwrap().iter() {
            if name.starts_with("amper_") {
                assert_eq!(
                    dep["version"].as_str(),
                    Some(concat!("=", env!("CARGO_PKG_VERSION")))
                );
                assert_eq!(lines[name]["debug"].as_str(), Some("line-tables-only"));
            }
        }
        // Crates the project reaches only through others, physics through a default feature.
        if template == "blank" {
            for name in ["amper_render", "amper_physics", "amper_2d"] {
                assert_eq!(lines[name]["debug"].as_str(), Some("line-tables-only"));
            }
            // Cargo warns about a profile for a crate that is not in the build.
            for name in ["amper_net", "amper_edit"] {
                assert!(lines.get(name).is_none(), "{name} is not built");
            }
        }
        assert!(mismatches(&project.root, revision(&engine()).as_deref()).is_empty());
    }
    Ok(())
}

#[test]
fn linking_names_a_different_revision_and_a_missing_patch() -> io::Result<()> {
    let dir = tempfile::tempdir()?;
    fs::write(dir.path().join("starter.json"), r#"{"revision":"aaaa"}"#)?;
    fs::write(dir.path().join("Cargo.toml"), PATCH)?;
    assert!(mismatches(dir.path(), Some("aaaa")).is_empty());
    assert!(mismatches(dir.path(), None).is_empty());
    let other = mismatches(dir.path(), Some("bbbb"));
    assert_eq!(other.len(), 1);
    assert!(other[0].contains("aaaa") && other[0].contains("bbbb"));
    fs::write(dir.path().join("Cargo.toml"), "[dependencies]\n")?;
    fs::write(dir.path().join("starter.json"), "{}")?;
    let old = mismatches(dir.path(), Some("bbbb"));
    assert_eq!(old.len(), 1);
    assert!(old[0].contains(PATCH));
    Ok(())
}

#[test]
fn generated_projects_patch_what_the_engine_vendors() -> io::Result<()> {
    let read = |path: PathBuf| -> io::Result<toml_edit::Document<String>> {
        Ok(toml_edit::Document::parse(fs::read_to_string(path)?).unwrap())
    };
    let engine = engine().canonicalize()?;
    let workspace = read(engine.join("Cargo.toml"))?;
    let patches = workspace["patch"]["crates-io"].as_table_like().unwrap();
    // The engine's crates name these by path, which also works from a game.
    let mut by_path = Vec::new();
    for entry in fs::read_dir(engine.join("crates"))? {
        let folder = entry?.path();
        let Ok(manifest) = read(folder.join("Cargo.toml")) else {
            continue;
        };
        if let Some(needs) = manifest.get("dependencies").and_then(|v| v.as_table_like()) {
            for (_, need) in needs.iter() {
                if let Some(path) = need.get("path").and_then(|v| v.as_str()) {
                    by_path.push(folder.join(path).canonicalize()?);
                }
            }
        }
    }
    for entry in fs::read_dir(engine.join("vendor"))? {
        let folder = entry?.path();
        let name = folder.file_name().unwrap().to_str().unwrap();
        assert!(
            patches.contains_key(name) || by_path.contains(&folder),
            "no engine crate uses vendor/{name}"
        );
    }
    let dir = tempfile::tempdir()?;
    for template in TEMPLATES {
        let project = create(dir.path(), template, template, "medium")?;
        let doc = read(project.root.join("Cargo.toml"))?;
        let generated = doc["patch"]["crates-io"].as_table_like().unwrap();
        assert_eq!(generated.len(), patches.len());
        for (name, patch) in patches.iter() {
            let path = generated.get(name).unwrap()["path"].as_str().unwrap();
            assert_eq!(path, format!(".amper/{}", patch["path"].as_str().unwrap()));
            assert!(project.root.join(path).join("Cargo.toml").is_file());
        }
    }
    Ok(())
}
