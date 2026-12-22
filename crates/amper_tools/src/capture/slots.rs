//! Kernel locks are released even on SIGKILL. A separate locked ticket makes
//! jobs visible while waiting in a server's local FIFO as well as for a slot.
#![allow(clippy::disallowed_methods)]

use std::{
    fs::{self, File, Permissions},
    io::{self, Write},
    os::unix::fs::{MetadataExt, PermissionsExt},
    path::{Path, PathBuf},
    sync::atomic::{AtomicU64, Ordering},
    time::{Duration, SystemTime},
};

const ROOT: &str = "/tmp/amper-capture-v1";
static NEXT: AtomicU64 = AtomicU64::new(0);

fn root() -> io::Result<&'static Path> {
    let path = Path::new(ROOT);
    shared_dir(path)?;
    Ok(path)
}

fn shared_dir(path: &Path) -> io::Result<()> {
    match fs::create_dir(path) {
        Ok(()) => return fs::set_permissions(path, Permissions::from_mode(0o1777)),
        Err(e) if e.kind() == io::ErrorKind::AlreadyExists => {}
        Err(e) => return Err(e),
    }
    // Another process may have created it a moment ago and not made it sticky yet. mkdir cannot do both
    // in one step on every system, so give it a second.
    for _ in 0..100 {
        let meta = path.symlink_metadata()?;
        if !meta.is_dir() {
            break;
        }
        if meta.permissions().mode() & 0o1000 != 0 {
            return Ok(());
        }
        // wall-clock: poll backoff, there is nothing to wait on
        std::thread::sleep(Duration::from_millis(10));
    }
    Err(io::Error::other("unsafe capture lock directory"))
}

fn count() -> io::Result<usize> {
    std::env::var("AMPER_CAPTURE_SLOTS")
        .unwrap_or_else(|_| "1".into())
        .parse()
        .ok()
        .filter(|n| (1..=1024).contains(n))
        .ok_or_else(|| io::Error::other("AMPER_CAPTURE_SLOTS must be 1..=1024"))
}

pub(super) struct Ticket {
    path: PathBuf,
    file: File,
}

impl Drop for Ticket {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.path);
    }
}

/// Keep this guard alive through GPU readback. Never unlink slot files:
/// waiters must always lock the same inode.
pub struct Slot {
    _ticket: Ticket,
    _lock: File,
}

fn available(path: &Path) -> io::Result<Option<File>> {
    let file = match File::create_new(path) {
        Ok(file) => {
            file.set_permissions(Permissions::from_mode(0o644))?;
            file
        }
        Err(e) if e.kind() == io::ErrorKind::AlreadyExists => File::open(path)?,
        Err(e) => return Err(e),
    };
    match file.try_lock() {
        Ok(()) => Ok(Some(file)),
        Err(fs::TryLockError::WouldBlock) => Ok(None),
        Err(fs::TryLockError::Error(e)) => Err(e),
    }
}

impl Ticket {
    pub(super) fn new(label: &str) -> io::Result<Self> {
        let time = SystemTime::now()
            .duration_since(SystemTime::UNIX_EPOCH)
            .map_err(io::Error::other)?
            .as_nanos();
        let path = root()?.join(format!(
            "job-{time}-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        loop {
            let file = File::create_new(&path)?;
            file.lock()?;
            // Status may have found the file between creation and locking.
            if file.metadata()?.nlink() == 0 {
                continue;
            }
            let mut ticket = Self { path, file };
            ticket.file.set_permissions(Permissions::from_mode(0o644))?;
            writeln!(ticket.file, "pid={} {label:?}", std::process::id())?;
            return Ok(ticket);
        }
    }

    pub(super) fn acquire(mut self) -> io::Result<Slot> {
        let slots = count()?;
        loop {
            for i in 0..slots {
                if let Some(lock) = available(&Path::new(ROOT).join(format!("slot-{i}")))? {
                    writeln!(self.file, "slot={i}")?;
                    return Ok(Slot {
                        _ticket: self,
                        _lock: lock,
                    });
                }
            }
            std::thread::sleep(Duration::from_millis(30));
        }
    }
}

/// Wait for one of `AMPER_CAPTURE_SLOTS` slots (1–1024, default 1). All processes sharing the
/// lock directory must agree on the count.
/// Reserve one machine-wide capture slot.
pub fn acquire(label: &str) -> io::Result<Slot> {
    Ticket::new(label)?.acquire()
}

/// List active tickets with their slot or queue state. Skip unlocked ticket files.
pub fn status() -> io::Result<String> {
    let mut jobs = Vec::new();
    for entry in fs::read_dir(root()?)? {
        let entry = entry?;
        if !entry.file_name().as_encoded_bytes().starts_with(b"job-")
            || !entry.file_type()?.is_file()
        {
            continue;
        }
        let path = entry.path();
        let mut file = match File::open(&path) {
            Ok(f) => f,
            Err(e)
                if matches!(
                    e.kind(),
                    io::ErrorKind::NotFound | io::ErrorKind::PermissionDenied
                ) =>
            {
                continue;
            }
            Err(e) => return Err(e),
        };
        match file.try_lock() {
            Ok(()) => {
                // Only job files are disposable. The sticky directory protects other owners.
                match fs::remove_file(&path) {
                    Ok(()) => {}
                    Err(e)
                        if matches!(
                            e.kind(),
                            io::ErrorKind::NotFound | io::ErrorKind::PermissionDenied
                        ) => {}
                    Err(e) => return Err(e),
                }
                continue;
            }
            Err(fs::TryLockError::WouldBlock) => {}
            Err(fs::TryLockError::Error(e)) => return Err(e),
        }
        let data = io::read_to_string(&mut file)?;
        let mut lines = data.lines();
        if let Some(job) = lines.next() {
            jobs.push((path, format!("{} {job}", lines.next().unwrap_or("queued"))));
        }
    }
    jobs.sort();
    let mut out = format!("slots={} jobs={}\n", count()?, jobs.len());
    for (_, row) in jobs {
        out.push_str(&row);
        out.push('\n');
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_directory_that_never_becomes_sticky_is_refused() {
        let dir = tempfile::tempdir().unwrap();
        let error = shared_dir(dir.path()).unwrap_err();
        assert_eq!(error.to_string(), "unsafe capture lock directory");
    }

    #[test]
    fn processes_starting_together_share_a_new_lock_directory() {
        let parent = tempfile::tempdir().unwrap();
        for round in 0..200 {
            let path = parent.path().join(round.to_string());
            let start = std::sync::Barrier::new(4);
            std::thread::scope(|scope| {
                for _ in 0..4 {
                    scope.spawn(|| {
                        start.wait();
                        shared_dir(&path).unwrap();
                    });
                }
            });
        }
    }

    #[test]
    fn status_removes_abandoned_tickets() {
        let ticket = Ticket::new("abandoned").unwrap();
        let path = ticket.path.clone();
        ticket.file.unlock().unwrap();
        // A concurrent status call (another test or process sharing the lock
        // directory) may hold the abandoned ticket while it removes it, so
        // this call skips the file. Block until that caller lets go, then
        // look again.
        status().unwrap();
        if let Ok(file) = File::open(&path) {
            file.lock().unwrap();
            drop(file);
            status().unwrap();
        }
        assert!(!path.exists());
    }

    #[test]
    fn ticket_tracks_wait_running_and_release() {
        let label = format!("slot-test-{}", std::process::id());
        let ticket = Ticket::new(&label).unwrap();
        let row = || {
            status()
                .unwrap()
                .lines()
                .find(|line| line.contains(&label))
                .map(str::to_owned)
        };
        assert!(row().unwrap().starts_with("queued"));
        let guard = ticket.acquire().unwrap();
        let running = row().unwrap();
        let slot = running.split_whitespace().next().unwrap().replace('=', "-");
        assert!(slot.starts_with("slot-"));
        assert!(available(&root().unwrap().join(slot)).unwrap().is_none());
        drop(guard);
        assert!(row().is_none());
    }
}
