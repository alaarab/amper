use crate::{
    swap::{
        BRIEF_TRIES, JOURNAL, Recovered, Repair, Swap, lock, repair, take_name, undo_waiting,
        unprotected,
    },
    *,
};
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
fn a_failed_hand_over_still_allows_another_install() {
    let exe = std::env::current_exe().unwrap();
    if std::env::var_os("AMPER_UPDATE_FAILED").is_none() {
        let status = std::process::Command::new(exe)
            .args([
                "--exact",
                "tests::a_failed_hand_over_still_allows_another_install",
            ])
            .env("AMPER_UPDATE_FAILED", "1")
            .status()
            .unwrap();
        assert!(status.success());
        return;
    }

    assert!(swap::hand_over_failed(exe.parent().unwrap()));
    let (release, _) = release(&[("data.pak", "new")], "2");
    let other = Dir::new();
    update(&other.0, &release.0).unwrap();
    assert_eq!(other.read("data.pak"), "new");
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
    // The old exe is kept beside the new one; the next start removes it.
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
fn a_second_download_cannot_remove_or_prune_an_active_part() {
    let install = Dir::new();
    let (_first, v1) = release(&[("data", "first")], "1");
    let (_second, v2) = release(&[("data", "replacement")], "2");
    let dir = &install.0;
    let active = plan(dir, &v1).unwrap();
    let other = plan(dir, &v2).unwrap();
    let mut fetch = |_: &FileEntry, out: &mut dyn Write| {
        out.write_all(b"fi")?;
        let err = download(
            dir,
            &other,
            &mut |_, _| panic!("second download started"),
            &mut |_| {},
        )
        .unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::WouldBlock);
        let err = download_resumable(
            dir,
            &other,
            &mut |_, _, _| panic!("second download resumed"),
            &mut |_| {},
        )
        .unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::WouldBlock);
        out.write_all(b"rst")
    };
    download(dir, &active, &mut fetch, &mut |_| {}).unwrap();
    apply(dir, &v1, &active).unwrap();
    assert_eq!(install.read("data"), "first");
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
fn a_release_without_the_running_program_changes_nothing() {
    let install = Dir::new();
    install.write(GAME, "1");
    let remote = Manifest::scan(&Dir::new().0, "2", |_| false).unwrap();
    let plan = Plan {
        version: "2".into(),
        files: Vec::new(),
        bytes: 0,
        removed: vec![GAME.to_ascii_uppercase()],
    };
    let begin = |program| Swap::begin(&install.0, &remote, &plan, program, false, &mut || Ok(()));
    assert!(begin(Some(GAME)).is_err());
    assert!(!install.0.join(JOURNAL).exists());
    // For a launcher that updates another folder it is a file like any other.
    assert!(begin(None).is_ok());
}

/// A build copied from an archive has no applied manifest, so nothing lists its old program.
#[test]
fn a_copied_install_does_not_run_its_old_program_on_the_files_of_a_renamed_one() {
    let (v2, _) = release(&[("a.pak", "a2"), ("new-game", "exe v2")], "v2");
    let remote = Release::new(&v2.0).manifest().unwrap();
    let begin = |files: &[(&str, &str)], program: &str| {
        let install = Dir::new();
        for (path, contents) in files {
            install.write(path, contents);
        }
        let plan = plan(&install.0, &remote).unwrap();
        let begun = Swap::begin(
            &install.0,
            &remote,
            &plan,
            Some(program),
            false,
            &mut || Ok(()),
        );
        assert_eq!(begun.is_ok(), install.0.join(JOURNAL).exists());
        begun.is_ok()
    };
    assert!(!begin(&[("a.pak", "a1"), ("game", "exe v1")], "game"));
    // A launcher beside the game is not part of the release, before and after it installed it.
    assert!(begin(&[("launcher", "l")], "launcher"));
    let installed = [("a.pak", "a1"), ("launcher", "l"), ("new-game", "exe v1")];
    assert!(begin(&installed, "launcher"));
}

#[test]
fn a_release_cannot_list_the_updaters_own_files() {
    for name in [
        "update-manifest.json.tmp",
        "Update-Manifest.JSON.pending",
        "a.pak.UPDATE-NEW",
        "maps.update-kept/custom.map",
        "mods/maps.1.Update-Kept/deep/custom.map",
    ] {
        let dir = Dir::new();
        dir.write(name, "x");
        let manifest = Manifest::scan(&dir.0, "1", |_| false).unwrap();
        assert!(manifest.files.is_empty(), "{name}");
        // Nor can a manifest that something else wrote.
        let mut listed = manifest;
        listed.files.push(FileEntry {
            path: name.into(),
            size: 1,
            sha256: "0".repeat(64),
        });
        assert!(Manifest::parse(&listed.to_json()).is_err(), "{name}");
    }
}

#[test]
fn a_release_lists_the_size_of_a_file_that_is_still_open() {
    let dir = Dir::new();
    fs::write(dir.0.join("game"), "0123456789").unwrap();
    let mut open = fs::File::options()
        .append(true)
        .open(dir.0.join("game"))
        .unwrap();
    open.write_all(b"more").unwrap();
    let manifest = Manifest::scan(&dir.0, "v1", |_| false).unwrap();
    assert_eq!(manifest.get("game").unwrap().size, 14);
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

/// Every file under `dir` with its contents, sorted.
fn contents(dir: &Path) -> Vec<(String, String)> {
    let mut files = Vec::new();
    let mut pending = vec![dir.to_owned()];
    while let Some(next) = pending.pop() {
        for item in fs::read_dir(next).unwrap() {
            let path = item.unwrap().path();
            if path.is_dir() {
                pending.push(path);
            } else {
                let name = path.strip_prefix(dir).unwrap().to_str().unwrap();
                files.push((name.replace('\\', "/"), fs::read_to_string(&path).unwrap()));
            }
        }
    }
    files.sort();
    files
}

/// Fails at the `count`-th step, as if the process stopped there.
fn stop_after(mut count: usize) -> impl FnMut() -> io::Result<()> {
    move || {
        count = count.checked_sub(1).ok_or(io::ErrorKind::Interrupted)?;
        Ok(())
    }
}

/// An install of v1 with v2 downloaded, and the plan between them.
fn ready_to_swap(v1: &Path, release: &Release) -> (Dir, std::sync::Arc<Manifest>, Plan) {
    let install = Dir::new();
    update(&install.0, v1).unwrap();
    cleanup(&install.0);
    let remote = release.manifest().unwrap();
    let plan = plan(&install.0, &remote).unwrap();
    download(&install.0, &plan, &mut fetch_from(release), &mut |_| {}).unwrap();
    (install, remote, plan)
}

#[test]
fn an_update_stopped_at_any_step_is_repaired_at_the_next_start() {
    let (v1, _) = release(
        &[
            ("a.pak", "a1"),
            ("game.exe", "exe v1"),
            ("gone/old.pak", "dropped"),
            ("z.pak", "z1"),
        ],
        "v1",
    );
    let (v2, _) = release(
        &[
            ("a.pak", "a2"),
            ("game.exe", "exe v2"),
            ("new/one.pak", "same"),
            ("new/two.pak", "same"),
            ("z.pak", "z2"),
        ],
        "v2",
    );
    let v2 = Release::new(&v2.0);
    // The whole install as either release leaves it, with nothing beside it.
    let [old, new] = [false, true].map(|swapped| {
        let (install, remote, plan) = ready_to_swap(&v1.0, &v2);
        if swapped {
            apply(&install.0, &remote, &plan).unwrap();
        }
        cleanup(&install.0);
        contents(&install.0)
    });
    assert_ne!(old, new);

    // Replaced while it runs, and on Windows, where the new program waits for it to close.
    // Each stop has an install of its own, so the workers share them out.
    const WORKERS: usize = 8;
    let try_stops = |waits: bool, first: usize| {
        let (mut undone, mut finished) = (0, 0);
        'stops: for stop in (first..).step_by(WORKERS) {
            // The repair can be stopped as well, at each of its own steps.
            for stop_repair in 0.. {
                let at = format!("waits {waits}, stopped at {stop}, repair at {stop_repair}");
                let (install, remote, plan) = ready_to_swap(&v1.0, &v2);
                let dir = &install.0;
                // The program is always whole, and new only once the rest is in place.
                let check = || match install.read("game.exe").as_str() {
                    "exe v1" => {}
                    "exe v2" => assert_eq!(install.read("z.pak"), "z2", "{at}"),
                    other => panic!("{at}: {other}"),
                };
                let rename = &mut |from: &Path, to: &Path| fs::rename(from, to);

                let mut step = stop_after(stop);
                let whole = Swap::begin(dir, &remote, &plan, Some("game.exe"), waits, &mut step)
                    .and_then(|swap| {
                        swap.place(dir, &mut step)?;
                        if swap.waits() {
                            drop(swap);
                            take_name(dir, 0, rename, &mut step).map(drop)
                        } else {
                            swap.finish(dir, &mut step)
                        }
                    })
                    .is_ok();
                check();
                let mut step = stop_after(stop_repair);
                let repaired = match repair(dir, Some("game.exe"), &mut step) {
                    Ok(Repair::HandOver(_)) => take_name(dir, 0, rename, &mut step).is_ok(),
                    result => result.is_ok(),
                };
                check();

                undo_waiting(dir).unwrap();
                cleanup(dir);
                let after = contents(dir);
                if after == old {
                    assert!(!whole, "{at}");
                    undone += 1;
                } else {
                    assert_eq!(after, new, "{at}");
                    finished += 1;
                }
                if whole {
                    break 'stops;
                }
                if repaired {
                    break;
                }
            }
        }
        (undone, finished)
    };
    for waits in [false, true] {
        let (undone, finished) = std::thread::scope(|scope| {
            let try_stops = &try_stops;
            let workers: Vec<_> = (0..WORKERS)
                .map(|first| scope.spawn(move || try_stops(waits, first)))
                .collect();
            workers
                .into_iter()
                .map(|worker| worker.join().unwrap())
                .fold((0, 0), |sum, one| (sum.0 + one.0, sum.1 + one.1))
        });
        assert!(undone > 0 && finished > 0);
    }
}

#[test]
fn recovery_preserves_a_replacement_at_a_dropped_path() {
    let (v1, _) = release(&[("a.pak", "old"), ("maps/one", "gone")], "v1");
    let (v2, _) = release(&[("a.pak", "new")], "v2");
    let (install, remote, plan) = ready_to_swap(&v1.0, &Release::new(&v2.0));
    let dir = &install.0;
    let swap = Swap::begin(dir, &remote, &plan, None, false, &mut || Ok(())).unwrap();
    swap.place(dir, &mut || Ok(())).unwrap();
    let dropped = dir.join("maps/one");
    let result = swap.finish(dir, &mut || {
        if dropped.exists() {
            Ok(())
        } else {
            Err(io::ErrorKind::Interrupted.into())
        }
    });
    assert_eq!(result.unwrap_err().kind(), io::ErrorKind::Interrupted);
    assert!(dir.join(JOURNAL).exists());
    install.write("maps/one", "mine");
    recover(dir).unwrap();
    recover(dir).unwrap();
    assert_eq!(install.read("maps/one"), "mine");
}

#[test]
fn recovery_preserves_a_replacement_at_a_planned_new_path() {
    let (v1, _) = release(&[("game.exe", "old")], "v1");
    let (v2, _) = release(&[("game.exe", "new"), ("maps/one", "data")], "v2");
    for placed in [false, true] {
        let (install, remote, plan) = ready_to_swap(&v1.0, &Release::new(&v2.0));
        let dir = &install.0;
        let swap =
            Swap::begin(dir, &remote, &plan, Some("game.exe"), true, &mut || Ok(())).unwrap();
        if placed {
            swap.place(dir, &mut || Ok(())).unwrap();
            assert_eq!(install.read("maps/one"), "data");
        }
        install.write("maps/one", "mine");
        assert_eq!(undo_waiting(dir).unwrap(), Recovered::Undone);
        assert_eq!(install.read("maps/one"), "mine");
        assert_eq!(install.read("game.exe"), "old");
    }
}

#[test]
fn finishing_a_directory_conversion_keeps_unknown_or_edited_files() {
    let (v1, _) = release(&[("maps", "packed")], "v1");
    let (v2, _) = release(&[("maps/one", "data")], "v2");
    for (legacy, contents) in [(false, "mine"), (true, "packed")] {
        let (install, remote, plan) = ready_to_swap(&v1.0, &Release::new(&v2.0));
        let dir = &install.0;
        install.write("maps", contents);
        install.write("maps.update-kept", "taken");
        let swap = Swap::begin(dir, &remote, &plan, None, false, &mut || Ok(())).unwrap();
        swap.place(dir, &mut || Ok(())).unwrap();
        if legacy {
            let path = dir.join(JOURNAL);
            let mut journal: serde_json::Value =
                serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
            journal.as_object_mut().unwrap().remove("removed_hashes");
            fs::write(path, journal.to_string()).unwrap();
            assert_eq!(recover(dir).unwrap(), Recovered::Finished);
        } else {
            swap.finish(dir, &mut || Ok(())).unwrap();
        }
        assert_eq!(recover(dir).unwrap(), Recovered::Nothing);
        assert_eq!(install.read("maps/one"), "data");
        assert_eq!(install.read("maps.update-kept"), "taken");
        assert_eq!(install.read("maps.1.update-kept"), contents);
    }
}

#[test]
fn rollback_keeps_edits_before_restoring_an_existing_file() {
    let (v1, _) = release(&[("game.exe", "old"), ("data", "before")], "v1");
    let (v2, _) = release(&[("game.exe", "new"), ("data", "after")], "v2");
    for blocked in [false, true] {
        let (install, remote, plan) = ready_to_swap(&v1.0, &Release::new(&v2.0));
        let dir = &install.0;
        let swap =
            Swap::begin(dir, &remote, &plan, Some("game.exe"), true, &mut || Ok(())).unwrap();
        swap.place(dir, &mut || Ok(())).unwrap();
        install.write("data", "mine");
        if blocked {
            install.write("data.update-kept", "taken");
            for n in 1..1000 {
                install.write(&format!("data.{n}.update-kept"), "taken");
            }
            assert!(undo_waiting(dir).is_err());
            assert!(dir.join(JOURNAL).exists());
            assert_eq!(install.read("data"), "mine");
            fs::remove_file(dir.join("data.update-kept")).unwrap();
        }
        let interrupted = repair(dir, None, &mut || {
            if dir.join("data.update-kept").exists() {
                Err(io::ErrorKind::Interrupted.into())
            } else {
                Ok(())
            }
        });
        assert!(interrupted.is_err());
        assert!(!dir.join("data").exists());
        assert_eq!(install.read("data.update-old"), "before");
        assert_eq!(recover(dir).unwrap(), Recovered::Undone);
        assert_eq!(recover(dir).unwrap(), Recovered::Nothing);
        assert_eq!(install.read("data"), "before");
        assert_eq!(install.read("data.update-kept"), "mine");
    }
}

#[test]
fn rollback_preserves_obstructions_in_both_directory_conversions() {
    for (before, after) in [("maps", "maps/one"), ("maps/one", "maps")] {
        let (v1, _) = release(&[("game.exe", "old"), (before, "original")], "v1");
        let (v2, _) = release(&[("game.exe", "new"), (after, "replacement")], "v2");
        let (install, remote, plan) = ready_to_swap(&v1.0, &Release::new(&v2.0));
        let dir = &install.0;
        let swap =
            Swap::begin(dir, &remote, &plan, Some("game.exe"), true, &mut || Ok(())).unwrap();
        swap.place(dir, &mut || Ok(())).unwrap();
        install.write(after, "edited");
        if before == "maps" {
            install.write("maps/custom", "extra");
        }
        let interrupted = repair(dir, None, &mut || {
            if dir.join("maps.update-kept").exists() {
                Err(io::ErrorKind::Interrupted.into())
            } else {
                Ok(())
            }
        });
        assert!(interrupted.is_err());
        assert!(!dir.join("maps").exists());
        assert!(dir.join(JOURNAL).exists());
        assert_eq!(recover(dir).unwrap(), Recovered::Undone);
        assert_eq!(recover(dir).unwrap(), Recovered::Nothing);
        assert_eq!(install.read(before), "original");
        if before == "maps" {
            assert_eq!(install.read("maps.update-kept/one"), "edited");
            assert_eq!(install.read("maps.update-kept/custom"), "extra");
        } else {
            assert_eq!(install.read("maps.update-kept"), "edited");
        }
    }
}

#[test]
fn recovery_retries_when_all_preservation_names_are_taken() {
    let (v1, _) = release(&[("maps/one", "one")], "v1");
    let (v2, _) = release(&[("maps", "packed")], "v2");
    let (install, remote, plan) = ready_to_swap(&v1.0, &Release::new(&v2.0));
    let dir = &install.0;
    install.write("maps/custom", "mine");
    install.write("maps.update-kept", "taken");
    for n in 1..1000 {
        install.write(&format!("maps.{n}.update-kept"), "taken");
    }
    let swap = Swap::begin(dir, &remote, &plan, None, false, &mut || Ok(())).unwrap();
    swap.place(dir, &mut || Ok(())).unwrap();
    assert!(swap.finish(dir, &mut || Ok(())).is_err());
    assert_eq!(install.read("maps.update-old/custom"), "mine");
    fs::remove_file(dir.join("maps.update-kept")).unwrap();
    recover(dir).unwrap();
    assert_eq!(install.read("maps.update-kept/custom"), "mine");
    assert!(!dir.join(JOURNAL).exists());
}

#[test]
fn dropped_files_go_only_once_the_release_is_recorded() {
    let (v1, _) = release(&[("a.pak", "a1"), ("gone.map", "dropped")], "v1");
    let (v2, _) = release(&[("a.pak", "a2")], "v2");
    let v2 = Release::new(&v2.0);
    for stop in 0.. {
        let (install, remote, plan) = ready_to_swap(&v1.0, &v2);
        let dir = &install.0;
        let mut step = stop_after(stop);
        let swap = Swap::begin(dir, &remote, &plan, None, false, &mut || Ok(())).unwrap();
        swap.place(dir, &mut || Ok(())).unwrap();
        let whole = swap.finish(dir, &mut step).is_ok();
        // The game runs after a stop here, and the next start tries again.
        let recorded = crate::swap::applied(dir).is_some_and(|local| local.version == "v2");
        assert!(
            recorded || dir.join("gone.map").exists(),
            "deleted before the record, stopped at {stop}"
        );
        if whole {
            assert!(!dir.join("gone.map").exists());
            break;
        }
    }
}

#[test]
fn a_waiting_program_is_handed_over_to_once_and_waits_for_the_old_one_to_close() {
    let (v1, _) = release(&[("a.pak", "a1"), ("game.exe", "exe v1")], "v1");
    let (v2, _) = release(&[("a.pak", "a2"), ("game.exe", "exe v2")], "v2");
    let v2 = Release::new(&v2.0);
    let waiting = || {
        let (install, remote, plan) = ready_to_swap(&v1.0, &v2);
        let dir = &install.0;
        let swap =
            Swap::begin(dir, &remote, &plan, Some("game.exe"), true, &mut || Ok(())).unwrap();
        swap.place(dir, &mut || Ok(())).unwrap();
        assert_eq!(install.read("game.exe"), "exe v1");
        assert_eq!(install.read("game.exe.update-new"), "exe v2");
        install
    };

    // The old program takes a moment to close.
    let install = waiting();
    let mut refusals = 2;
    let mut replace = |from: &Path, to: &Path| {
        if refusals > 0 {
            refusals -= 1;
            return Err(io::ErrorKind::PermissionDenied.into());
        }
        fs::rename(from, to)
    };
    let took = take_name(&install.0, 5, &mut replace, &mut || Ok(())).unwrap();
    assert_eq!((took, refusals), (Recovered::Finished, 0));
    assert_eq!(install.read("game.exe"), "exe v2");

    // It never does.
    let install = waiting();
    let mut refuse = |_: &Path, _: &Path| Err(io::ErrorKind::PermissionDenied.into());
    let took = take_name(&install.0, 1, &mut refuse, &mut || Ok(())).unwrap();
    assert_eq!(took, Recovered::Undone);
    assert_eq!(install.read("game.exe"), "exe v1");
    assert_eq!(install.read("a.pak"), "a1");

    // The new program was started but never got as far as taking the name.
    let install = waiting();
    let start = || repair(&install.0, Some("game.exe"), &mut || Ok(())).unwrap();
    assert!(matches!(start(), Repair::HandOver(program) if program.ends_with("game.exe")));
    assert!(matches!(start(), Repair::Done(Recovered::Undone)));
    assert_eq!(install.read("a.pak"), "a1");
    assert!(!install.0.join("game.exe.update-new").exists());
}

#[test]
fn a_damaged_journal_goes_by_the_manifest_and_the_backups() {
    let (v1, _) = release(&[("a.pak", "a1"), ("game.exe", "exe v1")], "v1");
    let (v2, _) = release(&[("a.pak", "a2"), ("game.exe", "exe v2")], "v2");
    let v2 = Release::new(&v2.0);
    let (install, remote, plan) = ready_to_swap(&v1.0, &v2);
    let dir = &install.0;
    let swap = Swap::begin(dir, &remote, &plan, Some("game.exe"), true, &mut || Ok(())).unwrap();
    swap.place(dir, &mut || Ok(())).unwrap();
    drop(swap);
    install.write(JOURNAL, "");

    // Without the backup nothing can be put back, and nothing changes.
    let backup = install.read("a.pak.update-old");
    install.write("a.pak.update-old", "damaged");
    assert_eq!(recover(dir).unwrap_err().kind(), io::ErrorKind::InvalidData);
    assert_eq!(install.read("a.pak"), "a2");

    install.write("a.pak.update-old", &backup);
    recover(dir).unwrap();
    assert_eq!(install.read("a.pak"), "a1");
    assert_eq!(install.read("game.exe"), "exe v1");
    assert!(!dir.join(JOURNAL).exists());
}

fn executable(path: &Path) {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(path, fs::Permissions::from_mode(0o755)).unwrap();
    }
    #[cfg(not(unix))]
    let _ = path;
}

/// Another test that starts a program at the same moment holds every open file for an instant,
/// also a copied program that was just written.
fn start(command: &mut std::process::Command) -> std::process::Child {
    // A file that stays busy ends in the panic below.
    for _ in 0..2000 {
        match command.spawn() {
            Err(error) if error.kind() == io::ErrorKind::ExecutableFileBusy => {
                // wall-clock: poll backoff, the system has no signal for a file that is free again
                std::thread::sleep(std::time::Duration::from_millis(5));
            }
            result => return result.unwrap(),
        }
    }
    panic!("the program is still busy");
}

const STARTS: &str = "starts.txt";
const GAME: &str = if cfg!(windows) { "game.exe" } else { "game" };

/// The game in [the_real_recover_starts_the_right_program_and_never_twice]: notes its name,
/// calls the real [recover] as the first thing, and notes what that returned.
#[test]
fn the_game_a_test_starts() {
    let exe = std::env::current_exe().unwrap();
    let name = exe.file_name().unwrap().to_str().unwrap().to_owned();
    if !name.starts_with("game") {
        return; // Run by the test suite itself.
    }
    let note = |line: &str| {
        let mut starts = fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(exe.with_file_name(STARTS))
            .unwrap();
        writeln!(starts, "{line}").unwrap();
    };
    note(&name);
    let starts = fs::read_to_string(exe.with_file_name(STARTS)).unwrap();
    // An endless restart has to end in the test.
    assert!(starts.lines().count() < 10, "{starts}");
    let install = exe.parent().unwrap();
    assert!(unprotected(install) && !unprotected(&install.join("elsewhere")));
    let recovered = recover(install);
    assert!(!unprotected(install));
    note(&format!("{recovered:?}"));
    if std::env::var_os("AMPER_UPDATE_FAILED").is_some() {
        note("no update in this run");
    }
    if let (Ok(copy), Some(release)) = (std::env::var(COPY), std::env::var_os(COPY_RELEASE)) {
        // One of two open copies: plans, and applies when it is told to.
        let remote = Release::new(release).manifest().unwrap();
        let plan = plan(install, &remote).unwrap();
        let step = |name: &str| exe.with_file_name(format!("{copy}.{name}"));
        fs::write(step("planned"), "").unwrap();
        wait_for(&step("apply"));
        let result = match apply(install, &remote, &plan) {
            Ok(()) => "applied".to_owned(),
            Err(error) => error.to_string(),
        };
        // Whole at once, since the test reads it as soon as it is there.
        fs::write(step("part"), result).unwrap();
        fs::rename(step("part"), step("result")).unwrap();
        wait_for(&step("close"));
    }
}

const COPY: &str = "AMPER_TEST_COPY";
const COPY_RELEASE: &str = "AMPER_TEST_COPY_RELEASE";

/// Waits at most a minute for a file that another process writes.
#[track_caller]
fn wait_for(path: &Path) {
    for _ in 0..6000 {
        if path.exists() {
            return;
        }
        // wall-clock: poll backoff for the file written by the other process
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    panic!("{} never came", path.display());
}

/// Two releases with this test program as the game, so both run. The new one has a byte more,
/// which changes its hash and nothing else.
fn real_releases() -> [Dir; 2] {
    let game = fs::read(std::env::current_exe().unwrap()).unwrap();
    ["1", "2"].map(|version| {
        let dir = Dir::new();
        dir.write("files/z.pak", version);
        let mut program = game.clone();
        program.resize(game.len() + usize::from(version == "2"), 0);
        fs::write(dir.0.join("files").join(GAME), program).unwrap();
        let manifest = Manifest::scan(&dir.0.join("files"), version, |_| false).unwrap();
        fs::write(dir.0.join("manifest.json"), manifest.to_json()).unwrap();
        dir
    })
}

fn game_command(install: &Dir, program: &str) -> std::process::Command {
    let mut command = std::process::Command::new(install.0.join(program));
    command.args([
        "--exact",
        "tests::the_game_a_test_starts",
        "--test-threads=1",
    ]);
    command
}

/// Starts `program` and returns every start and result, once the last program has ended: all of
/// them hold the pipe that this reads to its end.
fn run_game(install: &Dir, program: &str) -> Vec<String> {
    let mut command = game_command(install, program);
    command.stdout(std::process::Stdio::piped());
    start(&mut command).wait_with_output().unwrap();
    let starts = install.read(STARTS);
    fs::remove_file(install.0.join(STARTS)).unwrap();
    starts.lines().map(str::to_owned).collect()
}

/// Two copies of the game are open and planned the same update. The first applies it. On Windows
/// the new program then waits for both to close, and the second copy must not undo that.
#[test]
fn two_open_copies_end_up_with_the_update_the_first_one_applied() {
    let releases = real_releases();
    let v2 = Release::new(&releases[1].0);
    let install = Dir::new();
    update(&install.0, &releases[0].0).unwrap();
    executable(&install.0.join(GAME));
    let mut copies = ["first", "second"].map(|copy| {
        let mut command = game_command(&install, GAME);
        command
            .env(COPY, copy)
            .env(COPY_RELEASE, &releases[1].0)
            .stdout(std::process::Stdio::null());
        let child = start(&mut command);
        wait_for(&install.0.join(format!("{copy}.planned")));
        child
    });
    let remote = v2.manifest().unwrap();
    let plan = plan(&install.0, &remote).unwrap();
    download(&install.0, &plan, &mut fetch_from(&v2), &mut |_| {}).unwrap();

    let tell = |copy: &str| {
        install.write(&format!("{copy}.apply"), "");
        let result = format!("{copy}.result");
        wait_for(&install.0.join(&result));
        install.read(&result)
    };
    assert_eq!(tell("first"), "applied");
    let waiting = install.0.join(format!("{GAME}{NEW_SUFFIX}"));
    assert_eq!(waiting.exists(), cfg!(windows));
    let refused = tell("second");
    assert_ne!(refused, "applied");
    assert_eq!(
        refused.contains("close every copy"),
        cfg!(windows),
        "{refused}"
    );
    assert_eq!(waiting.exists(), cfg!(windows), "{refused}");
    assert_eq!(install.read("z.pak"), "2", "{refused}");

    for (copy, child) in ["first", "second"].into_iter().zip(&mut copies) {
        install.write(&format!("{copy}.close"), "");
        assert!(child.wait().unwrap().success(), "{copy}");
    }
    fs::remove_file(install.0.join(STARTS)).unwrap();
    let starts = run_game(&install, GAME);
    let new_name = format!("{GAME}{NEW_SUFFIX}");
    if cfg!(windows) {
        assert_eq!(starts, [GAME, new_name.as_str(), GAME, "Ok(Nothing)"]);
    } else {
        assert_eq!(starts, [GAME, "Ok(Nothing)"]);
    }
    let size = |dir: PathBuf| fs::metadata(dir.join(GAME)).unwrap().len();
    assert_eq!(size(install.0.clone()), size(releases[1].0.join("files")));
    assert_eq!(install.read("z.pak"), "2");
}

#[test]
fn the_real_recover_starts_the_right_program_and_never_twice() {
    let releases = real_releases();
    let v2 = Release::new(&releases[1].0);
    let waiting_name = format!("{GAME}{NEW_SUFFIX}");
    let waiting_name = waiting_name.as_str();
    let waiting = || {
        let install = Dir::new();
        update(&install.0, &releases[0].0).unwrap();
        executable(&install.0.join(GAME));
        let remote = v2.manifest().unwrap();
        let plan = plan(&install.0, &remote).unwrap();
        download(&install.0, &plan, &mut fetch_from(&v2), &mut |_| {}).unwrap();
        let swap =
            Swap::begin(&install.0, &remote, &plan, Some(GAME), true, &mut || Ok(())).unwrap();
        swap.place(&install.0, &mut || Ok(())).unwrap();
        install
    };
    let size = |install: &Dir| fs::metadata(install.0.join(GAME)).unwrap().len();
    let new_size = fs::metadata(releases[1].0.join("files").join(GAME))
        .unwrap()
        .len();

    // The old game starts, hands over, and the new one ends up running under its own name.
    let install = waiting();
    let starts = run_game(&install, GAME);
    assert_eq!(starts, [GAME, waiting_name, GAME, "Ok(Nothing)"]);
    assert_eq!(
        (install.read("z.pak").as_str(), size(&install)),
        ("2", new_size)
    );

    // A waiting program without a journal only starts the game.
    fs::copy(install.0.join(GAME), install.0.join(waiting_name)).unwrap();
    let starts = run_game(&install, waiting_name);
    assert_eq!(starts, [waiting_name, GAME, "Ok(Nothing)"]);

    // The hand-over fails: the old release comes back, and it is what starts.
    let install = waiting();
    install.write("z.pak", "damaged");
    let starts = run_game(&install, waiting_name);
    let refuses = "no update in this run";
    assert_eq!(starts, [waiting_name, GAME, "Ok(Nothing)", refuses]);
    assert_eq!(
        (install.read("z.pak").as_str(), size(&install)),
        ("1", new_size - 1)
    );

    // Another program placed the files and stopped before the last one. The new program puts the
    // old one back, so it must not go on itself.
    let install = Dir::new();
    update(&install.0, &releases[0].0).unwrap();
    executable(&install.0.join(GAME));
    let remote = v2.manifest().unwrap();
    let plan = plan(&install.0, &remote).unwrap();
    download(&install.0, &plan, &mut fetch_from(&v2), &mut |_| {}).unwrap();
    let swap = Swap::begin(&install.0, &remote, &plan, None, false, &mut || Ok(())).unwrap();
    swap.place(&install.0, &mut || Ok(())).unwrap();
    let last = install.0.join("z.pak");
    fs::rename(install.0.join("z.pak.update-old"), last).unwrap();
    let starts = run_game(&install, GAME);
    assert_eq!(starts, [GAME, GAME, "Ok(Nothing)"]);
    assert_eq!(size(&install), new_size - 1);
}

/// An install of v1 whose update to v2 stopped with everything new but the program.
fn interrupted_before_the_program() -> (Dir, (Dir, Manifest), Plan) {
    let (v1, _) = release(&[("a.pak", "a1"), ("game.exe", "exe v1")], "v1");
    let v2 = release(&[("a.pak", "a2"), ("game.exe", "exe v2")], "v2");
    let (install, remote, plan) = ready_to_swap(&v1.0, &Release::new(&v2.0.0));
    let dir = &install.0;
    let swap = Swap::begin(dir, &remote, &plan, Some("game.exe"), true, &mut || Ok(())).unwrap();
    swap.place(dir, &mut || Ok(())).unwrap();
    assert_eq!(install.read("a.pak"), "a2");
    (install, v2, plan)
}

/// Two copies of the game run: one applied the update and closes, the other applies it as well.
#[test]
fn a_second_copy_leaves_the_program_that_waits_for_the_first_one() {
    let (install, (_, v2), old_plan) = interrupted_before_the_program();
    let dir = &install.0;
    let before = contents(dir);
    // Its plan is from before the first one's update, or from after it.
    for plan in [old_plan, plan(dir, &v2).unwrap()] {
        assert!(apply(dir, &v2, &plan).is_err());
        assert_eq!(contents(dir), before);
    }
    let mut rename = |from: &Path, to: &Path| fs::rename(from, to);
    let taken = take_name(dir, 0, &mut rename, &mut || Ok(())).unwrap();
    assert_eq!(taken, Recovered::Finished);
    assert_eq!(install.read("game.exe"), "exe v2");
}

#[test]
fn a_newer_release_replaces_the_one_that_waits() {
    let (install, _, _) = interrupted_before_the_program();
    let dir = &install.0;
    let (v3, manifest) = release(&[("a.pak", "a3"), ("game.exe", "exe v3")], "v3");
    let waiting = plan(dir, &manifest).unwrap();
    assert!(apply(dir, &manifest, &waiting).is_err());
    assert_eq!(install.read("a.pak"), "a1");
    update(dir, &v3.0).unwrap();
    assert_eq!(install.read("game.exe"), "exe v3");
}

#[test]
fn a_game_installed_again_over_a_cut_update_stays_as_installed() {
    let (install, _, _) = interrupted_before_the_program();
    let (_, v3) = release(&[("a.pak", "a3"), ("game.exe", "exe v3")], "v3");
    install.write("a.pak", "a3");
    install.write("game.exe", "exe v3");
    fs::write(install.0.join(LOCAL_MANIFEST), v3.to_json()).unwrap();
    assert_eq!(recover(&install.0).unwrap(), Recovered::Nothing);
    assert_eq!(install.read("a.pak"), "a3");
    assert_eq!(install.read("game.exe"), "exe v3");
    assert!(!install.0.join("a.pak.update-old").exists());
    assert!(!install.0.join(JOURNAL).exists());
}

#[test]
fn a_file_changed_after_the_last_step_is_fetched_by_the_next_update() {
    let (install, (_, v2), _) = interrupted_before_the_program();
    let dir = &install.0;
    fs::rename(dir.join("game.exe.update-new"), dir.join("game.exe")).unwrap();
    install.write("a.pak", "xx");
    assert_eq!(recover(dir).unwrap(), Recovered::Finished);
    // Games look for updates only where this manifest is.
    assert!(dir.join(LOCAL_MANIFEST).exists());
    let paths: Vec<_> = plan(dir, &v2).unwrap().files;
    assert_eq!(paths.len(), 1);
    assert_eq!(paths[0].path, "a.pak");
}

#[test]
fn a_download_that_another_copy_cut_short_is_not_installed() {
    let (v1, _) = release(&[("a.pak", "a1"), ("game.exe", "exe v1")], "v1");
    let (v2, _) = release(&[("a.pak", "a2"), ("game.exe", "exe v2")], "v2");
    let (install, remote, plan) = ready_to_swap(&v1.0, &Release::new(&v2.0));
    let staged = &plan
        .files
        .iter()
        .find(|f| f.path == "game.exe")
        .unwrap()
        .sha256;
    install.write(&format!("{STAGING_DIR}/{staged}"), "exe");
    assert!(apply(&install.0, &remote, &plan).is_err());
    assert_eq!(install.read("game.exe"), "exe v1");
    assert_eq!(install.read("a.pak"), "a1");
}

#[test]
fn an_update_whose_manifest_went_missing_is_still_finished_or_undone() {
    for whole in [false, true] {
        let (install, (_, v2), _) = interrupted_before_the_program();
        let dir = &install.0;
        if whole {
            fs::rename(dir.join("game.exe.update-new"), dir.join("game.exe")).unwrap();
        }
        fs::remove_file(dir.join(LOCAL_MANIFEST)).unwrap();
        let recovered = recover(dir).unwrap();
        if whole {
            assert_eq!(recovered, Recovered::Finished);
            assert_eq!(fs::read(dir.join(LOCAL_MANIFEST)).unwrap(), v2.to_json());
        } else {
            assert_eq!(recovered, Recovered::Undone);
            assert_eq!(install.read("a.pak"), "a1");
        }
    }
}

#[test]
fn a_release_whose_program_never_takes_over_is_not_offered_again_that_day() {
    let (install, (_, mut v2), _) = interrupted_before_the_program();
    let dir = &install.0;
    let start = || repair(dir, Some("game.exe"), &mut || Ok(())).unwrap();
    assert!(matches!(start(), Repair::HandOver(_)));
    assert!(matches!(start(), Repair::Done(Recovered::Undone)));
    // Another server gives the same release with a pin of its own.
    v2.pins = vec!["0".repeat(64)];
    assert!(plan(dir, &v2).unwrap().is_empty());
    let (_, v3) = release(&[("a.pak", "a3"), ("game.exe", "exe v3")], "v3");
    assert_eq!(plan(dir, &v3).unwrap().files.len(), 2);

    let refused = fs::File::options()
        .write(true)
        .open(dir.join("update-manifest.json.refused"))
        .unwrap();
    let written = refused.metadata().unwrap().modified().unwrap();
    let yesterday = written - std::time::Duration::from_secs(25 * 60 * 60);
    refused.set_modified(yesterday).unwrap();
    assert_eq!(plan(dir, &v2).unwrap().files.len(), 2);
}

#[test]
fn an_installed_file_can_become_a_directory_and_be_restored() {
    let (v1, _) = release(&[("maps", "packed"), ("game.exe", "old")], "v1");
    let (v2, _) = release(
        &[
            ("maps/one", "1"),
            ("maps/sub/two", "2"),
            ("game.exe", "new"),
        ],
        "v2",
    );
    let release = Release::new(&v2.0);
    let (install, remote, plan) = ready_to_swap(&v1.0, &release);
    let dir = &install.0;
    let swap = Swap::begin(dir, &remote, &plan, Some("game.exe"), true, &mut || Ok(())).unwrap();
    swap.place(dir, &mut || Ok(())).unwrap();
    assert_eq!(install.read("maps/one"), "1");
    assert_eq!(install.read("maps/sub/two"), "2");
    assert_eq!(undo_waiting(dir).unwrap(), Recovered::Undone);
    assert_eq!(install.read("maps"), "packed");
    assert_eq!(install.read("game.exe"), "old");

    update(dir, &v2.0).unwrap();
    assert_eq!(install.read("maps/one"), "1");
    assert_eq!(install.read("maps/sub/two"), "2");
    assert!(!dir.join("maps.update-old").exists());
}

#[test]
fn interrupted_directory_conversion_recovers_before_a_competing_release() {
    let (v1, _) = release(&[("maps", "packed")], "v1");
    let (v2, _) = release(&[("maps/new/one", "1"), ("maps/two", "2")], "v2");
    let (v3, _) = release(&[("maps/three", "3")], "v3");
    let release = Release::new(&v2.0);
    let mut finished = false;
    for cut in 0..16 {
        let (install, remote, plan) = ready_to_swap(&v1.0, &release);
        let dir = &install.0;
        let swap = Swap::begin(dir, &remote, &plan, None, false, &mut || Ok(())).unwrap();
        let placed = swap.place(dir, &mut stop_after(cut)).is_ok();
        drop(swap);
        // Interrupt the repair too, then let the next launch finish it.
        let _ = repair(dir, None, &mut stop_after(1));
        recover(dir).unwrap();
        if placed {
            assert_eq!(install.read("maps/new/one"), "1");
            assert_eq!(install.read("maps/two"), "2");
            finished = true;
        } else {
            assert_eq!(install.read("maps"), "packed");
        }
        assert!(!dir.join(JOURNAL).exists());
        assert!(!dir.join("maps.update-old").exists());
        update(dir, &v3.0).unwrap();
        assert_eq!(install.read("maps/three"), "3");
        assert!(!dir.join("maps/new/one").exists());
        assert!(!dir.join("maps/two").exists());
        if placed {
            break;
        }
    }
    assert!(finished);
}

#[test]
fn a_file_in_place_of_a_directory_can_be_undone() {
    let (v1, _) = release(&[("game.exe", "exe v1"), ("maps/one", "1")], "v1");
    let (v2, _) = release(&[("game.exe", "exe v2"), ("maps", "packed")], "v2");
    let (install, remote, plan) = ready_to_swap(&v1.0, &Release::new(&v2.0));
    let dir = &install.0;
    let swap = Swap::begin(dir, &remote, &plan, Some("game.exe"), true, &mut || Ok(())).unwrap();
    swap.place(dir, &mut || Ok(())).unwrap();
    assert_eq!(install.read("maps"), "packed");
    assert_eq!(undo_waiting(dir).unwrap(), Recovered::Undone);
    assert_eq!(install.read("maps/one"), "1");
    assert_eq!(install.read("game.exe"), "exe v1");
}

#[test]
fn a_players_file_outlives_the_directory_a_release_drops() {
    let (v1, _) = release(&[("maps/one", "1"), ("maps/sub/two", "2")], "v1");
    let (v2, _) = release(&[("maps", "packed")], "v2");
    let install = Dir::new();
    let dir = &install.0;
    // Back and forth, more often than there are names for files in use.
    for round in 0..6 {
        update(dir, &v1.0).unwrap();
        install.write("maps/sub/custom", &format!("mine {round}"));
        update(dir, &v2.0).unwrap();
        cleanup(dir);
        assert_eq!(install.read("maps"), "packed");
        let left: Vec<_> = contents(dir)
            .into_iter()
            .filter(|(path, _)| path != "maps" && !path.starts_with(LOCAL_MANIFEST))
            .collect();
        // Every file of the player, and nothing of the old release.
        let mut mine: Vec<_> = left.iter().map(|(_, text)| text.clone()).collect();
        mine.sort();
        let all: Vec<_> = (0..=round).map(|n| format!("mine {n}")).collect();
        assert_eq!(mine, all, "{left:?}");
    }
}

#[test]
fn a_lost_backup_asks_for_a_new_install() {
    let (install, _, _) = interrupted_before_the_program();
    fs::remove_file(install.0.join("a.pak.update-old")).unwrap();
    let error = recover(&install.0).unwrap_err();
    assert_eq!(error.kind(), io::ErrorKind::InvalidData);
    assert!(install.0.join(JOURNAL).exists());
}

#[cfg(unix)]
#[test]
fn a_file_that_cannot_be_read_stops_the_repair_and_changes_nothing() {
    use std::os::unix::fs::PermissionsExt;
    let (install, _, _) = interrupted_before_the_program();
    let set_mode = |mode| {
        let path = install.0.join("game.exe");
        fs::set_permissions(path, fs::Permissions::from_mode(mode)).unwrap();
    };
    set_mode(0o000);
    if fs::read(install.0.join("game.exe")).is_ok() {
        return; // Root reads everything.
    }
    assert!(recover(&install.0).is_err());
    assert_eq!(install.read("a.pak"), "a2");
    assert_eq!(install.read("a.pak.update-old"), "a1");
    set_mode(0o755);
    assert_eq!(recover(&install.0).unwrap(), Recovered::Undone);
    assert_eq!(install.read("a.pak"), "a1");
}

/// A program that starts while a step ends holds the lock a moment longer.
#[test]
fn a_download_waits_for_a_lock_that_is_about_to_go() {
    let (v1, _) = release(&[("data", "one")], "v1");
    let (v2, remote) = release(&[("data", "two")], "v2");
    let v2 = Release::new(&v2.0);
    let install = Dir::new();
    let dir = &install.0;
    update(dir, &v1.0).unwrap();
    let plan = plan(dir, &remote).unwrap();
    for resumable in [false, true] {
        let held = lock(dir, BRIEF_TRIES).unwrap();
        let holder = std::thread::spawn(move || {
            // wall-clock: longer than one try, shorter than all of them
            std::thread::sleep(std::time::Duration::from_millis(150));
            drop(held);
        });
        let result = if resumable {
            let mut fetch = fetch_from(&v2);
            let mut fetch = |entry: &FileEntry, _: u64, out: &mut dyn Write| fetch(entry, out);
            download_resumable(dir, &plan, &mut fetch, &mut |_| {})
        } else {
            download(dir, &plan, &mut fetch_from(&v2), &mut |_| {})
        };
        holder.join().unwrap();
        result.unwrap();
    }
}

#[test]
fn two_copies_of_the_game_leave_each_others_update_alone() {
    let (install, (_, v2), old_plan) = interrupted_before_the_program();
    let dir = &install.0;
    // The first copy still works on it, and then waits to be replaced.
    let held = lock(dir, BRIEF_TRIES).unwrap();
    assert_eq!(lock(dir, 0).unwrap_err().kind(), io::ErrorKind::WouldBlock);
    cleanup(dir);
    drop(held);
    cleanup(dir);
    assert_eq!(install.read("a.pak.update-old"), "a1");
    assert_eq!(install.read("game.exe.update-new"), "exe v2");

    // One that is half done, with nothing waiting, would be undone if the lock did not hold.
    let (half, _, _) = interrupted_before_the_program();
    fs::remove_file(half.0.join("game.exe.update-new")).unwrap();
    let held = lock(&half.0, BRIEF_TRIES).unwrap();
    cleanup(&half.0);
    assert_eq!(half.read("a.pak"), "a2");
    drop(held);
    cleanup(&half.0);
    assert_eq!(half.read("a.pak"), "a1");

    // Once it is done, a plan the second copy made before no longer fits.
    let mut rename = |from: &Path, to: &Path| fs::rename(from, to);
    take_name(dir, 0, &mut rename, &mut || Ok(())).unwrap();
    let after = contents(dir);
    assert!(apply(dir, &v2, &old_plan).is_err());
    assert_eq!(contents(dir), after);
}

/// Stands in for a library the game has loaded in
/// [a_file_in_use_is_replaced_and_put_back]: runs until its input closes.
#[test]
fn the_file_a_test_keeps_in_use() {
    let exe = std::env::current_exe().unwrap();
    if exe.file_stem().is_some_and(|name| name == "used") {
        println!("running");
        let _ = io::stdin().read_line(&mut String::new());
    }
}

/// Windows refuses to replace or delete a running program or a loaded library.
#[test]
fn a_file_in_use_is_replaced_and_put_back() {
    use std::{io::Read, process::Stdio};
    let used = "used.exe";
    let v1 = Dir::new();
    fs::create_dir(v1.0.join("files")).unwrap();
    fs::copy(
        std::env::current_exe().unwrap(),
        v1.0.join("files").join(used),
    )
    .unwrap();
    v1.write("files/z.exe", "exe v1");
    let manifest = Manifest::scan(&v1.0.join("files"), "v1", |_| false).unwrap();
    fs::write(v1.0.join("manifest.json"), manifest.to_json()).unwrap();
    let (v2, _) = release(&[(used, "new"), ("z.exe", "exe v2")], "v2");
    let v2 = Release::new(&v2.0);

    // Stopped before the file's turn, stopped after it, and not stopped.
    for (placed, whole) in [(false, false), (true, false), (true, true)] {
        let (install, remote, plan) = ready_to_swap(&v1.0, &v2);
        let dir = &install.0;
        executable(&dir.join(used));
        let before = hash_file(&dir.join(used)).unwrap();
        let mut command = std::process::Command::new(dir.join(used));
        command
            .args(["--exact", "tests::the_file_a_test_keeps_in_use"])
            .args(["--nocapture", "--test-threads=1"])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped());
        let mut running = start(&mut command);
        let mut seen = String::new();
        let out = running.stdout.as_mut().unwrap();
        while !seen.contains("running") {
            let mut byte = [0];
            assert_eq!(out.read(&mut byte).unwrap(), 1, "{seen}");
            seen.push(char::from(byte[0]));
        }

        let swap = Swap::begin(dir, &remote, &plan, Some("z.exe"), true, &mut || Ok(())).unwrap();
        if placed {
            swap.place(dir, &mut || Ok(())).unwrap();
            assert_eq!(install.read(used), "new");
        } else {
            fs::hard_link(dir.join(used), dir.join("used.exe.update-old")).unwrap();
        }
        let result = if whole {
            let mut rename = |from: &Path, to: &Path| fs::rename(from, to);
            take_name(dir, 0, &mut rename, &mut || Ok(()))
        } else {
            undo_waiting(dir)
        };
        drop(running.stdin.take());
        running.wait().unwrap();
        if whole {
            assert_eq!(result.unwrap(), Recovered::Finished);
            assert_eq!(install.read(used), "new");
        } else {
            assert_eq!(result.unwrap(), Recovered::Undone);
            assert_eq!(hash_file(&dir.join(used)).unwrap(), before);
        }
        // Nothing uses the copies any more, except perhaps a virus scanner for a moment.
        for _ in 0..20 {
            cleanup(dir);
            if fs::read_dir(dir).unwrap().count() == 4 {
                break;
            }
            // wall-clock: poll backoff, a virus scanner lets go without a signal
            std::thread::sleep(std::time::Duration::from_millis(100));
        }
        let mut left: Vec<_> = fs::read_dir(dir)
            .unwrap()
            .map(|item| item.unwrap().file_name().into_string().unwrap())
            .filter(|name| !name.starts_with(LOCAL_MANIFEST))
            .collect();
        left.sort();
        assert_eq!(left, [used, "z.exe"]);
    }
}

#[test]
fn a_repair_that_fails_keeps_the_backups_for_the_next_start() {
    let (v1, _) = release(&[("a.pak", "a1"), ("game.exe", "exe v1")], "v1");
    let (v2, _) = release(&[("a.pak", "a2"), ("game.exe", "exe v2")], "v2");
    let v2 = Release::new(&v2.0);
    let (install, remote, plan) = ready_to_swap(&v1.0, &v2);
    let dir = &install.0;
    let before = contents(dir);
    let swap = Swap::begin(dir, &remote, &plan, Some("game.exe"), true, &mut || Ok(())).unwrap();
    swap.place(dir, &mut || Ok(())).unwrap();
    drop(swap);
    // The new program is gone, and a directory stands where a.pak has to go back.
    fs::remove_file(dir.join("game.exe.update-new")).unwrap();
    fs::remove_file(dir.join("a.pak")).unwrap();
    install.write("a.pak/x", "in the way");
    cleanup(dir);
    assert_eq!(install.read("a.pak.update-old"), "a1");
    assert!(recover(dir).is_err());
    assert!(dir.join(JOURNAL).exists());
    assert_eq!(install.read("a.pak/x"), "in the way");
    assert_eq!(install.read("a.pak.update-old"), "a1");

    fs::remove_dir_all(dir.join("a.pak")).unwrap();
    assert_eq!(recover(dir).unwrap(), Recovered::Undone);
    cleanup(dir);
    let staged = |(path, _): &(String, String)| path.starts_with(STAGING_DIR);
    let before: Vec<_> = before.into_iter().filter(|file| !staged(file)).collect();
    assert_eq!(contents(dir), before);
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
    assert_eq!(plan.bytes, bytes);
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

#[cfg(unix)]
#[test]
fn a_program_that_is_new_in_a_release_can_be_started() {
    use std::os::unix::fs::PermissionsExt;
    let files = [
        ("helper", "\u{7f}ELF helper"),
        ("run.sh", "#!/bin/sh\n"),
        ("data.pak", "data"),
        ("x", "#"),
    ];
    let (v1, _) = release(&files, "v1");
    let install = Dir::new();
    let dir = &install.0;
    let runs = |path: &str| {
        let mode = fs::metadata(dir.join(path)).unwrap().permissions().mode();
        mode & 0o111 != 0
    };
    update(dir, &v1.0).unwrap();
    assert!(runs("helper") && runs("run.sh"));
    assert!(!runs("data.pak") && !runs("x"));

    // An engine before this one installed it without the permission.
    fs::set_permissions(dir.join("helper"), fs::Permissions::from_mode(0o600)).unwrap();
    let (v2, _) = release(&[("helper", "\u{7f}ELF newer")], "v2");
    update(dir, &v2.0).unwrap();
    let mode = fs::metadata(dir.join("helper"))
        .unwrap()
        .permissions()
        .mode();
    assert_eq!(mode & 0o777, 0o700, "only for those who may read it");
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

#[test]
fn case_change_retires_the_old_copy() {
    let (dir, _) = release(&[("Data/Names.json", "old")], "v1");
    let install = Dir::new();
    update(&install.0, &dir.0).unwrap();
    let distinct = !install.0.join("data/names.json").exists();
    fs::remove_file(dir.0.join("files/Data/Names.json")).unwrap();
    republish(&dir, &[("data/names.json", "new")], "v2");
    update(&install.0, &dir.0).unwrap();
    assert_eq!(install.read("data/names.json"), "new");
    if distinct {
        assert!(!install.0.join("Data/Names.json").exists());
    }
    let remote = Release::new(&dir.0).manifest().unwrap();
    assert!(crate::plan(&install.0, &remote).unwrap().is_empty());
}

#[test]
fn case_change_with_an_existing_destination() {
    for (original, destination) in [("old", "other"), ("old", "new"), ("edited", "new")] {
        let (dir, _) = release(&[("Data.json", "old")], "v1");
        let install = Dir::new();
        update(&install.0, &dir.0).unwrap();
        if install.0.join("data.json").exists() {
            return;
        }
        install.write("Data.json", original);
        install.write("data.json", destination);
        fs::remove_file(dir.0.join("files/Data.json")).unwrap();
        republish(&dir, &[("data.json", "new")], "v2");
        update(&install.0, &dir.0).unwrap();
        assert_eq!(install.read("data.json"), "new");
        if original == "edited" {
            assert_eq!(install.read("Data.json"), original);
        } else {
            assert!(!install.0.join("Data.json").exists());
        }
    }
}
