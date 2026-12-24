//! Puts a checked release in place so that a stop at any moment can be repaired.
//!
//! A journal beside the manifest names every file before the first one changes. The running
//! program is placed last, in one rename, and that settles the update: until then the next start
//! puts the old files back, and from then on it finishes the new release.
//!
//! Windows refuses to replace a program that runs. There the new one waits beside it under
//! another name ([NEW_SUFFIX]) and is started under that name. It waits until the old one has
//! closed, takes its name and starts again as itself ([recover]).

use crate::{
    LOCAL_MANIFEST, Manifest, NEW_SUFFIX, OLD_SUFFIX, Plan, STAGING_DIR, hash_file,
    manifest::invalid, relaunch, safe_path, updates_off,
};
use serde::{Deserialize, Serialize};
use std::{
    collections::BTreeMap,
    ffi::OsStr,
    fs::{self, File, TryLockError},
    io::{self, Read, Write},
    path::{Path, PathBuf},
    process::Command,
    thread,
    time::Duration,
};

/// Lists the swap under way, in the install directory. The process working on it keeps the file
/// locked; the lock goes when that process does.
pub(crate) const JOURNAL: &str = "update-manifest.json.pending";

/// The journal while it is written; nothing has changed yet.
pub(crate) const JOURNAL_TEMP: &str = "update-manifest.json.pending.tmp";

/// Left when a start handed over to the waiting program, so that one that does not work is tried
/// once and the start after that goes back to the old release.
const TRIED: &str = "update-manifest.json.tried";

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
    /// The last file is the running program and waits for it to close.
    waits: bool,
    removed: Vec<String>,
}

#[derive(Serialize, Deserialize)]
struct Placed {
    path: String,
    sha256: String,
    /// The install had this file before.
    replaces: bool,
    program: bool,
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
        waits: bool,
        step: Step,
    ) -> io::Result<Self> {
        let is_program = |path: &str| program.is_some_and(|p| path.eq_ignore_ascii_case(p));
        let mut files = Vec::new();
        for entry in &plan.files {
            let target = target(dir, &entry.path)?;
            // A copy left by an update before this one must not pass for this one's backup.
            step()?;
            remove(&old_path(&target))?;
            files.push(Placed {
                program: is_program(&entry.path),
                path: entry.path.clone(),
                sha256: entry.sha256.clone(),
                replaces: fs::symlink_metadata(&target).is_ok(),
            });
        }
        files.sort_by_key(|file| file.program);
        let journal = Journal {
            release: release.clone(),
            waits: waits && files.last().is_some_and(|file| file.program),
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

    /// The swap an earlier process left, once no other process works on it. `None` when there is
    /// none, also after a journal that cannot be read was dealt with ([without_journal]).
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
            thread::sleep(PAUSE);
        }
        let mut bytes = Vec::new();
        lock.read_to_end(&mut bytes)?;
        let Ok(journal) = serde_json::from_slice(&bytes) else {
            without_journal(dir)?;
            remove(&dir.join(TRIED))?;
            remove(&dir.join(JOURNAL))?;
            return Ok(None);
        };
        Ok(Some(Self { journal, lock }))
    }

    /// Places every staged file, or leaves the program waiting beside the running one.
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
                // The program needs no backup: it is last, and once it is new nothing goes back.
                if !file.program {
                    let old = old_path(&target);
                    step()?;
                    // With a second name for the old file, the rename below replaces the first
                    // one in a single step. Windows cannot do that to a file in use, only rename
                    // it away, and neither can a file system without links.
                    if cfg!(windows) || fs::hard_link(&target, &old).is_err() {
                        fs::rename(&target, &old)?;
                    }
                }
            }
            step()?;
            if file.program && self.journal.waits {
                fs::rename(&staged, new_path(&target))?;
            } else {
                fs::rename(&staged, &target)?;
            }
        }
        Ok(())
    }

    pub(crate) fn waits(&self) -> bool {
        self.journal.waits
    }

    /// The running program's path, when the new one beside it is all that is left to place.
    fn waiting(&self, dir: &Path) -> Option<PathBuf> {
        let (program, rest) = self.journal.files.split_last()?;
        let target = target(dir, &program.path).ok()?;
        (self.journal.waits
            && hash_file(&new_path(&target)).is_ok_and(|hash| hash == program.sha256)
            && rest.iter().all(|file| file.is_new(dir)))
        .then_some(target)
    }

    /// Whether the last file is the new one, so all of them were placed.
    fn settled(&self, dir: &Path) -> bool {
        self.journal
            .files
            .last()
            .is_none_or(|file| file.is_new(dir))
    }

    /// [Swap::finish] for a swap that was interrupted after its last file.
    fn settle(self, dir: &Path, step: Step) -> io::Result<Recovered> {
        if self.journal.files.iter().all(|file| file.is_new(dir)) {
            self.finish(dir, step)?;
        } else {
            // Something else changed a file since. Without the manifest the next plan reads
            // them all and fetches it again.
            step()?;
            remove(&dir.join(LOCAL_MANIFEST))?;
            step()?;
            self.close(dir)?;
        }
        Ok(Recovered::Finished)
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
        remove(&dir.join(TRIED))?;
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
        if self.program {
            // The new one cannot be deleted while it is the program that runs this; cleanup does
            // it later.
            let _ = remove(&new_path(&target));
        }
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

/// Finishes an update that is waiting for the game to close, or repairs one that was cut short
/// by a crash or a power cut: when every file was in place it finishes the new release, and
/// otherwise it puts the old files back.
///
/// Call it at the top of `main`, before anything reads the game's files, opens a window or
/// takes a lock. On Windows it may start the program again and end this process: the new program
/// first runs beside the old one, under `<name>.update-new`, and takes its name here once the
/// old one has closed. [cleanup](crate::cleanup) calls this too, but often too late, and it
/// cannot say when it failed. After an error files of two releases may be mixed, so show it and
/// do not start the game; the next call tries again. [`io::ErrorKind::InvalidData`] means that
/// trying again will not help: the journal is damaged, the files cannot be told apart, and the
/// game has to be installed again. While another process applies an update this waits
/// for it, for up to ten seconds.
pub fn recover(dir: &Path) -> io::Result<Recovered> {
    let args = || std::env::args_os().skip(1);
    if let Some(program) = waiting_name() {
        // Closing can take a game a while: up to a minute.
        let took = take_name(dir, 600, &mut |from, to| fs::rename(from, to), &mut || {
            Ok(())
        });
        // Not relaunch: that would start this waiting program again when the old release came
        // back, because Windows cannot delete a file that runs.
        let started = Command::new(&program).args(args()).spawn();
        std::process::exit(i32::from(took.is_err() || started.is_err()));
    }
    match repair(dir, !updates_off(), &mut || Ok(()))? {
        Repair::Done(done) => Ok(done),
        Repair::HandOver(program) => {
            if relaunch(&program, args(), &[]).is_ok() {
                std::process::exit(0);
            }
            undo_waiting(dir)
        }
    }
}

/// Puts the old release back when the new program is still waiting; otherwise like [recover],
/// without ever starting a program.
pub(crate) fn undo_waiting(dir: &Path) -> io::Result<Recovered> {
    match repair(dir, false, &mut || Ok(()))? {
        Repair::Done(done) => Ok(done),
        Repair::HandOver(_) => unreachable!("not allowed to hand over"),
    }
}

#[derive(Debug)]
pub(crate) enum Repair {
    Done(Recovered),
    /// Everything but this program is new. Start the one that waits beside it and exit.
    HandOver(PathBuf),
}

pub(crate) fn repair(dir: &Path, may_hand_over: bool, step: Step) -> io::Result<Repair> {
    let Some(swap) = Swap::open(dir)? else {
        return Ok(Repair::Done(Recovered::Nothing));
    };
    if swap.settled(dir) {
        return swap.settle(dir, step).map(Repair::Done);
    }
    let tried = dir.join(TRIED);
    if may_hand_over
        && !tried.exists()
        && let Some(program) = swap.waiting(dir)
    {
        step()?;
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
    let Some(swap) = Swap::open(dir)? else {
        return Ok(Recovered::Nothing);
    };
    if let Some(program) = swap.waiting(dir) {
        step()?;
        while replace(&new_path(&program), &program).is_err() {
            if tries == 0 {
                return swap.undo(dir, step).map(|()| Recovered::Undone);
            }
            tries -= 1;
            thread::sleep(PAUSE);
        }
    }
    if swap.settled(dir) {
        swap.settle(dir, step)
    } else {
        swap.undo(dir, step).map(|()| Recovered::Undone)
    }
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
        let holds = |path: &Path| hash_file(path).is_ok_and(|hash| hash == entry.sha256);
        if !holds(&target) {
            let old = old_path(&target);
            if !holds(&old) {
                return Err(damaged());
            }
            back.push((old, target));
        }
    }
    for (old, target) in back {
        fs::rename(old, target)?;
    }
    Ok(())
}

/// Between two tries at something another process is about to let go of.
const PAUSE: Duration = Duration::from_millis(100);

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
