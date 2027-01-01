//! Puts a checked release in place so that a stop at any moment can be repaired.
//!
//! A journal beside the manifest names every file before the first one changes. The running
//! program is placed last, in one rename, and that settles the update: until then the next start
//! puts the old files back, and from then on it finishes the new release.
//!
//! Windows refuses to replace a program that runs. There the new one waits beside it under
//! another name ([NEW_SUFFIX]) and is started under that name. It waits until the old one has
//! closed, takes its name and starts again as itself ([recover]). Any other file in use there,
//! such as a loaded library, is renamed away first ([put]).
//!
//! Everything here runs under one lock file that is never renamed or deleted ([lock]).

use crate::{
    FileEntry, KEPT_SUFFIX, LOCAL_MANIFEST, Manifest, NEW_SUFFIX, OLD_SUFFIX, Plan, STAGING_DIR,
    hash_file,
    manifest::{hex, invalid},
    relaunch, safe_path, updates_off,
};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{
    collections::{BTreeMap, BTreeSet},
    ffi::OsStr,
    fs::{self, File, TryLockError},
    io::{self, Read, Write},
    path::{Path, PathBuf},
    process::Command,
    sync::atomic::{AtomicBool, Ordering},
    thread,
    time::Duration,
};

/// Lists the swap under way, in the install directory.
pub(crate) const JOURNAL: &str = "update-manifest.json.pending";

/// The journal while it is written; nothing has changed yet.
pub(crate) const JOURNAL_TEMP: &str = "update-manifest.json.pending.tmp";

/// The applied manifest while it is written.
pub(crate) const LOCAL_TEMP: &str = "update-manifest.json.tmp";

/// Left when a start handed over to the waiting program, so that one that does not work is tried
/// once and the start after that goes back to the old release.
pub(crate) const TRIED: &str = "update-manifest.json.tried";

/// Held by the process that changes the install; the lock goes when that process does.
pub(crate) const LOCK: &str = "update-manifest.json.lock";

/// Suffix of a file that was in use when another took its name (Windows), after a number.
pub(crate) const AWAY_SUFFIX: &str = ".update-away";

/// Set for the program that starts after a hand-over failed. An update would fail the same way
/// again, and a game that starts itself again after one would never stop.
const FAILED_ENV: &str = "AMPER_UPDATE_FAILED";

/// Names the release whose program ended twice before it could take its name. It is not offered
/// again for a day ([refused]).
pub(crate) const REFUSED: &str = "update-manifest.json.refused";

/// Whether this program calls [recover], so that a new one can be left waiting.
static RECOVERS: AtomicBool = AtomicBool::new(false);

/// Like [FAILED_ENV], when this process itself could not hand over.
static FAILED: AtomicBool = AtomicBool::new(false);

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
    /// The hash of the manifest in place when the swap began. Another one means that the game
    /// was installed again since.
    before: Option<String>,
    /// In the order they are placed.
    files: Vec<Placed>,
    /// The last file is the running program and waits for it to close.
    waits: bool,
    removed: Vec<String>,
    /// Only the previous release's bytes may be discarded, even after a restart.
    /// Older journals lack this evidence, so their dropped files stay.
    #[serde(default)]
    removed_hashes: BTreeMap<String, String>,
}

#[derive(Serialize, Deserialize)]
struct Placed {
    path: String,
    sha256: String,
    /// The install had this file before.
    replaces: bool,
    program: bool,
}

impl Journal {
    // The existing journal already names both sides of file-to-directory
    // changes. Only move ancestors owned by the previous release.
    fn replaced_parents(&self) -> Vec<&str> {
        if self.removed.is_empty() {
            return Vec::new();
        }
        let removed: BTreeMap<_, _> = self
            .removed
            .iter()
            .map(|path| (path.to_ascii_lowercase(), path))
            .collect();
        let mut parents = BTreeSet::new();
        for file in &self.files {
            for (end, _) in file.path.match_indices('/') {
                if let Some(path) = removed.get(&file.path[..end].to_ascii_lowercase()) {
                    if cfg!(windows) || file.path[..end] == path[..] {
                        parents.insert(path.as_str());
                    }
                    break;
                }
            }
        }
        parents.into_iter().collect()
    }

    fn finish_parent(&self, dir: &Path, path: &str) -> io::Result<()> {
        let parent = target(dir, path)?;
        let old = old_path(&parent);
        if !exists(&old)? {
            return Ok(());
        }
        if self
            .removed_hashes
            .get(path)
            .is_some_and(|hash| holds(&old, hash).unwrap_or(false))
        {
            remove(&old)
        } else {
            preserve(&old, &parent)
        }
    }
}

/// The swap in `dir`. Whoever has one holds the [lock].
pub(crate) struct Swap {
    journal: Journal,
    /// The new manifest is in place, which comes after every file.
    recorded: bool,
}

impl Swap {
    /// Writes the journal. Nothing live has changed when this fails.
    pub(crate) fn begin(
        dir: &Path,
        release: &Manifest,
        plan: &Plan,
        program: Option<&str>,
        waits: bool,
        step: Step,
    ) -> io::Result<Self> {
        let is_program = |path: &str| program.is_some_and(|p| path.eq_ignore_ascii_case(p));
        let renamed = match program {
            Some(program) => program_renamed(dir, release, program)?,
            None => false,
        };
        if renamed || plan.removed.iter().any(|path| is_program(path)) {
            return Err(invalid(
                "the release does not contain the program that is running",
            ));
        }
        step()?;
        remove(&dir.join(TRIED))?;
        let mut files = Vec::new();
        for entry in &plan.files {
            let target = target(dir, &entry.path)?;
            // A copy left by an update before this one must not pass for this one's backup.
            step()?;
            let old = old_path(&target);
            if !keep_directory(&old, &target) && remove(&old).is_err() {
                // It may be in use.
                move_away(&old, &target)?;
            }
            files.push(Placed {
                program: is_program(&entry.path),
                path: entry.path.clone(),
                sha256: entry.sha256.clone(),
                replaces: exists(&target)?,
            });
        }
        files.sort_by_key(|file| file.program);
        let removed: BTreeSet<_> = plan.removed.iter().collect();
        let new_paths: BTreeMap<_, _> = release
            .files
            .iter()
            .map(|file| (file.path.to_ascii_lowercase(), &file.path))
            .collect();
        let removed_hashes = applied(dir)
            .into_iter()
            .flat_map(|manifest| manifest.files)
            .filter(|entry| {
                removed.contains(&entry.path)
                    || (new_paths
                        .get(&entry.path.to_ascii_lowercase())
                        .is_some_and(|new| **new != entry.path)
                        && !is_program(&entry.path))
            })
            .map(|entry| (entry.path, entry.sha256))
            .collect();
        let journal = Journal {
            release: release.clone(),
            before: manifest_hash(dir)?,
            waits: waits && files.last().is_some_and(|file| file.program),
            files,
            removed: plan.removed.clone(),
            removed_hashes,
        };
        for path in journal.replaced_parents() {
            let parent = target(dir, path)?;
            step()?;
            let old = old_path(&parent);
            if remove(&old).is_err() {
                move_away(&old, &parent)?;
            }
        }
        let temp = dir.join(JOURNAL_TEMP);
        step()?;
        write_synced(&temp, &serde_json::to_vec(&journal)?)?;
        step()?;
        put(&temp, &dir.join(JOURNAL))?;
        sync_dir(dir);
        Ok(Self {
            journal,
            recorded: false,
        })
    }

    /// The swap an earlier process left. `None` when there is none, also after a journal that
    /// cannot be read was dealt with ([without_journal]) and when the game was installed again
    /// over it: those files are not this swap's to change.
    fn open(dir: &Path) -> io::Result<Option<Self>> {
        let bytes = match patient(|| fs::read(dir.join(JOURNAL))) {
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
            result => result?,
        };
        let Ok(journal) = serde_json::from_slice::<Journal>(&bytes) else {
            without_journal(dir)?;
            close(dir)?;
            return Ok(None);
        };
        let now = manifest_hash(dir)?;
        let new = hex(&Sha256::digest(journal.release.to_json()));
        // A missing manifest is not a new install: a stop while it was replaced can leave none.
        if now.is_some() && now != journal.before && now.as_ref() != Some(&new) {
            for path in journal.replaced_parents() {
                journal.finish_parent(dir, path)?;
            }
            for file in &journal.files {
                let target = target(dir, &file.path)?;
                let _ = remove(&old_path(&target));
                let _ = remove(&new_path(&target));
            }
            close(dir)?;
            return Ok(None);
        }
        let recorded = now.as_ref() == Some(&new) && now != journal.before;
        Ok(Some(Self { journal, recorded }))
    }

    /// Places every staged file, or leaves the program waiting beside the running one.
    pub(crate) fn place(&self, dir: &Path, step: Step) -> io::Result<()> {
        for path in self.journal.replaced_parents() {
            let parent = target(dir, path)?;
            if exists(&parent)? && fs::symlink_metadata(&parent)?.is_file() {
                step()?;
                patient(|| fs::rename(&parent, old_path(&parent)))?;
                if let Some(directory) = parent.parent() {
                    sync_dir(directory);
                }
            }
        }
        let staging = dir.join(STAGING_DIR);
        let mut uses = BTreeMap::<&str, usize>::new();
        for file in &self.journal.files {
            *uses.entry(&file.sha256).or_default() += 1;
        }
        for (n, file) in self.journal.files.iter().enumerate() {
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
            let starts = is_startable(&staged)?;
            if file.replaces {
                // The new copy keeps the permissions of the file it replaces: an executable
                // stays one.
                let previous = fs::symlink_metadata(&target)?;
                if previous.is_file() {
                    fs::set_permissions(&staged, previous.permissions())?;
                }
                // The program needs no backup: it is last, and once it is new nothing goes back.
                // Only where it may have to be renamed away can a stop leave none.
                if !file.program || (cfg!(windows) && !self.journal.waits) {
                    let old = old_path(&target);
                    step()?;
                    // With a second name for the old file, the next step replaces the first one
                    // at once. A file system without links can only rename it away.
                    if fs::hard_link(&target, &old).is_err() && !file.program {
                        patient(|| fs::rename(&target, &old))?;
                    }
                }
            }
            if starts {
                let_start(&staged)?;
            }
            if n + 1 == self.journal.files.len() {
                // The last one says that the others are there.
                self.sync(dir);
            }
            step()?;
            if file.program && self.journal.waits {
                put(&staged, &new_path(&target))?;
            } else {
                put(&staged, &target)?;
            }
        }
        self.sync(dir);
        Ok(())
    }

    pub(crate) fn waits(&self) -> bool {
        self.journal.waits
    }

    /// The running program's path, when the new one beside it is all that is left to place.
    fn waiting(&self, dir: &Path) -> io::Result<Option<PathBuf>> {
        let Some((program, rest)) = self.journal.files.split_last() else {
            return Ok(None);
        };
        let target = target(dir, &program.path)?;
        if !self.journal.waits || !holds(&new_path(&target), &program.sha256)? {
            return Ok(None);
        }
        for file in rest {
            if !file.is_new(dir)? {
                return Ok(None);
            }
        }
        Ok(Some(target))
    }

    /// Whether the last file is the new one, so all of them were placed.
    fn settled(&self, dir: &Path) -> io::Result<bool> {
        if self.recorded {
            return Ok(true);
        }
        self.journal
            .files
            .last()
            .map_or(Ok(true), |file| file.is_new(dir))
    }

    /// [Swap::finish] for a swap that was interrupted after its last file. A file that something
    /// else changed since is left out of the manifest, so the next plan fetches it again.
    fn settle(mut self, dir: &Path, step: Step) -> io::Result<Recovered> {
        let mut changed = BTreeSet::new();
        for file in &self.journal.files {
            if !file.is_new(dir)? {
                changed.insert(file.path.clone());
            }
        }
        let listed = &mut self.journal.release.files;
        listed.retain(|entry| !changed.contains(&entry.path));
        self.finish(dir, step)?;
        Ok(Recovered::Finished)
    }

    /// Records the new release, deletes the files it dropped and closes the journal.
    pub(crate) fn finish(self, dir: &Path, step: Step) -> io::Result<()> {
        for path in self.journal.replaced_parents() {
            step()?;
            self.journal.finish_parent(dir, path)?;
        }
        for file in &self.journal.files {
            let target = target(dir, &file.path)?;
            let old = old_path(&target);
            if is_directory(&old) {
                // The files of the old release go; what is left is the player's.
                for (path, hash) in self
                    .journal
                    .removed_hashes
                    .iter()
                    .filter_map(|(path, hash)| {
                        let (parent, rest) = path.split_at_checked(file.path.len())?;
                        let same = parent == file.path
                            || cfg!(windows) && parent.eq_ignore_ascii_case(&file.path);
                        rest.strip_prefix('/')
                            .filter(|_| same)
                            .map(|rest| (rest, hash))
                    })
                {
                    step()?;
                    delete_dropped(&old, path, hash);
                }
                step()?;
                if !keep_directory(&old, &target) {
                    return Err(io::Error::other(
                        "could not preserve the previous directory",
                    ));
                }
            }
        }
        let temp = dir.join(LOCAL_TEMP);
        step()?;
        write_synced(&temp, &self.journal.release.to_json())?;
        step()?;
        put(&temp, &dir.join(LOCAL_MANIFEST))?;
        sync_dir(dir);
        // Only now: a full disk can stop the lines above at every start, and the game runs
        // meanwhile. A file the player made under a dropped name would be deleted by the next try.
        let removed: BTreeSet<_> = self.journal.removed.iter().collect();
        for (path, hash) in &self.journal.removed_hashes {
            step()?;
            if !removed.contains(path) && !separate_names(dir, path, &self.journal.release) {
                continue;
            }
            delete_dropped(dir, path, hash);
        }
        step()?;
        close(dir)
    }

    /// Puts the old files back. When one cannot be restored the others are, and the journal and
    /// the remaining backups stay for the next start.
    pub(crate) fn undo(self, dir: &Path, step: Step) -> io::Result<()> {
        let mut result = Ok(());
        for file in self.journal.files.iter().rev() {
            result = result.and(file.undo(dir, step));
        }
        result?;
        for path in self.journal.replaced_parents() {
            let parent = target(dir, path)?;
            let old = old_path(&parent);
            if exists(&old)? {
                // After undoing the children, anything still here belongs to the player.
                if exists(&parent)? {
                    step()?;
                    if fs::remove_dir(&parent).is_err() {
                        preserve(&parent, &parent)?;
                    }
                }
                step()?;
                patient(|| fs::rename(&old, &parent))?;
                if let Some(directory) = parent.parent() {
                    sync_dir(directory);
                }
            }
        }
        self.sync(dir);
        step()?;
        close(dir)
    }

    /// Makes what happened to the files last through a power cut before the next step.
    fn sync(&self, dir: &Path) {
        let parents: BTreeSet<_> = self
            .journal
            .files
            .iter()
            .filter_map(|file| Some(target(dir, &file.path).ok()?.parent()?.to_owned()))
            .collect();
        for parent in parents {
            sync_dir(&parent);
        }
    }
}

impl Placed {
    fn is_new(&self, dir: &Path) -> io::Result<bool> {
        holds(&target(dir, &self.path)?, &self.sha256)
    }

    fn undo(&self, dir: &Path, step: Step) -> io::Result<()> {
        let target = target(dir, &self.path)?;
        if self.program {
            // The new one cannot be deleted while it is the program that runs this; cleanup does
            // it later.
            step()?;
            let _ = fs::remove_file(new_path(&target));
        }
        if !self.replaces {
            // The journal precedes placement. An unrelated file may have appeared before
            // this entry's turn, or replaced the installed file before recovery.
            if self.is_new(dir)? {
                step()?;
                if remove(&target).is_err() {
                    put_away(&target)?;
                }
            }
            // A stop after creating a directory can leave it empty before the file is placed.
            remove_empty_parents(dir, Path::new(&self.path));
            return Ok(());
        }
        let old = old_path(&target);
        if is_directory(&old) {
            // The release has a file where a directory was.
            step()?;
            if self.is_new(dir).unwrap_or(false) {
                remove(&target)?;
            } else if exists(&target)? {
                preserve(&target, &target)?;
            }
            step()?;
            return patient(|| fs::rename(&old, &target));
        }
        if fs::symlink_metadata(&old).is_ok() {
            let hash = patient(|| hash_file(&old))?;
            step()?;
            if holds(&target, &hash).unwrap_or(false) {
                // Its turn had not come. Both names can be of one file in use, which Windows may
                // not delete; cleanup does it later.
                let _ = remove(&old);
                return Ok(());
            }
            // Only replace bytes from this update. A stop after moving an edit
            // leaves the original and journal in place for the next recovery.
            // This was a file in both releases. A directory here was never
            // created by the swap, so leave it in place and retry later.
            if is_directory(&target) {
                return Err(io::ErrorKind::IsADirectory.into());
            }
            if exists(&target)? && !self.is_new(dir).unwrap_or(false) {
                preserve(&target, &target)?;
                step()?;
            }
            return put(&old, &target);
        }
        if self.is_new(dir)? || fs::symlink_metadata(&target).is_err() {
            return Err(invalid(format!(
                "the last update was cut short and the backup of {} is gone; \
                 install the game again",
                self.path
            )));
        }
        // Its turn had not come, or it was put back already.
        Ok(())
    }
}

/// Finishes an update that is waiting for the game to close, or repairs one that was cut short
/// by a crash or a power cut: when every file was in place it finishes the new release, and
/// otherwise it puts the old files back.
///
/// Call it at the top of `main`, before anything reads the game's files, opens a window or
/// takes a lock. On Windows it may start the program again and end this process: the new program
/// first runs beside the old one, under `<name>.update-new`, and takes its name here once the
/// old one has closed. Only a program that calls this is updated that way.
///
/// After an error files of two releases may be mixed, so do not start the game. The kind says
/// what to tell the player:
///
/// - [`io::ErrorKind::WouldBlock`]: another copy is updating the game right now. Exit without a
///   message; an open one keeps this program in use, and that can make the update fail.
/// - [`io::ErrorKind::InvalidData`]: trying again will not help. The game has to be installed
///   again, which works over this install.
/// - any other: show it. The next start tries again.
pub fn recover(dir: &Path) -> io::Result<Recovered> {
    RECOVERS.store(true, Ordering::Relaxed);
    let args = || std::env::args_os().skip(1);
    if let Some(program) = waiting_name() {
        // Closing can take a game a while: up to a minute.
        let took = take_name(dir, 600, &mut |from, to| fs::rename(from, to), &mut || {
            Ok(())
        });
        // Not relaunch: that would start this waiting program again when the old release came
        // back, because Windows cannot delete a file that runs.
        let mut start = Command::new(program);
        if matches!(took, Ok(Recovered::Finished | Recovered::Nothing)) {
            start.env_remove(FAILED_ENV);
        } else {
            start.env(FAILED_ENV, "1");
        }
        let started = start.args(args()).spawn();
        std::process::exit(i32::from(took.is_err() || started.is_err()));
    }
    if !interrupted(dir) {
        return Ok(Recovered::Nothing);
    }
    // Both before anything moves: afterwards the system may name this program differently.
    let exe = std::env::current_exe()?;
    let running = running_program(dir);
    // The file this process was started from may be of the other release by the end.
    let start_again = || -> io::Result<Recovered> {
        Command::new(&exe).args(args()).spawn()?;
        std::process::exit(0)
    };
    let held = lock(dir, LOCK_TRIES)?;
    if !interrupted(dir) {
        // Another copy finished it while this one waited.
        drop(held);
        return if running.is_some() {
            start_again()
        } else {
            Ok(Recovered::Nothing)
        };
    }
    let before = match &running {
        Some(path) => Some(patient(|| hash_file(&target(dir, path)?))?),
        None => None,
    };
    let may_hand_over = running.as_deref().filter(|_| !updates_off());
    let done = match repair(dir, may_hand_over, &mut || Ok(())) {
        Ok(Repair::Done(done)) => done,
        Ok(Repair::HandOver(program)) => {
            drop(held);
            if relaunch(&program, args(), &[]).is_ok() {
                std::process::exit(0);
            }
            FAILED.store(true, Ordering::Relaxed);
            let _held = lock(dir, LOCK_TRIES)?;
            return undo_waiting(dir);
        }
        // Every file is new and only the record is missing, for example on a full disk. That is
        // no reason not to play; the next start tries again.
        Err(_) if complete(dir).unwrap_or(false) => Recovered::Finished,
        Err(error) => return Err(error),
    };
    if let (Recovered::Undone, Some(path), Some(before)) = (done, &running, before)
        && !holds(&target(dir, path)?, &before)?
    {
        drop(held);
        return start_again();
    }
    Ok(done)
}

fn complete(dir: &Path) -> io::Result<bool> {
    let Some(swap) = Swap::open(dir)? else {
        return Ok(false);
    };
    for file in &swap.journal.files {
        if !file.is_new(dir)? {
            return Ok(false);
        }
    }
    Ok(true)
}

/// Whether a swap was left in `dir`. Needs no lock, so an install that cannot be written starts.
pub(crate) fn interrupted(dir: &Path) -> bool {
    // One that cannot be looked at may be there; opening it tells what is wrong.
    exists(&dir.join(JOURNAL)).unwrap_or(true)
}

/// Whether anything has this name. Any other answer than yes or no is an error: a file taken for
/// a missing one would be deleted when the swap is undone.
fn exists(path: &Path) -> io::Result<bool> {
    match patient(|| fs::symlink_metadata(path)) {
        Ok(_) => Ok(true),
        Err(error)
            if matches!(
                error.kind(),
                io::ErrorKind::NotFound | io::ErrorKind::NotADirectory
            ) =>
        {
            Ok(false)
        }
        Err(error) => Err(error),
    }
}

/// Whether the program that runs is part of the install in `dir` and has not called [recover].
pub(crate) fn unprotected(dir: &Path) -> bool {
    !RECOVERS.load(Ordering::Relaxed) && running_program(dir).is_some()
}

/// Whether [apply](crate::apply) may leave the new program waiting for this one to close.
pub(crate) fn can_wait() -> bool {
    cfg!(windows) && RECOVERS.load(Ordering::Relaxed)
}

/// Only the install containing this program can repeat a failed hand-over on relaunch.
pub(crate) fn hand_over_failed(dir: &Path) -> bool {
    (FAILED.load(Ordering::Relaxed) || std::env::var_os(FAILED_ENV).is_some())
        && running_program(dir).is_some()
}

/// Whether the program of `release` ended before it could take its name, less than a day ago.
/// After that it gets another chance, because something passing may have stopped it.
pub(crate) fn refused(dir: &Path, release: &Manifest) -> bool {
    let path = dir.join(REFUSED);
    let recent = fs::metadata(&path)
        .and_then(|meta| meta.modified())
        .is_ok_and(|at| {
            at.elapsed()
                .is_ok_and(|age| age < Duration::from_secs(24 * 60 * 60))
        });
    recent && fs::read_to_string(&path).is_ok_and(|id| id == release_id(release))
}

/// The same for one release from every server: they fill in their own pins and regions.
pub(crate) fn release_id(release: &Manifest) -> String {
    let mut release = release.clone();
    release.pins.clear();
    release.regions.clear();
    release.signature = Default::default();
    hex(&Sha256::digest(release.to_json()))
}

/// Puts the old release back when the new program is still waiting; otherwise like [recover],
/// without ever starting a program. The caller holds the [lock].
pub(crate) fn undo_waiting(dir: &Path) -> io::Result<Recovered> {
    match repair(dir, None, &mut || Ok(()))? {
        Repair::Done(done) => Ok(done),
        Repair::HandOver(_) => unreachable!("no program to hand over from"),
    }
}

/// The [release_id] of the release whose program waits beside the running one for it to close.
pub(crate) fn waiting_release(dir: &Path) -> io::Result<Option<String>> {
    let Some(swap) = Swap::open(dir)? else {
        return Ok(None);
    };
    let waits = !swap.settled(dir)? && swap.waiting(dir)?.is_some();
    Ok(waits.then(|| release_id(&swap.journal.release)))
}

/// [undo_waiting], but a new program that waits is left alone. False when one does.
pub(crate) fn repair_unless_waiting(dir: &Path) -> io::Result<bool> {
    if let Some(swap) = Swap::open(dir)?
        && !swap.settled(dir)?
        && swap.waiting(dir)?.is_some()
    {
        return Ok(false);
    }
    undo_waiting(dir).map(|_| true)
}

#[derive(Debug)]
pub(crate) enum Repair {
    Done(Recovered),
    /// Everything but this program is new. Start the one that waits beside it and exit.
    HandOver(PathBuf),
}

/// `running` is the path in the release of the program that runs this: only that one can hand
/// over to its successor. The caller holds the [lock].
pub(crate) fn repair(dir: &Path, running: Option<&str>, step: Step) -> io::Result<Repair> {
    let Some(swap) = Swap::open(dir)? else {
        return Ok(Repair::Done(Recovered::Nothing));
    };
    if swap.settled(dir)? {
        return swap.settle(dir, step).map(Repair::Done);
    }
    let program = swap.journal.files.last().map(|file| file.path.as_str());
    let tried = dir.join(TRIED);
    if running
        .zip(program)
        .is_some_and(|(running, program)| running.eq_ignore_ascii_case(program))
        && let Some(program) = swap.waiting(dir)?
    {
        step()?;
        if tried.exists() {
            fs::write(dir.join(REFUSED), release_id(&swap.journal.release))?;
            return swap
                .undo(dir, step)
                .map(|()| Repair::Done(Recovered::Undone));
        }
        File::create(&tried)?;
        return Ok(Repair::HandOver(program));
    }
    swap.undo(dir, step)
        .map(|()| Repair::Done(Recovered::Undone))
}

/// The waiting program takes the name of the one it replaces, once that has closed, and finishes
/// the release. When `replace` keeps failing, the old release comes back.
pub(crate) fn take_name(
    dir: &Path,
    mut tries: u32,
    replace: &mut dyn FnMut(&Path, &Path) -> io::Result<()>,
    step: Step,
) -> io::Result<Recovered> {
    let _held = lock(dir, LOCK_TRIES)?;
    let left = interrupted(dir);
    let Some(swap) = Swap::open(dir)? else {
        // With a journal this program cannot read, the old release stays.
        return Ok(if left {
            Recovered::Undone
        } else {
            Recovered::Nothing
        });
    };
    if swap.settled(dir)? {
        return swap.settle(dir, step);
    }
    let Some(program) = swap.waiting(dir)? else {
        return swap.undo(dir, step).map(|()| Recovered::Undone);
    };
    step()?;
    while replace(&new_path(&program), &program).is_err() {
        if tries == 0 {
            return swap.undo(dir, step).map(|()| Recovered::Undone);
        }
        tries -= 1;
        thread::sleep(PAUSE);
    }
    sync_dir(program.parent().unwrap_or(dir));
    // From here on nothing goes back, whatever fails.
    swap.settle(dir, step)
}

/// Goes by the applied manifest and the backups when the journal is damaged. The files go back
/// only when that gives every file the manifest lists; otherwise nothing changes and the player
/// has to install the game again. That also works over this install: files that match the
/// manifest beside them are all this asks for.
fn without_journal(dir: &Path) -> io::Result<()> {
    let damaged =
        || invalid("the last update was cut short and cannot be repaired; install the game again");
    let release = fs::read(dir.join(LOCAL_MANIFEST))
        .and_then(|bytes| Manifest::parse(&bytes))
        .map_err(|_| damaged())?;
    let mut back = Vec::new();
    for entry in &release.files {
        let target = target(dir, &entry.path)?;
        if !holds(&target, &entry.sha256)? {
            let old = old_path(&target);
            if !holds(&old, &entry.sha256)? {
                return Err(damaged());
            }
            back.push((old, target));
        }
    }
    for (old, target) in back {
        put(&old, &target)?;
    }
    Ok(())
}

/// Between two tries at something another process is about to let go of.
const PAUSE: Duration = Duration::from_millis(100);

/// Placing files takes a moment, so a start waits ten seconds for another copy that does.
pub(crate) const LOCK_TRIES: u32 = 100;

/// Half a second, for a caller that must not wait for a whole update. A single try is not enough:
/// a program that starts at this moment holds every open file for an instant, also the lock of a
/// step that has just ended.
pub(crate) const BRIEF_TRIES: u32 = 5;

/// Keeps every other process from changing the install until the file is dropped. Fails with
/// [`io::ErrorKind::WouldBlock`] when another one holds it through all `tries`.
pub(crate) fn lock(dir: &Path, mut tries: u32) -> io::Result<File> {
    let file = patient(|| {
        File::options()
            .create(true)
            .truncate(false)
            .write(true)
            .open(dir.join(LOCK))
    })?;
    loop {
        match file.try_lock() {
            Ok(()) => return Ok(file),
            // This file system has no locks; an update there works as long as one copy runs.
            // Linux says ENOLCK for some network drives.
            Err(TryLockError::Error(error))
                if error.kind() == io::ErrorKind::Unsupported
                    || cfg!(target_os = "linux") && error.raw_os_error() == Some(37) =>
            {
                return Ok(file);
            }
            Err(TryLockError::WouldBlock) if tries > 0 => tries -= 1,
            Err(error) => return Err(error.into()),
        }
        thread::sleep(PAUSE);
    }
}

/// The swap is over.
fn close(dir: &Path) -> io::Result<()> {
    remove(&dir.join(JOURNAL))?;
    remove(&dir.join(TRIED))
}

/// Tries again for two seconds on Windows, where a virus scanner can hold any file for a moment.
fn patient<T>(mut action: impl FnMut() -> io::Result<T>) -> io::Result<T> {
    let mut tries = if cfg!(windows) { 20 } else { 0 };
    loop {
        match action() {
            Err(error)
                if tries > 0
                    && !matches!(
                        error.kind(),
                        io::ErrorKind::NotFound | io::ErrorKind::NotADirectory
                    ) =>
            {
                tries -= 1;
                thread::sleep(PAUSE);
            }
            result => return result,
        }
    }
}

/// Renames `from` over `to`. Windows cannot replace a file in use, such as a loaded library, but
/// it can rename it: that file then keeps running under another name until [cleanup] deletes it.
/// Between those two renames the name is free, for as long as one rename takes.
///
/// [cleanup]: crate::cleanup
fn put(from: &Path, to: &Path) -> io::Result<()> {
    patient(|| match fs::rename(from, to) {
        Err(_) if cfg!(windows) && from.is_file() && to.is_file() => {
            let away = put_away(to)?;
            fs::rename(from, to).inspect_err(|_| {
                let _ = fs::rename(&away, to);
            })
        }
        result => result,
    })
}

/// Frees the name of a file in use.
fn put_away(path: &Path) -> io::Result<PathBuf> {
    move_away(path, path)
}

/// Renames `path` to a free name that [cleanup](crate::cleanup) clears for `target`.
fn move_away(path: &Path, target: &Path) -> io::Result<PathBuf> {
    // An earlier one may still be in use as well.
    let away = away_paths(target)
        .find(|away| fs::remove_file(away).is_ok() || fs::symlink_metadata(away).is_err())
        .ok_or(io::ErrorKind::ResourceBusy)?;
    fs::rename(path, &away)?;
    Ok(away)
}

pub(crate) fn away_paths(target: &Path) -> impl Iterator<Item = PathBuf> {
    (0..4).map(move |n| beside(target, &format!(".{n}{AWAY_SUFFIX}")))
}

fn is_directory(path: &Path) -> bool {
    fs::symlink_metadata(path).is_ok_and(|meta| meta.is_dir())
}

/// Gives the backup of a directory that a file replaced a name where the player finds it, or
/// deletes it when it is empty. False when `backup` is no directory or could not be moved.
pub(crate) fn keep_directory(backup: &Path, target: &Path) -> bool {
    if !is_directory(backup) {
        return false;
    }
    if fs::remove_dir(backup).is_ok() {
        return true;
    }
    preserve(backup, target).is_ok()
}

fn preserve(source: &Path, target: &Path) -> io::Result<()> {
    let kept = (0..1000)
        .map(|n| match n {
            0 => beside(target, KEPT_SUFFIX),
            n => beside(target, &format!(".{n}{KEPT_SUFFIX}")),
        })
        .find(|path| exists(path).is_ok_and(|taken| !taken))
        .ok_or(io::ErrorKind::ResourceBusy)?;
    patient(|| fs::rename(source, &kept))?;
    if let Some(parent) = kept.parent() {
        sync_dir(parent);
    }
    log::warn!("Preserved {} as {}", source.display(), kept.display());
    Ok(())
}

/// Checks the downloads again under the [lock]: another copy that downloads at the same time
/// uses the same names, and can have put a part of a file there.
pub(crate) fn check_staged(dir: &Path, plan: &Plan) -> io::Result<()> {
    let staging = dir.join(STAGING_DIR);
    for sha256 in plan
        .files
        .iter()
        .map(|file| &file.sha256)
        .collect::<BTreeSet<_>>()
    {
        if !holds(&staging.join(sha256), sha256)? {
            return Err(invalid("a download is missing or damaged; update again"));
        }
    }
    Ok(())
}

/// Whether the system could start this file as a program, by its first bytes: a manifest does not
/// say which files of a release are programs.
fn is_startable(path: &Path) -> io::Result<bool> {
    if !cfg!(unix) {
        return Ok(false);
    }
    let mut head = Vec::new();
    File::open(path)?.take(4).read_to_end(&mut head)?;
    let formats: [&[u8]; 7] = [
        b"#!",
        b"\x7fELF",
        // Mach-O: one architecture in either byte order, and several.
        b"\xcf\xfa\xed\xfe",
        b"\xce\xfa\xed\xfe",
        b"\xfe\xed\xfa\xcf",
        b"\xfe\xed\xfa\xce",
        b"\xca\xfe\xba\xbe",
    ];
    Ok(formats.iter().any(|format| head.starts_with(format)))
}

/// Lets everyone who may read this file start it.
#[cfg(unix)]
fn let_start(path: &Path) -> io::Result<()> {
    use std::os::unix::fs::PermissionsExt;
    let mode = fs::metadata(path)?.permissions().mode();
    fs::set_permissions(path, fs::Permissions::from_mode(mode | (mode & 0o444) >> 2))
}

#[cfg(not(unix))]
fn let_start(_: &Path) -> io::Result<()> {
    Ok(())
}

/// Whether `path` is a file with this hash. A file that cannot be read is an error, not a no:
/// what follows would undo or finish the wrong release.
fn holds(path: &Path, sha256: &str) -> io::Result<bool> {
    match fs::metadata(path) {
        Ok(meta) if meta.is_file() => Ok(patient(|| hash_file(path))? == sha256),
        Ok(_) => Ok(false),
        Err(error)
            if matches!(
                error.kind(),
                io::ErrorKind::NotFound | io::ErrorKind::NotADirectory
            ) =>
        {
            Ok(false)
        }
        Err(error) => Err(error),
    }
}

/// The manifest of the release in place, when there is a readable one.
pub(crate) fn applied(dir: &Path) -> Option<Manifest> {
    Manifest::parse(&fs::read(dir.join(LOCAL_MANIFEST)).ok()?).ok()
}

/// Whether `release` seems to have the running program under a new name. An applied manifest
/// says so by itself. Without one, as in a copied install, the program is not in the release,
/// files of the release are here, and the only ones like the program (in its directory, with its
/// extension) are missing. A launcher that is no part of the release has the game's program
/// beside it, or nothing of the game yet.
fn program_renamed(dir: &Path, release: &Manifest, program: &str) -> io::Result<bool> {
    let listed = |file: &FileEntry| file.path.eq_ignore_ascii_case(program);
    if release.files.iter().any(listed) || applied(dir).is_some() {
        return Ok(false);
    }
    let like = |path: &str| {
        let (path, program) = (Path::new(path), Path::new(program));
        path.parent() == program.parent() && path.extension() == program.extension()
    };
    let (mut installed, mut new) = (false, false);
    for file in &release.files {
        let here = exists(&target(dir, &file.path)?)?;
        if like(&file.path) {
            if here {
                return Ok(false);
            }
            new = true;
        }
        installed |= here;
    }
    Ok(installed && new)
}

fn manifest_hash(dir: &Path) -> io::Result<Option<String>> {
    match patient(|| hash_file(&dir.join(LOCAL_MANIFEST))) {
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
        result => result.map(Some),
    }
}

fn write_synced(path: &Path, bytes: &[u8]) -> io::Result<()> {
    let mut file = patient(|| File::create(path))?;
    file.write_all(bytes)?;
    file.sync_all()
}

/// The name this program is to take, when it was started under the waiting one.
fn waiting_name() -> Option<PathBuf> {
    let exe = std::env::current_exe().ok()?;
    let name = exe.file_name()?.to_str()?.strip_suffix(NEW_SUFFIX)?;
    Some(exe.with_file_name(name))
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
    beside(target, OLD_SUFFIX)
}

pub(crate) fn new_path(target: &Path) -> PathBuf {
    beside(target, NEW_SUFFIX)
}

fn beside(target: &Path, suffix: &str) -> PathBuf {
    let mut name = target.file_name().unwrap_or(OsStr::new("")).to_os_string();
    name.push(suffix);
    target.with_file_name(name)
}

/// Deletes a file that may not be there, or whose directory may not be.
fn remove(path: &Path) -> io::Result<()> {
    match patient(|| fs::remove_file(path)) {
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

// Only after placement can both spellings of a case-only rename be listed.
fn separate_names(dir: &Path, old: &str, release: &Manifest) -> bool {
    let renamed = |f: &&FileEntry| f.path.eq_ignore_ascii_case(old);
    let Some(new) = release.files.iter().find(renamed) else {
        return false;
    };
    let mut parent = dir.to_owned();
    for (a, b) in old.split('/').zip(new.path.split('/')) {
        if a != b {
            let Ok(entries) = fs::read_dir(parent) else {
                return false;
            };
            let names: BTreeSet<_> = entries.flatten().map(|e| e.file_name()).collect();
            return names.contains(OsStr::new(a)) && names.contains(OsStr::new(b));
        }
        parent.push(a);
    }
    false
}

/// A stop before closing the journal can repeat this step. Leave unreadable and changed files alone.
fn delete_dropped(dir: &Path, path: &str, hash: &str) {
    if let Some(path) = safe_path(path) {
        let target = dir.join(&path);
        if holds(&target, hash).unwrap_or(false) && remove(&target).is_ok() {
            remove_empty_parents(dir, &path);
        }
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

/// Makes renames in `dir` last through a power cut, where the system can. Windows has no such call.
fn sync_dir(dir: &Path) {
    if cfg!(unix)
        && let Ok(dir) = File::open(dir)
    {
        let _ = dir.sync_all();
    }
}
