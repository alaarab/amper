//! Puts a checked release in place so that a stop at any moment can be repaired.
//!
//! A journal beside the manifest names every file before the first one changes. The running
//! program is placed last, and that settles the update: until then the next start puts the old
//! files back, and from then on it finishes the new release.

use crate::{
    LOCAL_MANIFEST, Manifest, OLD_SUFFIX, Plan, STAGING_DIR, hash_file, manifest::invalid,
    safe_path,
};
use serde::{Deserialize, Serialize};
use std::{
    collections::BTreeMap,
    ffi::OsStr,
    fs::{self, File, TryLockError},
    io::{self, Read, Write},
    path::{Path, PathBuf},
    thread,
    time::Duration,
};

/// Lists the swap under way, in the install directory. The process working on it keeps the file
/// locked; the lock goes when that process does.
pub(crate) const JOURNAL: &str = "update-manifest.json.pending";

/// The journal while it is written; nothing has changed yet.
pub(crate) const JOURNAL_TEMP: &str = "update-manifest.json.pending.tmp";

/// What [recover] did.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Recovered {
    /// No update was cut short.
    Nothing,
    /// The new release was in place; what was left to record and delete is done.
    Finished,
    /// The files of the release before are back.
    Undone,
}

/// Runs before each change on disk. A test stops the swap there.
pub(crate) type Step<'a> = &'a mut dyn FnMut() -> io::Result<()>;

#[derive(Serialize, Deserialize)]
struct Journal {
    release: Manifest,
    /// In the order they are placed.
    files: Vec<Placed>,
    removed: Vec<String>,
}

#[derive(Serialize, Deserialize)]
struct Placed {
    path: String,
    sha256: String,
    /// The install had this file before.
    replaces: bool,
}

/// A swap this process holds the lock of.
pub(crate) struct Swap {
    journal: Journal,
    lock: File,
}

impl Swap {
    /// Writes the journal. Nothing live has changed when this fails.
    pub(crate) fn begin(
        dir: &Path,
        release: &Manifest,
        plan: &Plan,
        program: Option<&str>,
        step: Step,
    ) -> io::Result<Self> {
        let mut files = Vec::new();
        for entry in &plan.files {
            let target = target(dir, &entry.path)?;
            // A copy left by an update before this one must not pass for this one's backup.
            step()?;
            remove(&old_path(&target))?;
            files.push(Placed {
                path: entry.path.clone(),
                sha256: entry.sha256.clone(),
                replaces: fs::symlink_metadata(&target).is_ok(),
            });
        }
        files.sort_by_key(|file| program.is_some_and(|p| file.path.eq_ignore_ascii_case(p)));
        let journal = Journal {
            release: release.clone(),
            files,
            removed: plan.removed.clone(),
        };
        let temp = dir.join(JOURNAL_TEMP);
        step()?;
        let mut lock = File::create(&temp)?;
        lock.try_lock()?;
        lock.write_all(&serde_json::to_vec(&journal)?)?;
        lock.sync_all()?;
        step()?;
        fs::rename(&temp, dir.join(JOURNAL))?;
        sync_dir(dir)?;
        Ok(Self { journal, lock })
    }

    /// The swap an earlier process left, once no other process works on it.
    fn open(dir: &Path) -> io::Result<Option<Self>> {
        let mut lock = match File::options()
            .read(true)
            .write(true)
            .open(dir.join(JOURNAL))
        {
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
            result => result?,
        };
        // Another running copy of the game may be placing files. That takes a moment.
        let mut tries = 100;
        loop {
            match lock.try_lock() {
                Ok(()) => break,
                Err(TryLockError::WouldBlock) if tries > 0 => tries -= 1,
                Err(error) => return Err(error.into()),
            }
            thread::sleep(Duration::from_millis(100));
        }
        let mut bytes = Vec::new();
        lock.read_to_end(&mut bytes)?;
        let journal: Journal = serde_json::from_slice(&bytes)?;
        Ok(Some(Self { journal, lock }))
    }

    /// Places every staged file.
    pub(crate) fn place(&self, dir: &Path, step: Step) -> io::Result<()> {
        let staging = dir.join(STAGING_DIR);
        let mut uses = BTreeMap::<&str, usize>::new();
        for file in &self.journal.files {
            *uses.entry(&file.sha256).or_default() += 1;
        }
        for file in &self.journal.files {
            let target = target(dir, &file.path)?;
            let mut staged = staging.join(&file.sha256);
            let left = uses.get_mut(file.sha256.as_str()).expect("counted above");
            *left -= 1;
            // The last use moves the staged file; earlier uses of the same contents copy it.
            if *left > 0 {
                let copy = staging.join(format!("{}.copy", file.sha256));
                step()?;
                fs::copy(&staged, &copy)?;
                File::options().write(true).open(&copy)?.sync_all()?;
                staged = copy;
            }
            if let Some(parent) = target.parent() {
                step()?;
                fs::create_dir_all(parent)?;
            }
            if file.replaces {
                // The new copy keeps the permissions of the file it replaces: an executable
                // stays one.
                let previous = fs::symlink_metadata(&target)?;
                if previous.is_file() {
                    fs::set_permissions(&staged, previous.permissions())?;
                }
                let old = old_path(&target);
                step()?;
                // With a second name for the old file, the rename below replaces the first one
                // in a single step. Windows cannot do that to a program that runs, only rename
                // it away, and neither can a file system without links.
                if cfg!(windows) || fs::hard_link(&target, &old).is_err() {
                    fs::rename(&target, &old)?;
                }
            }
            step()?;
            fs::rename(&staged, &target)?;
        }
        Ok(())
    }

    /// Whether the last file is the new one, so all of them were placed.
    fn settled(&self, dir: &Path) -> bool {
        self.journal
            .files
            .last()
            .is_none_or(|file| file.is_new(dir))
    }

    /// Records the new release, deletes the files it dropped and closes the journal.
    pub(crate) fn finish(self, dir: &Path, step: Step) -> io::Result<()> {
        let temp = dir.join(format!("{LOCAL_MANIFEST}.tmp"));
        step()?;
        fs::write(&temp, self.journal.release.to_json())?;
        step()?;
        fs::rename(&temp, dir.join(LOCAL_MANIFEST))?;
        for path in self
            .journal
            .removed
            .iter()
            .filter_map(|path| safe_path(path))
        {
            step()?;
            let _ = fs::remove_file(dir.join(&path));
            remove_empty_parents(dir, &path);
        }
        step()?;
        self.close(dir)
    }

    /// Puts the old files back. When one cannot be restored the others are, and the journal and
    /// the remaining backups stay for the next start.
    pub(crate) fn undo(self, dir: &Path, step: Step) -> io::Result<()> {
        let mut result = Ok(());
        for file in self.journal.files.iter().rev() {
            step()?;
            result = result.and(file.undo(dir));
        }
        result?;
        step()?;
        self.close(dir)
    }

    fn close(self, dir: &Path) -> io::Result<()> {
        remove(&dir.join(JOURNAL))?;
        drop(self.lock);
        Ok(())
    }
}

impl Placed {
    fn is_new(&self, dir: &Path) -> bool {
        target(dir, &self.path)
            .and_then(|path| hash_file(&path))
            .is_ok_and(|hash| hash == self.sha256)
    }

    fn undo(&self, dir: &Path) -> io::Result<()> {
        let target = target(dir, &self.path)?;
        if !self.replaces {
            remove(&target)?;
            remove_empty_parents(dir, Path::new(&self.path));
            return Ok(());
        }
        let old = old_path(&target);
        match fs::rename(&old, &target) {
            // Its turn had not come.
            Err(error) if error.kind() == io::ErrorKind::NotFound && !self.is_new(dir) => {
                fs::symlink_metadata(&target).map(drop)
            }
            Err(error) => Err(error),
            // Renaming between two names of one file leaves both.
            Ok(()) => remove(&old),
        }
    }
}

/// Repairs an install whose update was cut short, by a crash or a power cut: it finishes the
/// new release when every file was in place, and otherwise puts the old files back. Call it at
/// the start, before anything reads the game's files. [cleanup](crate::cleanup) calls it too
/// but cannot say when it failed; then files of two releases may be mixed, nothing that could
/// still repair them is deleted, and the next call tries again. While another process applies
/// an update this waits for it, for up to ten seconds.
pub fn recover(dir: &Path) -> io::Result<Recovered> {
    recover_steps(dir, &mut || Ok(()))
}

pub(crate) fn recover_steps(dir: &Path, step: Step) -> io::Result<Recovered> {
    let Some(swap) = Swap::open(dir)? else {
        return Ok(Recovered::Nothing);
    };
    if !swap.settled(dir) {
        return swap.undo(dir, step).map(|()| Recovered::Undone);
    }
    if !swap.journal.files.iter().all(|file| file.is_new(dir)) {
        // Something else changed a file since. Without the manifest the next plan reads them
        // all and fetches it again.
        step()?;
        remove(&dir.join(LOCAL_MANIFEST))?;
        step()?;
        return swap.close(dir).map(|()| Recovered::Finished);
    }
    swap.finish(dir, step).map(|()| Recovered::Finished)
}

/// The path in the release of the program that runs, when it is in `dir`.
pub(crate) fn running_program(dir: &Path) -> Option<String> {
    let program = std::env::current_exe().ok()?.canonicalize().ok()?;
    let path = program.strip_prefix(dir.canonicalize().ok()?).ok()?;
    let parts: Option<Vec<_>> = path.iter().map(OsStr::to_str).collect();
    Some(parts?.join("/"))
}

fn target(dir: &Path, path: &str) -> io::Result<PathBuf> {
    Ok(dir.join(safe_path(path).ok_or_else(|| invalid("unsafe path"))?))
}

pub(crate) fn old_path(target: &Path) -> PathBuf {
    let mut name = target.file_name().unwrap_or(OsStr::new("")).to_os_string();
    name.push(OLD_SUFFIX);
    target.with_file_name(name)
}

/// Deletes a file that may not be there, or whose directory may not be.
fn remove(path: &Path) -> io::Result<()> {
    match fs::remove_file(path) {
        Err(error)
            if matches!(
                error.kind(),
                io::ErrorKind::NotFound | io::ErrorKind::NotADirectory
            ) =>
        {
            Ok(())
        }
        result => result,
    }
}

/// `path` is relative to `dir`, which stays.
fn remove_empty_parents(dir: &Path, path: &Path) {
    let mut parent = path.parent();
    while let Some(inner) = parent.filter(|p| !p.as_os_str().is_empty()) {
        // remove_dir only removes an empty directory.
        if fs::remove_dir(dir.join(inner)).is_err() {
            break;
        }
        parent = inner.parent();
    }
}

/// Makes a rename in `dir` last through a power cut. Windows has no such call.
fn sync_dir(dir: &Path) -> io::Result<()> {
    if cfg!(unix) {
        File::open(dir)?.sync_all()?;
    }
    Ok(())
}
