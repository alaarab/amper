//! The installable, offline form of the web export: a web app manifest, an icon and a service worker.
use sha2::{Digest, Sha256};
use std::{
    fmt::Write,
    fs,
    io::{self, Error},
    path::Path,
};

/// Replaces the start of the page's style element.
pub(super) const HEAD: &str = r#"<link rel="manifest" href="game.webmanifest"><link rel="icon" href="icon.png"><link rel="apple-touch-icon" href="icon.png"><style>"#;
/// Replaces the launch. The worker downloads the export after the game has started.
pub(super) const START: &str =
    "try{await init()}finally{navigator.serviceWorker?.register('offline.js').catch(console.warn)}";
const WORKER: &str = "offline.js";

/// An existing registration still checks this URL even after the page stops registering it.
pub(super) fn retire(out: &Path) -> io::Result<()> {
    fs::write(out.join(WORKER), include_str!("retire.js"))
}

/// Browsers want a 512 pixel icon before they offer to install a page.
pub(super) fn read_icon(path: &Path) -> io::Result<Vec<u8>> {
    let bytes =
        fs::read(path).map_err(|error| Error::other(format!("{}: {error}", path.display())))?;
    let side = 512u32.to_be_bytes();
    if !bytes.starts_with(b"\x89PNG\r\n\x1a\n")
        || bytes.get(16..20) != Some(&side)
        || bytes.get(20..24) != Some(&side)
    {
        return Err(Error::other("--offline needs a 512 by 512 PNG icon"));
    }
    Ok(bytes)
}

/// Adds the files to a finished export. The worker lists and versions every file that is there now.
pub(super) fn write(out: &Path, title: &str, background: &str, icon: &[u8]) -> io::Result<()> {
    fs::write(out.join("icon.png"), icon)?;
    let manifest = serde_json::json!({
        "name": title,
        "short_name": title,
        "start_url": "./",
        "display": "fullscreen",
        "background_color": background,
        "theme_color": background,
        "icons": [{"src": "icon.png", "sizes": "512x512", "type": "image/png"}],
    });
    fs::write(
        out.join("game.webmanifest"),
        serde_json::to_vec_pretty(&manifest)?,
    )?;
    let mut files = Vec::new();
    list(out, "", &mut files)?;
    files.sort();
    let mut hash = Sha256::new();
    let mut integrity = std::collections::BTreeMap::new();
    for file in &files {
        let bytes = fs::read(out.join(file))?;
        hash.update(format!("{file}\n{}\n", bytes.len()));
        let digest = format!("sha256-{}", crate::agent::base64(&Sha256::digest(&bytes)));
        if file == "index.html" {
            integrity.insert("./".to_owned(), digest.clone());
        }
        integrity.insert(url(file), digest);
        hash.update(bytes);
    }
    let mut version = String::new();
    for byte in &hash.finalize()[..8] {
        write!(version, "{byte:02x}").unwrap();
    }
    let urls: Vec<_> = std::iter::once("./".to_owned())
        .chain(files.iter().map(|file| url(file)))
        .collect();
    let worker = format!(
        "const VERSION = \"{version}\";\nconst FILES = {};\nconst INTEGRITY = {};\n{}",
        serde_json::to_string_pretty(&urls)?,
        serde_json::to_string_pretty(&integrity)?,
        include_str!("offline.js")
    );
    fs::write(out.join(WORKER), worker)
}

fn list(dir: &Path, prefix: &str, files: &mut Vec<String>) -> io::Result<()> {
    for entry in fs::read_dir(dir)? {
        let entry = entry?;
        let name = entry
            .file_name()
            .into_string()
            .map_err(|name| Error::other(format!("{name:?} is not a valid web file name")))?;
        // Many web servers refuse names with a leading dot, and one refusal would stop the installation.
        if name.starts_with('.') {
            continue;
        }
        let path = format!("{prefix}{name}");
        if entry.file_type()?.is_dir() {
            list(&entry.path(), &format!("{path}/"), files)?;
        } else {
            files.push(path);
        }
    }
    Ok(())
}

fn url(path: &str) -> String {
    let mut url = String::from("./");
    for byte in path.bytes() {
        if byte.is_ascii_alphanumeric() || b"-_.~/".contains(&byte) {
            url.push(byte.into());
        } else {
            write!(url, "%{byte:02X}").unwrap();
        }
    }
    url
}

#[test]
fn offline_export_lists_and_versions_every_file() -> io::Result<()> {
    let root = tempfile::tempdir()?;
    let out = root.path().join("site");
    fs::create_dir_all(out.join("assets/music"))?;
    fs::write(
        out.join("index.html"),
        super::web_page("#102030", "Cats & <Dogs>", true),
    )?;
    fs::write(out.join("assets/music/theme #1.ogg"), "sound")?;
    fs::write(out.join("assets/.DS_Store"), "")?;

    let path = root.path().join("icon.png");
    let mut icon = b"\x89PNG\r\n\x1a\n\0\0\0\rIHDR\0\0\x02\0\0\0\x02\0".to_vec();
    fs::write(&path, &icon)?;
    assert_eq!(read_icon(&path)?, icon);
    icon[19] = 1;
    fs::write(&path, &icon)?;
    assert!(read_icon(&path).is_err());

    let build = || {
        write(&out, "Cats & <Dogs>", "#102030", &icon)?;
        fs::read_to_string(out.join(WORKER))
    };
    let first = build()?;
    let (_, list) = first.split_once("const FILES = ").unwrap();
    let list = list.split_once(';').unwrap().0;
    assert_eq!(
        serde_json::from_str::<Vec<String>>(list)?,
        [
            "./",
            "./assets/music/theme%20%231.ogg",
            "./game.webmanifest",
            "./icon.png",
            "./index.html",
        ]
    );
    // The worker is not part of its own version.
    let version = |worker: &str| worker.lines().next().unwrap().to_owned();
    fs::remove_file(out.join(WORKER))?;
    assert_eq!(build()?, first);
    fs::remove_file(out.join(WORKER))?;
    fs::write(out.join("assets/music/theme #1.ogg"), "other")?;
    assert_ne!(version(&build()?), version(&first));

    let page = fs::read_to_string(out.join("index.html"))?;
    assert!(page.contains("<title>Cats &amp; &lt;Dogs&gt;</title>"));
    assert!(page.contains(HEAD) && page.contains(START));
    let plain = super::web_page("#102030", "Game", false);
    assert!(!plain.contains("manifest") && plain.contains("await init();"));
    Ok(())
}

#[test]
fn retirement_only_targets_the_registered_export() -> io::Result<()> {
    let out = tempfile::tempdir()?;
    retire(out.path())?;
    assert_eq!(fs::read_dir(out.path())?.count(), 1);
    let worker = fs::read_to_string(out.path().join("offline.js"))?;
    assert!(worker.contains("self.skipWaiting()"));
    assert!(worker.contains("const prefix = `amper ${self.registration.scope} `;"));
    assert!(worker.contains("keys.filter(key => key.startsWith(prefix))"));
    assert!(worker.contains("self.registration.unregister()"));
    assert!(!worker.contains("fetch"));
    Ok(())
}

#[test]
fn installation_checks_every_url_including_the_start_page() -> io::Result<()> {
    let out = tempfile::tempdir()?;
    fs::write(out.path().join("index.html"), "abc")?;
    fs::write(out.path().join("a b.wasm"), "")?;
    write(out.path(), "", "#000000", &[])?;
    let worker = fs::read_to_string(out.path().join(WORKER))?;
    let json = worker.split_once("const INTEGRITY = ").unwrap().1;
    let hashes: serde_json::Value = serde_json::from_str(json.split_once(';').unwrap().0)?;
    assert_eq!(hashes.as_object().unwrap().len(), 5);
    assert_eq!(
        hashes["./"],
        "sha256-ungWv48Bz+pBQUDeXa4iI7ADYaOWF3qctBD/YfIAFa0="
    );
    assert_eq!(hashes["./index.html"], hashes["./"]);
    assert_eq!(
        hashes["./a%20b.wasm"],
        "sha256-47DEQpj8HBSa+/TImW+5JCeuQeRkm5NMpJWZG3hSuFU="
    );
    assert!(worker.contains("integrity: INTEGRITY[file]"));
    Ok(())
}
