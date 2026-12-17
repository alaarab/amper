use crate::{
    FileEntry, LOCAL_MANIFEST, Manifest, NO_UPDATE_ENV, OLD_SUFFIX, STAGING_DIR, hash_file,
    manifest::{hex, invalid},
    safe_path, updates_off,
};
use sha2::{Digest, Sha256};
use std::{
    collections::{BTreeMap, BTreeSet},
    ffi::OsStr,
    fs,
    io::{self, Write},
    path::{Path, PathBuf},
    process::Command,
};

/// The files a client lacks for a release.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Plan {
    pub version: String,
    pub files: Vec<FileEntry>,
    /// Their total size.
    pub bytes: u64,
    /// Paths the last applied manifest lists and this release does not: [apply] deletes them.
    pub removed: Vec<String>,
}

impl Plan {
    /// Nothing to download or delete: the install already matches the release.
    pub fn is_empty(&self) -> bool {
        self.files.is_empty() && self.removed.is_empty()
    }
}

/// Compares the install in `dir` with `remote`. A file counts as current when its size matches
/// and either the last applied manifest ([LOCAL_MANIFEST]) lists the same hash for it or its
/// contents hash the same, so only an install without that manifest reads every file. A file
/// that manifest lists and `remote` does not is one an earlier release put there, and goes;
/// anything else in the directory is not the updater's and stays. With updates off
/// ([updates_off]) the plan is empty.
pub fn plan(dir: &Path, remote: &Manifest) -> io::Result<Plan> {
    if updates_off() {
        return Ok(Plan {
            version: remote.version.clone(),
            files: Vec::new(),
            bytes: 0,
            removed: Vec::new(),
        });
    }
    let local = fs::read(dir.join(LOCAL_MANIFEST))
        .ok()
        .and_then(|bytes| Manifest::parse(&bytes).ok());
    let mut files = Vec::new();
    for entry in &remote.files {
        let target = dir.join(safe_path(&entry.path).ok_or_else(|| invalid("unsafe path"))?);
        let size = fs::metadata(&target)
            .ok()
            .filter(fs::Metadata::is_file)
            .map(|meta| meta.len());
        let listed = local
            .as_ref()
            .and_then(|local| local.get(&entry.path))
            .is_some_and(|known| known.sha256 == entry.sha256);
        let current = size == Some(entry.size)
            && (listed || hash_file(&target).is_ok_and(|hash| hash == entry.sha256));
        if !current {
            files.push(entry.clone());
        }
    }
    // Paths compare as Windows compares them, so a file renamed only in case is not deleted.
    let kept: BTreeSet<String> = remote
        .files
        .iter()
        .map(|f| f.path.to_ascii_lowercase())
        .collect();
    let removed = local
        .iter()
        .flat_map(|local| &local.files)
        .filter(|f| !kept.contains(&f.path.to_ascii_lowercase()))
        .map(|f| f.path.clone())
        .collect();
    Ok(Plan {
        version: remote.version.clone(),
        bytes: files.iter().map(|f| f.size).sum(),
        files,
        removed,
    })
}

/// Downloads every planned file into [STAGING_DIR] under `dir`. `fetch` writes one file's body;
/// each is checked against its listed size and hash as it arrives, so a short, long or altered
/// body fails here and nothing in the install changes. `progress` receives byte counts as they
/// are written. Fails with updates off ([updates_off]).
pub fn download(
    dir: &Path,
    plan: &Plan,
    fetch: &mut dyn FnMut(&FileEntry, &mut dyn Write) -> io::Result<()>,
    progress: &mut dyn FnMut(u64),
) -> io::Result<()> {
    refuse_when_off()?;
    let staging = dir.join(STAGING_DIR);
    match fs::remove_dir_all(&staging) {
        Err(error) if error.kind() != io::ErrorKind::NotFound => return Err(error),
        _ => {}
    }
    fs::create_dir_all(&staging)?;
    let result = (|| {
        for entry in &plan.files {
            let staged = staging.join(&entry.sha256);
            if staged.exists() {
                continue;
            }
            let mut out = Checked {
                file: fs::File::create(&staged)?,
                hasher: Sha256::new(),
                written: 0,
                size: entry.size,
                progress: &mut *progress,
            };
            fetch(entry, &mut out)?;
            if out.written != entry.size || hex(&out.hasher.finalize_reset()) != entry.sha256 {
                return Err(invalid(format!("download of {} did not match", entry.path)));
            }
            out.file.sync_all()?;
        }
        Ok(())
    })();
    if result.is_err() {
        let _ = fs::remove_dir_all(&staging);
    }
    result
}

fn refuse_when_off() -> io::Result<()> {
    if updates_off() {
        return Err(io::Error::other(format!(
            "updates are off ({NO_UPDATE_ENV} is set)"
        )));
    }
    Ok(())
}

struct Checked<'a> {
    file: fs::File,
    hasher: Sha256,
    written: u64,
    size: u64,
    progress: &'a mut dyn FnMut(u64),
}

impl Write for Checked<'_> {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        if self.written + buf.len() as u64 > self.size {
            return Err(invalid("download longer than listed"));
        }
        self.file.write_all(buf)?;
        self.hasher.update(buf);
        self.written += buf.len() as u64;
        (self.progress)(buf.len() as u64);
        Ok(buf.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        self.file.flush()
    }
}

/// Moves the staged files into place and records `remote` as the applied manifest. Each file it
/// replaces is first renamed aside, which Windows allows for a running executable; on any
/// failure every file already moved is put back and the install is as it was. Once the
/// release is recorded, the files it no longer lists are deleted, with any directory that
/// empties; one that cannot be deleted is left behind. Fails with updates off ([updates_off]).
pub fn apply(dir: &Path, remote: &Manifest, plan: &Plan) -> io::Result<()> {
    refuse_when_off()?;
    let staging = dir.join(STAGING_DIR);
    let mut uses = BTreeMap::<&str, usize>::new();
    for entry in &plan.files {
        *uses.entry(&entry.sha256).or_default() += 1;
    }
    let mut placed: Vec<(PathBuf, bool)> = Vec::new();
    let result = (|| {
        for entry in &plan.files {
            let target = dir.join(safe_path(&entry.path).ok_or_else(|| invalid("unsafe path"))?);
            let left = uses.get_mut(entry.sha256.as_str()).expect("counted above");
            *left -= 1;
            let had = place(&staging.join(&entry.sha256), &target, *left == 0)?;
            placed.push((target, had));
        }
        let temp = dir.join(format!("{LOCAL_MANIFEST}.tmp"));
        fs::write(&temp, remote.to_json())?;
        fs::rename(&temp, dir.join(LOCAL_MANIFEST))
    })();
    if result.is_err() {
        for (target, had) in placed.iter().rev() {
            let _ = fs::remove_file(target);
            if *had {
                let _ = fs::rename(old_path(target), target);
            }
        }
    }
    let _ = fs::remove_dir_all(&staging);
    if result.is_ok() {
        for path in plan.removed.iter().filter_map(|path| safe_path(path)) {
            let _ = fs::remove_file(dir.join(&path));
            // remove_dir only removes an empty directory.
            let mut parent = path.parent();
            while let Some(inner) = parent.filter(|p| !p.as_os_str().is_empty()) {
                if fs::remove_dir(dir.join(inner)).is_err() {
                    break;
                }
                parent = inner.parent();
            }
        }
    }
    result
}

/// Puts one staged file at `target`, renaming what was there aside. Returns whether there was
/// one. `last` moves the staged copy; earlier uses of the same contents copy it.
fn place(staged: &Path, target: &Path, last: bool) -> io::Result<bool> {
    if let Some(parent) = target.parent() {
        fs::create_dir_all(parent)?;
    }
    let old = old_path(target);
    let previous = fs::symlink_metadata(target).ok();
    let had = previous.is_some();
    // The new copy keeps the permissions of the file it replaces: an executable stays one.
    if let Some(previous) = previous.filter(fs::Metadata::is_file) {
        fs::set_permissions(staged, previous.permissions())?;
    }
    if had {
        match fs::remove_file(&old) {
            Err(error) if error.kind() != io::ErrorKind::NotFound => return Err(error),
            _ => {}
        }
        fs::rename(target, &old)?;
    }
    let moved = if last {
        fs::rename(staged, target)
    } else {
        fs::copy(staged, target).map(drop)
    };
    if let Err(error) = moved {
        if had {
            let _ = fs::rename(&old, target);
        }
        return Err(error);
    }
    Ok(had)
}

fn old_path(target: &Path) -> PathBuf {
    let mut name = target.file_name().unwrap_or(OsStr::new("")).to_os_string();
    name.push(OLD_SUFFIX);
    target.with_file_name(name)
}

/// Removes what an earlier update left behind: the staging directory and the renamed-aside
/// copies of every file the applied manifest lists. A copy still in use (the previous process
/// has not exited yet) stays until a later start.
pub fn cleanup(dir: &Path) {
    let _ = fs::remove_dir_all(dir.join(STAGING_DIR));
    let Some(local) = fs::read(dir.join(LOCAL_MANIFEST))
        .ok()
        .and_then(|bytes| Manifest::parse(&bytes).ok())
    else {
        return;
    };
    for entry in &local.files {
        if let Some(path) = safe_path(&entry.path) {
            let _ = fs::remove_file(old_path(&dir.join(path)));
        }
    }
}

/// Starts `exe` again with `args` and the extra environment. The caller exits next.
pub fn relaunch<I, S>(exe: &Path, args: I, env: &[(&str, &str)]) -> io::Result<()>
where
    I: IntoIterator<Item = S>,
    S: AsRef<OsStr>,
{
    Command::new(exe)
        .args(args)
        .envs(env.iter().copied())
        .spawn()
        .map(drop)
}
