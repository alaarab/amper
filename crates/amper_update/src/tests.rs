use crate::*;
use std::{
    fs,
    io::{self, Write},
    path::{Path, PathBuf},
    sync::atomic::{AtomicU32, Ordering},
};

struct Dir(PathBuf);

impl Dir {
    fn new() -> Self {
        static NEXT: AtomicU32 = AtomicU32::new(0);
        let path = std::env::temp_dir().join(format!(
            "amper-update-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        let _ = fs::remove_dir_all(&path);
        fs::create_dir_all(&path).unwrap();
        Self(path)
    }

    fn write(&self, path: &str, contents: &str) {
        let path = self.0.join(path);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, contents).unwrap();
    }

    fn read(&self, path: &str) -> String {
        fs::read_to_string(self.0.join(path)).unwrap()
    }
}

impl Drop for Dir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

/// A release directory laid out as the server keeps it.
fn release(files: &[(&str, &str)], version: &str) -> (Dir, Manifest) {
    let dir = Dir::new();
    for (path, contents) in files {
        dir.write(&format!("files/{path}"), contents);
    }
    let manifest = Manifest::scan(&dir.0.join("files"), version, |_| false).unwrap();
    fs::write(dir.0.join("manifest.json"), manifest.to_json()).unwrap();
    (dir, manifest)
}

/// Fetches from a [Release] the way a client would over HTTP.
fn fetch_from(release: &Release) -> impl FnMut(&FileEntry, &mut dyn Write) -> io::Result<()> {
    move |entry, out| match release.get(&format!("{FILES_PREFIX}{}", entry.sha256), &[]) {
        Some(Response::File { path, .. }) => out.write_all(&fs::read(path)?),
        _ => Err(io::ErrorKind::NotFound.into()),
    }
}

fn update(install: &Path, release_dir: &Path) -> io::Result<Plan> {
    let release = Release::new(release_dir);
    let remote = release.manifest()?;
    let plan = plan(install, &remote)?;
    download(install, &plan, &mut fetch_from(&release), &mut |_| {})?;
    apply(install, &remote, &plan)?;
    Ok(plan)
}

#[test]
fn safe_paths_stay_inside_the_install_on_every_platform() {
    for good in [
        "game.exe",
        "data/races/ember.json",
        "assets/units/a b/x.zpak",
    ] {
        assert!(safe_path(good).is_some(), "{good}");
    }
    for bad in [
        "",
        "/etc/passwd",
        "../x",
        "a/../../x",
        "a/./b",
        "a//b",
        "a/",
        "C:/x",
        "c:x",
        "a\\..\\b",
        "con",
        "data/NUL.txt",
        "COM1",
        "lpt9.log",
        "x.",
        "x ",
        " x",
        "a\0b",
        "a?b",
        "a|b",
        "a<b",
    ] {
        assert!(safe_path(bad).is_none(), "{bad:?}");
    }
    assert!(safe_path(&"a".repeat(241)).is_none());
}

#[test]
fn manifests_with_unsafe_or_ambiguous_entries_are_refused() {
    let entry = |path: &str, sha: &str| {
        format!(r#"{{"version":"v1","files":[{{"path":"{path}","size":1,"sha256":"{sha}"}}]}}"#)
    };
    let sha = "a".repeat(64);
    assert!(Manifest::parse(entry("ok.txt", &sha).as_bytes()).is_ok());
    for bad in [
        entry("../ok.txt", &sha),
        entry("update-manifest.json", &sha),
        entry("update-staging/x", &sha),
        entry("game.exe.update-old", &sha),
        entry("ok.txt", &"A".repeat(64)),
        entry("ok.txt", "abc"),
        format!(
            r#"{{"version":"v1","files":[{{"path":"A.txt","size":1,"sha256":"{sha}"}},{{"path":"a.txt","size":1,"sha256":"{sha}"}}]}}"#
        ),
        r#"{"version":"","files":[]}"#.to_owned(),
        r#"{"version":"v 1","files":[]}"#.to_owned(),
        r#"{"version":"v1","pins":["nothex"],"files":[]}"#.to_owned(),
    ] {
        assert!(Manifest::parse(bad.as_bytes()).is_err(), "{bad}");
    }
}

#[test]
fn the_release_answers_only_its_manifest_and_listed_hashes() {
    let (dir, manifest) = release(&[("game.exe", "new exe"), ("data/a.json", "{}")], "v2");
    dir.write("secret.txt", "not listed");
    let release = Release::new(&dir.0);
    let pin = "b".repeat(64);
    let Some(Response::Json(json)) = release.get(MANIFEST_PATH, std::slice::from_ref(&pin)) else {
        panic!("manifest not served");
    };
    let served = Manifest::parse(&json).unwrap();
    assert_eq!(served.pins, vec![pin]);
    assert_eq!(served.files, manifest.files);

    let exe = manifest.get("game.exe").unwrap();
    assert_eq!(
        release.get(&format!("{FILES_PREFIX}{}", exe.sha256), &[]),
        Some(Response::File {
            path: dir.0.join("files").join("game.exe"),
            size: 7
        })
    );
    let unlisted = hash_file(&dir.0.join("secret.txt")).unwrap();
    for path in [
        format!("{FILES_PREFIX}{unlisted}"),
        format!("{FILES_PREFIX}{}", exe.sha256.to_uppercase()),
        format!("{FILES_PREFIX}../secret.txt"),
        "/update/files/".into(),
        "/update/".into(),
        "/secret.txt".into(),
        "/update/manifest.json?x".into(),
    ] {
        assert_eq!(release.get(&path, &[]), None, "{path}");
    }

    // A publish replaces the manifest; the next request sees it.
    let next = republish(&dir, &[("game.exe", "newer exe")], "v3");
    assert_eq!(release.manifest().unwrap().version, "v3");
    let newer = &next.get("game.exe").unwrap().sha256;
    assert!(
        release
            .get(&format!("{FILES_PREFIX}{newer}"), &[])
            .is_some()
    );
    assert_eq!(
        release.get(&format!("{FILES_PREFIX}{}", exe.sha256), &[]),
        None
    );
}

fn republish(dir: &Dir, files: &[(&str, &str)], version: &str) -> Manifest {
    for (path, contents) in files {
        dir.write(&format!("files/{path}"), contents);
    }
    let manifest = Manifest::scan(&dir.0.join("files"), version, |_| false).unwrap();
    // A different length, so the reload does not depend on the clock's resolution.
    let mut json = manifest.to_json();
    json.extend_from_slice(b"\n\n");
    fs::write(dir.0.join("manifest.json"), json).unwrap();
    manifest
}

#[test]
fn an_update_downloads_only_changed_files_and_records_the_release() {
    let (release_dir, _) = release(
        &[
            ("game.exe", "exe v2"),
            ("data/same.json", "same"),
            ("data/new.json", "new"),
        ],
        "v2",
    );
    let install = Dir::new();
    install.write("game.exe", "exe v1");
    install.write("data/same.json", "same");
    install.write("server.txt", "kept: not in the release");

    let applied = update(&install.0, &release_dir.0).unwrap();
    let mut changed: Vec<_> = applied.files.iter().map(|f| f.path.as_str()).collect();
    changed.sort();
    assert_eq!(changed, ["data/new.json", "game.exe"]);
    assert_eq!(install.read("game.exe"), "exe v2");
    assert_eq!(install.read("data/new.json"), "new");
    assert_eq!(install.read("server.txt"), "kept: not in the release");
    // The running exe was renamed aside, not overwritten; the next start removes it.
    assert_eq!(install.read("game.exe.update-old"), "exe v1");
    assert!(!install.0.join(STAGING_DIR).exists());
    cleanup(&install.0);
    assert!(!install.0.join("game.exe.update-old").exists());

    // Now current: the recorded manifest answers without reading the files again.
    let remote = Release::new(&release_dir.0).manifest().unwrap();
    assert!(plan(&install.0, &remote).unwrap().is_empty());
    assert_eq!(
        Manifest::parse(&fs::read(install.0.join(LOCAL_MANIFEST)).unwrap()).unwrap(),
        *remote
    );
}

#[test]
fn a_bad_download_changes_nothing() {
    let (release_dir, _) = release(&[("game.exe", "exe v2"), ("data/a.json", "a2")], "v2");
    let install = Dir::new();
    install.write("game.exe", "exe v1");
    install.write("data/a.json", "a1");
    let remote = Release::new(&release_dir.0).manifest().unwrap();
    let plan = plan(&install.0, &remote).unwrap();
    for body in ["exe v", "exe v22", "exe v3"] {
        let mut fetch = |_: &FileEntry, out: &mut dyn Write| out.write_all(body.as_bytes());
        assert!(
            download(&install.0, &plan, &mut fetch, &mut |_| {}).is_err(),
            "{body}"
        );
        assert!(!install.0.join(STAGING_DIR).exists());
    }
    let mut fail = |_: &FileEntry, _: &mut dyn Write| Err(io::ErrorKind::TimedOut.into());
    assert!(download(&install.0, &plan, &mut fail, &mut |_| {}).is_err());
    assert_eq!(install.read("game.exe"), "exe v1");
    assert_eq!(install.read("data/a.json"), "a1");
    assert!(!install.0.join(LOCAL_MANIFEST).exists());
}

/// A connection that sends at most `cut` bytes at a time and then drops, and the offsets asked.
fn cut_fetch<'a>(
    release: &'a Release,
    cut: &'a mut usize,
    asked: &'a mut Vec<(String, u64)>,
) -> impl FnMut(&FileEntry, u64, &mut dyn Write) -> io::Result<()> + 'a {
    move |entry, offset, out| {
        asked.push((entry.path.clone(), offset));
        let Some(Response::File { path, .. }) =
            release.get(&format!("{FILES_PREFIX}{}", entry.sha256), &[])
        else {
            return Err(io::ErrorKind::NotFound.into());
        };
        let body = fs::read(path)?;
        let rest = &body[offset as usize..];
        let sent = rest.len().min(*cut);
        out.write_all(&rest[..sent])?;
        *cut -= sent;
        if sent < rest.len() {
            return Err(io::ErrorKind::ConnectionReset.into());
        }
        Ok(())
    }
}

#[test]
fn a_cut_download_continues_on_the_next_try() {
    let (release_dir, _) = release(&[("a.pak", "0123456789"), ("b.pak", "abcdefghij")], "v2");
    let install = Dir::new();
    let release = Release::new(&release_dir.0);
    let remote = release.manifest().unwrap();
    let plan = plan(&install.0, &remote).unwrap();
    let mut asked = Vec::new();
    let mut totals = Vec::new();
    // The first file and four bytes of the second, then three more, then the rest.
    for mut cut in [14, 3, 100] {
        let mut total = 0;
        let mut fetch = cut_fetch(&release, &mut cut, &mut asked);
        let result = download_resumable(&install.0, &plan, &mut fetch, &mut |n| total += n);
        drop(fetch);
        totals.push((result.is_ok(), total));
    }
    let asked: Vec<_> = asked
        .iter()
        .map(|(path, at)| (path.as_str(), *at))
        .collect();
    assert_eq!(
        asked,
        [("a.pak", 0), ("b.pak", 0), ("b.pak", 4), ("b.pak", 7)]
    );
    // Progress counts what was already here, so every try starts where the last one stopped.
    assert_eq!(totals, [(false, 14), (false, 17), (true, 20)]);
    apply(&install.0, &remote, &plan).unwrap();
    assert_eq!(install.read("b.pak"), "abcdefghij");
    assert!(!install.0.join(STAGING_DIR).exists());
}

#[test]
fn a_kept_part_that_does_not_match_is_fetched_from_the_start() {
    let (release_dir, manifest) = release(&[("a.pak", "0123456789")], "v2");
    let install = Dir::new();
    let release = Release::new(&release_dir.0);
    let plan = plan(&install.0, &release.manifest().unwrap()).unwrap();
    let sha = &manifest.files[0].sha256;
    let (staged, part) = (
        format!("{STAGING_DIR}/{sha}"),
        format!("{STAGING_DIR}/{sha}.part"),
    );
    // A damaged part, a damaged finished file, one longer than listed, and another release's.
    for (path, contents, offsets) in [
        (&part, "01x", &[3, 0][..]),
        (&staged, "0123456x89", &[0]),
        (&part, "0123456789+", &[0]),
        (&format!("{STAGING_DIR}/other.part"), "abc", &[0]),
        // Whole, but the game stopped before it was checked.
        (&part, "0123456789", &[]),
    ] {
        install.write(path, contents);
        let (mut cut, mut asked, mut total) = (100, Vec::new(), 0);
        let mut fetch = cut_fetch(&release, &mut cut, &mut asked);
        download_resumable(&install.0, &plan, &mut fetch, &mut |n| total += n).unwrap();
        drop(fetch);
        let asked: Vec<u64> = asked.iter().map(|(_, at)| *at).collect();
        assert_eq!(asked, offsets, "{path} {contents}");
        assert_eq!(total, 10, "{path} {contents}");
        let left: Vec<_> = fs::read_dir(install.0.join(STAGING_DIR))
            .unwrap()
            .map(|item| item.unwrap().file_name())
            .collect();
        assert_eq!(left, [sha.as_str()]);
        assert_eq!(install.read(&staged), "0123456789");
        fs::remove_dir_all(install.0.join(STAGING_DIR)).unwrap();
    }
    // A server that keeps sending the wrong bytes fails, and leaves nothing to continue.
    let mut wrong = |_: &FileEntry, _: u64, out: &mut dyn Write| out.write_all(b"xxxxxxxxxx");
    assert!(download_resumable(&install.0, &plan, &mut wrong, &mut |_| {}).is_err());
    let staging = fs::read_dir(install.0.join(STAGING_DIR)).unwrap();
    assert_eq!(staging.count(), 0);
}

#[test]
fn a_swap_that_fails_partway_puts_every_file_back() {
    let (release_dir, _) = release(&[("a.exe", "a2"), ("b/c.json", "c2")], "v2");
    let install = Dir::new();
    install.write("a.exe", "a1");
    // `b` is a file where the release needs a directory, so placing b/c.json fails after
    // a.exe has already been swapped.
    install.write("b", "in the way");
    let release = Release::new(&release_dir.0);
    let remote = release.manifest().unwrap();
    let plan = plan(&install.0, &remote).unwrap();
    download(&install.0, &plan, &mut fetch_from(&release), &mut |_| {}).unwrap();
    assert!(apply(&install.0, &remote, &plan).is_err());
    assert_eq!(install.read("a.exe"), "a1");
    assert_eq!(install.read("b"), "in the way");
    assert!(!install.0.join("a.exe.update-old").exists());
    assert!(!install.0.join(LOCAL_MANIFEST).exists());
}

#[test]
fn identical_files_at_two_paths_download_once() {
    let (release_dir, _) = release(&[("x/a.bin", "same"), ("y/b.bin", "same")], "v2");
    let install = Dir::new();
    let release = Release::new(&release_dir.0);
    let remote = release.manifest().unwrap();
    let plan = plan(&install.0, &remote).unwrap();
    let mut fetches = 0;
    let mut inner = fetch_from(&release);
    let mut fetch = |entry: &FileEntry, out: &mut dyn Write| {
        fetches += 1;
        inner(entry, out)
    };
    let mut bytes = 0;
    download(&install.0, &plan, &mut fetch, &mut |n| bytes += n).unwrap();
    assert_eq!((fetches, bytes), (1, 4));
    apply(&install.0, &remote, &plan).unwrap();
    assert_eq!(install.read("x/a.bin"), "same");
    assert_eq!(install.read("y/b.bin"), "same");
}

#[cfg(unix)]
#[test]
fn a_replaced_executable_stays_executable() {
    use std::os::unix::fs::PermissionsExt;
    let (release_dir, _) = release(&[("game", "v2")], "v2");
    let install = Dir::new();
    install.write("game", "v1");
    fs::set_permissions(install.0.join("game"), fs::Permissions::from_mode(0o755)).unwrap();
    update(&install.0, &release_dir.0).unwrap();
    assert_eq!(install.read("game"), "v2");
    let mode = fs::metadata(install.0.join("game"))
        .unwrap()
        .permissions()
        .mode();
    assert_eq!(mode & 0o777, 0o755);
}

#[test]
fn region_lists_follow_the_documented_format_and_hide_nothing_they_need() {
    let pin = "a".repeat(64);
    let json = format!(
        r#"[{{"label":"US West","tag":"USW","address":"203.0.113.10:4434","certHash":"{pin}"}},
            {{"label":"EU","address":"eu.example:4433","profiles":true}}]"#
    );
    let regions = parse_regions(&json).unwrap();
    assert_eq!((regions[0].short(), regions[1].short()), ("USW", "EU"));
    assert_eq!(regions[0].pins(), vec![pin.clone()]);
    assert_eq!(parse_regions(&regions_json(&regions)).unwrap(), regions);
    let one = |entry: &str| parse_regions(&format!("[{entry}]"));
    for bad in [
        r#"{"label":"","address":"a:1"}"#,
        r#"{"label":" US","address":"a:1"}"#,
        r#"{"label":"A label longer than twenty","address":"a:1"}"#,
        r#"{"label":"US","tag":"US-W","address":"a:1"}"#,
        r#"{"label":"US","address":"a"}"#,
        r#"{"label":"US","address":"a:0"}"#,
        r#"{"label":"US","address":"http://a:1"}"#,
        r#"{"label":"US","address":"a:1","certHash":"abc"}"#,
    ] {
        assert!(one(bad).is_err(), "{bad}");
    }
    let four = r#"[{"label":"A","address":"a:1"},{"label":"B","address":"b:1"},{"label":"C","address":"c:1"},{"label":"D","address":"d:1"}]"#;
    assert!(parse_regions(four).is_err());
    assert!(
        parse_regions(r#"[{"label":"A","address":"a:1"},{"label":"a","address":"b:1"}]"#).is_err()
    );
    assert!(
        parse_regions(r#"[{"label":"A","address":"a:1"},{"label":"B","address":"A:1"}]"#).is_err()
    );
}

#[test]
fn the_manifest_carries_regions_renewed_by_the_servers_own_pins() {
    let (dir, _) = release(&[("game.exe", "exe")], "v1");
    let (old, next, other) = ("a".repeat(64), "b".repeat(64), "c".repeat(64));
    fs::write(
        dir.0.join("regions.json"),
        format!(
            r#"[{{"label":"US","address":"us:4434","certHash":"{old}","nextCertHash":"{next}"}},
                {{"label":"EU","address":"eu:4434","certHash":"{other}"}}]"#
        ),
    )
    .unwrap();
    let release = Release::new(&dir.0);
    let served = |pins: &[String]| match release.get(MANIFEST_PATH, pins) {
        Some(Response::Json(json)) => Manifest::parse(&json).unwrap(),
        other => panic!("{other:?}"),
    };
    // Before the switch: unchanged.
    let regions = served(&[old.clone(), next.clone()]).regions;
    assert_eq!(regions[0].pins(), vec![old.clone(), next.clone()]);
    // After it: the server's current pin was the region's next one, so the region follows;
    // the other region is another server and keeps its own.
    let regions = served(std::slice::from_ref(&next)).regions;
    assert_eq!(regions[0].pins(), vec![next.clone()]);
    assert_eq!(regions[1].pins(), vec![other]);
    // A pin no region trusts renews nothing.
    let regions = served(&["d".repeat(64)]).regions;
    assert_eq!(regions[0].pins(), vec![old, next]);
}

#[test]
fn files_a_release_drops_leave_the_install_and_others_stay() {
    let (dir, _) = release(
        &[
            ("game.exe", "exe v1"),
            ("assets/unit-aaaa.pak", "old pack"),
            ("assets/old/only.txt", "gone next time"),
            ("Data/Names.json", "names"),
        ],
        "v1",
    );
    let install = Dir::new();
    install.write("settings.json", "the player's own");
    install.write("assets/old/mine.txt", "also the player's");
    update(&install.0, &dir.0).unwrap();
    assert_eq!(install.read("assets/unit-aaaa.pak"), "old pack");

    // The pack is renamed with its contents, one file is dropped, one changes only in case.
    for gone in [
        "assets/unit-aaaa.pak",
        "assets/old/only.txt",
        "Data/Names.json",
    ] {
        fs::remove_file(dir.0.join("files").join(gone)).unwrap();
    }
    let files = [
        ("game.exe", "exe v1"),
        ("assets/unit-bbbb.pak", "new pack"),
        ("data/names.json", "names"),
    ];
    republish(&dir, &files, "v2");
    let plan = update(&install.0, &dir.0).unwrap();
    assert_eq!(
        plan.removed,
        ["assets/old/only.txt", "assets/unit-aaaa.pak"]
    );
    assert!(!install.0.join("assets/unit-aaaa.pak").exists());
    assert!(!install.0.join("assets/old/only.txt").exists());
    assert_eq!(install.read("assets/unit-bbbb.pak"), "new pack");
    // A directory with someone else's file in it stays, and so does that file.
    assert_eq!(install.read("assets/old/mine.txt"), "also the player's");
    assert_eq!(install.read("settings.json"), "the player's own");

    // A release that only drops a file is still an update, and empties its directory.
    fs::remove_file(dir.0.join("files/assets/unit-bbbb.pak")).unwrap();
    republish(&dir, &files[..1], "v3");
    fs::remove_file(install.0.join("assets/old/mine.txt")).unwrap();
    let remote = Release::new(&dir.0).manifest().unwrap();
    let plan = crate::plan(&install.0, &remote).unwrap();
    assert!(plan.files.is_empty() && !plan.is_empty());
    update(&install.0, &dir.0).unwrap();
    assert!(!install.0.join("assets/unit-bbbb.pak").exists());
    assert!(install.0.join("assets").is_dir(), "assets/old is not empty");
    assert!(crate::plan(&install.0, &remote).unwrap().is_empty());
}

#[test]
fn each_platform_is_served_its_own_release() {
    let root = Dir::new();
    let mut hashes = Vec::new();
    for (platform, exe) in [("linux", "game"), ("windows", "game.exe")] {
        root.write(&format!("{platform}/files/{exe}"), platform);
        root.write(&format!("{platform}/files/data/shared.json"), "shared");
        let files = root.0.join(platform).join("files");
        let manifest = Manifest::scan(&files, "v1", |_| false).unwrap();
        fs::write(
            root.0.join(platform).join("manifest.json"),
            manifest.to_json(),
        )
        .unwrap();
        hashes.push(manifest.get(exe).unwrap().sha256.clone());
    }
    let releases = Releases::new(&root.0);
    for (platform, exe, hash) in [
        ("linux", "game", &hashes[0]),
        ("windows", "game.exe", &hashes[1]),
    ] {
        let Some(Response::Json(json)) = releases.get(&manifest_path(platform), &[]) else {
            panic!("{platform} manifest not served");
        };
        assert!(Manifest::parse(&json).unwrap().get(exe).is_some());
        assert_eq!(
            releases.get(&file_path(platform, hash), &[]),
            Some(Response::File {
                path: root.0.join(platform).join("files").join(exe),
                size: platform.len() as u64
            })
        );
    }
    // One platform's file is not found under another, and a platform is never a path.
    assert_eq!(releases.get(&file_path("linux", &hashes[1]), &[]), None);
    for path in [
        manifest_path("macos"),
        manifest_path(".."),
        manifest_path("Linux"),
        manifest_path(""),
        MANIFEST_PATH.to_owned(),
        "/update/linux".into(),
        "/linux/manifest.json".into(),
    ] {
        assert_eq!(releases.get(&path, &[]), None, "{path}");
    }
    assert!(["linux", "windows", "macos"].contains(&PLATFORM));
}

/// What a game deployed before per-platform releases and removal relies on: the single-release
/// paths, and an install where only the release's own files ever leave.
#[test]
fn a_single_release_keeps_its_paths_and_removal_spares_what_no_release_listed() {
    assert_eq!(MANIFEST_PATH, "/update/manifest.json");
    assert_eq!(FILES_PREFIX, "/update/files/");
    let (dir, manifest) = release(&[("game.exe", "exe v1"), ("data/a.json", "a")], "v1");
    let served = Release::new(&dir.0);
    assert!(matches!(
        served.get("/update/manifest.json", &[]),
        Some(Response::Json(_))
    ));
    let hash = &manifest.get("game.exe").unwrap().sha256;
    assert_eq!(
        served.get(&format!("/update/files/{hash}"), &[]),
        Some(Response::File {
            path: dir.0.join("files/game.exe"),
            size: 6
        })
    );

    // An install that has never recorded a release: nothing is removed, whatever is in it.
    let install = Dir::new();
    let own = [
        ("settings.json", "settings"),
        ("game.log", "log"),
        ("saves/slot1.sav", "save"),
        ("data/mods/mine.json", "mod"),
        ("regions.json", "[]"),
    ];
    for (path, contents) in own {
        install.write(path, contents);
    }
    let plan = update(&install.0, &dir.0).unwrap();
    assert!(plan.removed.is_empty(), "{:?}", plan.removed);

    // The next release drops a listed file from the directory the player's file is in.
    fs::remove_file(dir.0.join("files/data/a.json")).unwrap();
    republish(&dir, &[("game.exe", "exe v2")], "v2");
    let plan = update(&install.0, &dir.0).unwrap();
    assert_eq!(plan.removed, ["data/a.json"]);
    assert!(!install.0.join("data/a.json").exists());
    for (path, contents) in own {
        assert_eq!(install.read(path), contents, "{path}");
    }
    assert_eq!(install.read("game.exe"), "exe v2");
}

#[test]
fn clients_accept_only_manifests_signed_by_a_release_key() {
    let seed = [7; 32];
    let key = Manifest::public_key(&seed);
    let (dir, mut manifest) = release(&[("game.exe", "new exe")], "v3");
    assert!(
        Manifest::parse_signed(&manifest.to_json(), &[key]).is_err(),
        "unsigned"
    );
    manifest.sign(&seed);
    fs::write(dir.0.join("manifest.json"), manifest.to_json()).unwrap();

    // The server fills in its pins and regions without the key; the signature still holds.
    let pin = "c".repeat(64);
    let Some(Response::Json(json)) =
        Release::new(&dir.0).get(MANIFEST_PATH, std::slice::from_ref(&pin))
    else {
        panic!("manifest not served");
    };
    let served = Manifest::parse_signed(&json, &[Manifest::public_key(&[1; 32]), key]).unwrap();
    assert_eq!(
        (served.pins, served.files),
        (vec![pin], manifest.files.clone())
    );

    assert!(Manifest::parse_signed(&json, &[Manifest::public_key(&[1; 32])]).is_err());
    let mut swapped = manifest.clone();
    swapped.files[0].sha256 = "0".repeat(64);
    assert!(
        Manifest::parse_signed(&swapped.to_json(), &[key]).is_err(),
        "file swapped"
    );
    let mut renamed = manifest.clone();
    renamed.version = "v4".into();
    assert!(
        Manifest::parse_signed(&renamed.to_json(), &[key]).is_err(),
        "version changed"
    );
    let mut moved = manifest.clone();
    moved.files[0].path = "other.exe".into();
    assert!(
        Manifest::parse_signed(&moved.to_json(), &[key]).is_err(),
        "path changed"
    );
    let mut grown = manifest.clone();
    grown.files[0].size += 1;
    assert!(
        Manifest::parse_signed(&grown.to_json(), &[key]).is_err(),
        "size changed"
    );
    let signature = manifest.signature.clone().unwrap();
    for bad in [
        "zz".repeat(64),
        signature[..126].to_owned(),
        signature.to_uppercase(),
        "0".repeat(128),
        format!("{}00", &signature[..126]),
    ] {
        let mut garbled = manifest.clone();
        garbled.signature = Some(bad.clone());
        assert!(
            Manifest::parse_signed(&garbled.to_json(), &[key]).is_err(),
            "{bad}"
        );
    }
}

/// Runs in a child test process with `AMPER_NO_UPDATE=1`, since the variable is per process.
#[test]
fn amper_no_update_leaves_the_install_as_it_is() {
    let name = "tests::amper_no_update_leaves_the_install_as_it_is";
    if !updates_off() {
        let status = std::process::Command::new(std::env::current_exe().unwrap())
            .args(["--exact", name, "--test-threads=1"])
            .env(NO_UPDATE_ENV, "1")
            .status()
            .unwrap();
        assert!(
            status.success(),
            "the child run with {NO_UPDATE_ENV}=1 failed"
        );
        return;
    }
    let (release_dir, remote) = release(&[("game.exe", "new build")], "2.0");
    let install = Dir::new();
    install.write("game.exe", "build under test");

    let plan = plan(&install.0, &remote).unwrap();
    assert!(plan.is_empty(), "a game must see its build as current");

    let full = Plan {
        version: remote.version.clone(),
        bytes: remote.files[0].size,
        files: remote.files.clone(),
        removed: Vec::new(),
    };
    let release = Release::new(&release_dir.0);
    assert!(download(&install.0, &full, &mut fetch_from(&release), &mut |_| {}).is_err());
    assert!(apply(&install.0, &remote, &full).is_err());
    assert_eq!(install.read("game.exe"), "build under test");
    assert!(!install.0.join(STAGING_DIR).exists());
}
