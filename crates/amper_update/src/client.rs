use crate::{
    FileEntry, LOCAL_MANIFEST, Manifest, NO_UPDATE_ENV, STAGING_DIR, hash_file,
    manifest::{hex, invalid},
    safe_path,
    swap::{
        BRIEF_TRIES, JOURNAL_TEMP, LOCK_TRIES, Recovered, Swap, applied, away_paths, can_wait,
        check_staged, delete_stuck, hand_over_failed, interrupted, keep_directory, lock, new_path,
        old_path, refused, repair_unless_waiting, running_program, stuck, undo_waiting,
        unprotected, waits_for,
    },
    updates_off,
};
use sha2::{Digest, Sha256};
use std::{
    collections::BTreeSet,
    ffi::OsStr,
    fs,
    io::{self, Read, Write},
    path::Path,
    process::Command,
    sync::Once,
};

/// The files a client lacks for a release.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Plan {
    pub version: String,
    pub files: Vec<FileEntry>,
    /// Total download progress in bytes, counting identical contents once.
    pub bytes: u64,
    /// Paths the last applied manifest lists and this release does not: [apply] deletes them.
    /// With them go files of earlier releases that could not be deleted then.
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
/// ([updates_off]) the plan is empty. So it is for a day when the program of `remote` ended
/// twice before it could take over ([recover](crate::recover)): the player keeps the old one.
pub fn plan(dir: &Path, remote: &Manifest) -> io::Result<Plan> {
    static WARNED: Once = Once::new();
    if unprotected(dir) {
        WARNED.call_once(|| {
            log::warn!(
                "this game never called amper_update::recover: an update that is cut short can \
                 leave it broken. Call it at the top of main"
            );
        });
    }
    if updates_off() || refused(dir, remote) {
        return Ok(Plan {
            version: remote.version.clone(),
            files: Vec::new(),
            bytes: 0,
            removed: Vec::new(),
        });
    }
    let local = applied(dir);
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
    let mut removed: Vec<String> = local
        .iter()
        .flat_map(|local| &local.files)
        .filter(|f| !kept.contains(&f.path.to_ascii_lowercase()))
        .map(|f| f.path.clone())
        .collect();
    // Only along with other work: a file that stays stuck would make every check find an update.
    if !files.is_empty() || !removed.is_empty() {
        removed.extend(stuck(dir, remote));
    }
    let mut hashes = BTreeSet::new();
    let bytes = files
        .iter()
        .filter(|file| hashes.insert(&file.sha256))
        .map(|file| file.size)
        .sum();
    Ok(Plan {
        version: remote.version.clone(),
        bytes,
        files,
        removed,
    })
}

/// Downloads every planned file into [STAGING_DIR] under `dir`. `fetch` writes one file's body;
/// each is checked against its listed size and hash as it arrives, so a short, long or altered
/// body fails here and nothing in the install changes. `progress` receives byte counts as they
/// are written. A failure deletes what had arrived; [download_resumable] keeps it for the next
/// try. Fails with updates off ([updates_off]).
pub fn download(
    dir: &Path,
    plan: &Plan,
    fetch: &mut dyn FnMut(&FileEntry, &mut dyn Write) -> io::Result<()>,
    progress: &mut dyn FnMut(u64),
) -> io::Result<()> {
    refuse_when_off()?;
    let staging = dir.join(STAGING_DIR);
    fs::create_dir_all(dir)?;
    let _held = lock(dir, BRIEF_TRIES)?;
    remove_staging(&staging)?;
    let result = stage(
        dir,
        plan,
        &mut |entry, offset, out| {
            if offset > 0 {
                return Err(invalid("a new download starts at its first byte"));
            }
            fetch(entry, out)
        },
        progress,
    );
    if result.is_err() {
        let _ = fs::remove_dir_all(&staging);
    }
    result
}

/// [download] that continues where an earlier call stopped. When it fails, the files that
/// arrived and the part of the one being written stay in [STAGING_DIR]; the next call, for this
/// or a newer release, uses what it still needs and deletes the rest. `fetch` writes one file's
/// body from the given byte on. A kept part is hashed again first, so the finished file is
/// checked whole. When a continued file does not match, it is fetched once more from its first
/// byte. `progress` also receives the bytes that were already here. [cleanup] deletes
/// everything kept, so call it when the game starts and not between tries.
pub fn download_resumable(
    dir: &Path,
    plan: &Plan,
    fetch: &mut dyn FnMut(&FileEntry, u64, &mut dyn Write) -> io::Result<()>,
    progress: &mut dyn FnMut(u64),
) -> io::Result<()> {
    refuse_when_off()?;
    fs::create_dir_all(dir)?;
    let _held = lock(dir, BRIEF_TRIES)?;
    stage(dir, plan, fetch, progress)
}

// Both callers hold the install lock through pruning, writing and cleanup.
fn stage(
    dir: &Path,
    plan: &Plan,
    fetch: &mut dyn FnMut(&FileEntry, u64, &mut dyn Write) -> io::Result<()>,
    progress: &mut dyn FnMut(u64),
) -> io::Result<()> {
    let staging = dir.join(STAGING_DIR);
    fs::create_dir_all(&staging)?;
    prune(&staging, plan)?;
    let mut done = BTreeSet::new();
    for entry in &plan.files {
        if !done.insert(entry.sha256.as_str()) {
            continue;
        }
        let staged = staging.join(&entry.sha256);
        if staged.exists() {
            if hash_file(&staged)? == entry.sha256 {
                progress(entry.size);
                continue;
            }
            fs::remove_file(&staged)?;
        }
        let part = staging.join(format!("{}{PART_SUFFIX}", entry.sha256));
        // Bytes of this file already counted, so a second pass over them is not.
        let mut counted = 0;
        loop {
            let mut out = Checked::open(&part, entry.size, &mut counted, &mut *progress)?;
            let offset = out.written;
            if offset < entry.size || entry.size == 0 {
                let fetched = fetch(entry, offset, &mut out);
                if out.overrun {
                    drop(out);
                    fs::remove_file(&part)?;
                    return Err(invalid(format!(
                        "download of {} is longer than listed",
                        entry.path
                    )));
                }
                fetched?;
            }
            if out.written < entry.size {
                return Err(invalid(format!("download of {} stopped early", entry.path)));
            }
            if hex(&out.hasher.finalize_reset()) == entry.sha256 {
                out.file.sync_all()?;
                drop(out);
                fs::rename(&part, &staged)?;
                break;
            }
            drop(out);
            fs::remove_file(&part)?;
            if offset == 0 {
                return Err(invalid(format!("download of {} did not match", entry.path)));
            }
        }
    }
    Ok(())
}

/// Ends the name of a staged file that has not arrived whole.
const PART_SUFFIX: &str = ".part";

fn remove_staging(staging: &Path) -> io::Result<()> {
    match fs::remove_dir_all(staging) {
        Err(error) if error.kind() != io::ErrorKind::NotFound => Err(error),
        _ => Ok(()),
    }
}

/// Deletes what an earlier try left in `staging` for a file this plan does not need.
fn prune(staging: &Path, plan: &Plan) -> io::Result<()> {
    let needed: BTreeSet<&str> = plan.files.iter().map(|f| f.sha256.as_str()).collect();
    for item in fs::read_dir(staging)? {
        let item = item?;
        let name = item.file_name();
        let name = name.to_str().unwrap_or_default();
        if !needed.contains(name.strip_suffix(PART_SUFFIX).unwrap_or(name)) {
            fs::remove_file(item.path())?;
        }
    }
    Ok(())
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
    /// The body went on past its listed size.
    overrun: bool,
    counted: &'a mut u64,
    progress: &'a mut dyn FnMut(u64),
}

impl<'a> Checked<'a> {
    /// Opens the part of a file at `path`, hashing what is already there.
    fn open(
        path: &Path,
        size: u64,
        counted: &'a mut u64,
        progress: &'a mut dyn FnMut(u64),
    ) -> io::Result<Self> {
        let file = fs::OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .open(path)?;
        let mut out = Self {
            file,
            hasher: Sha256::new(),
            written: 0,
            size,
            overrun: false,
            counted,
            progress,
        };
        if out.file.metadata()?.len() > size {
            out.file.set_len(0)?;
        }
        let mut chunk = vec![0; 64 << 10];
        loop {
            let count = out.file.read(&mut chunk)?;
            if count == 0 {
                return Ok(out);
            }
            out.took(&chunk[..count]);
        }
    }

    fn took(&mut self, bytes: &[u8]) {
        self.hasher.update(bytes);
        self.written += bytes.len() as u64;
        if self.written > *self.counted {
            (self.progress)(self.written - *self.counted);
            *self.counted = self.written;
        }
    }
}

impl Write for Checked<'_> {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        if self.written + buf.len() as u64 > self.size {
            self.overrun = true;
            return Err(invalid("download longer than listed"));
        }
        self.file.write_all(buf)?;
        self.took(buf);
        Ok(buf.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        self.file.flush()
    }
}

/// Moves the staged files into place and records `remote` as the applied manifest. The files it
/// replaces are kept beside the new ones (`<name>.update-old`) until [cleanup]; on any failure
/// they are put back and the install is as it was. Once the release is recorded, the files it no
/// longer lists are deleted, with any directory that empties. Where a file takes the place of a
/// directory, other files in it are kept in `<name>.update-kept` ([KEPT_SUFFIX](crate::KEPT_SUFFIX)); one that cannot be deleted is left
/// behind, and [cleanup] and the next release try again. Fails with updates off ([updates_off]).
///
/// A process that stops halfway leaves a journal, and the next start repairs the install
/// ([recover](crate::recover)). The program that runs this is placed last, when it is in `dir`,
/// so until everything else is in place the old one starts. On Windows it cannot be replaced
/// while it runs: the new one waits beside it, and [relaunch] or the next start puts it in
/// place. That needs a program that calls [recover](crate::recover); for any other the running
/// one is renamed away.
///
/// Fails without changing anything when the install no longer fits `plan`, because another copy
/// of the game updated it. That also goes for a copy that left this release waiting on Windows:
/// the new program takes over as soon as every copy has closed.
pub fn apply(dir: &Path, remote: &Manifest, plan: &Plan) -> io::Result<()> {
    refuse_when_off()?;
    if hand_over_failed() {
        return Err(io::Error::other(
            "the update could not replace the running game; close every copy and start it again",
        ));
    }
    let _held = lock(dir, LOCK_TRIES)?;
    if waits_for(dir, remote)? {
        return Err(io::Error::other(
            "the update is ready and waits for the game to close; close every copy and start it again",
        ));
    }
    if undo_waiting(dir)? != Recovered::Nothing || self::plan(dir, remote)? != *plan {
        return Err(io::Error::other(
            "the installed files have changed; check for updates again",
        ));
    }
    let program = running_program(dir);
    let steps = &mut || Ok(());
    let result = check_staged(dir, plan)
        .and_then(|()| Swap::begin(dir, remote, plan, program.as_deref(), can_wait(), steps))
        .and_then(|swap| match swap.place(dir, &mut || Ok(())) {
            Ok(()) if swap.waits() => Ok(()),
            Ok(()) => swap.finish(dir, &mut || Ok(())).map_err(|error| {
                io::Error::other(format!(
                    "the update is in place but could not be recorded ({error}); \
                         close the game and start it again"
                ))
            }),
            Err(error) => Err(match swap.undo(dir, &mut || Ok(())) {
                Ok(()) => error,
                Err(undo) => io::Error::other(format!(
                    "the update failed ({error}) and is not fully undone ({undo}); \
                         close the game and start it again"
                )),
            }),
        });
    let _ = fs::remove_dir_all(dir.join(STAGING_DIR));
    result
}

/// Removes what an update left behind: the staging directory and the kept copies of every file
/// the applied manifest lists, and files that an update could not delete. A copy still in use (the previous process has not exited yet)
/// stays until a later start. An update that was cut short is repaired first, as
/// [recover](crate::recover) does, but this never starts or ends a program: a new one that waits
/// is left alone. When the repair fails or another copy is updating, everything stays.
pub fn cleanup(dir: &Path) {
    if !interrupted(dir) && !dir.join(LOCAL_MANIFEST).exists() {
        return;
    }
    let Ok(_held) = lock(dir, BRIEF_TRIES) else {
        return;
    };
    if !repair_unless_waiting(dir).unwrap_or(false) {
        return;
    }
    let _ = fs::remove_dir_all(dir.join(STAGING_DIR));
    let _ = fs::remove_file(dir.join(JOURNAL_TEMP));
    let Some(local) = applied(dir) else {
        return;
    };
    delete_stuck(dir, &local);
    for entry in &local.files {
        if let Some(path) = safe_path(&entry.path) {
            let target = dir.join(path);
            // An engine up to 0.3.29 left directories under these names.
            for backup in away_paths(&target).chain([old_path(&target)]) {
                keep_directory(&backup, &target);
            }
            let _ = fs::remove_file(old_path(&target));
            let _ = fs::remove_file(new_path(&target));
            for away in away_paths(&target) {
                let _ = fs::remove_file(away);
            }
        }
    }
}

/// Starts `exe` again with `args` and the extra environment. The caller exits next, within a
/// minute. When [apply] left the new program waiting beside `exe`, that one starts; it takes the
/// name once the caller has closed.
pub fn relaunch<I, S>(exe: &Path, args: I, env: &[(&str, &str)]) -> io::Result<()>
where
    I: IntoIterator<Item = S>,
    S: AsRef<OsStr>,
{
    let new = new_path(exe);
    // Without a journal it is left over from an update that was undone.
    let waits = new.is_file() && exe.ancestors().skip(1).any(interrupted);
    Command::new(if waits { &new } else { exe })
        .args(args)
        .envs(env.iter().copied())
        .spawn()
        .map(drop)
}
