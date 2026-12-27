//! The sessions this device holds for one account service, shared by every running copy of a game.
//!
//! One file has the current session. A session that another one replaces moves to a place of its
//! own beside it, so no key to a guest is ever overwritten: it goes only once the service has said
//! that it is not a guest's or that it has ended.
use crate::{Remembered, Token, remembered};
use std::{
    fs, io,
    path::{Path, PathBuf},
    time::Duration,
};

/// More guests than one device collects. Without a free place, the current file stays as it is.
const WAITING: usize = 16;
const LOCK_TRIES: u32 = 200;
const LOCK_PAUSE: Duration = Duration::from_millis(10);

#[derive(Default)]
pub(crate) struct Held {
    /// The current session first.
    pub tokens: Vec<Token>,
    /// A file exists that cannot be read now.
    pub unreadable: bool,
}

pub(crate) enum Replaced {
    /// The new session is stored. These moved to a waiting place.
    Yes(Vec<Token>),
    /// Another copy stored a session that the caller doesn't know yet. Nothing was written.
    Changed,
}

pub(crate) struct Device {
    directory: PathBuf,
    origin: String,
}

impl Device {
    /// The sessions for the service at `origin`, kept in `directory`.
    pub fn new(directory: PathBuf, origin: String) -> Self {
        Self { directory, origin }
    }

    fn current(&self) -> PathBuf {
        remembered::path(&self.directory, &self.origin)
    }

    fn waiting(&self) -> impl Iterator<Item = PathBuf> {
        (0..WAITING)
            .map(|n| remembered::path(&self.directory, &format!("{}/waiting/{n}", self.origin)))
    }

    /// Reads without the lock: every file is replaced whole. A session that moves meanwhile can be
    /// missed, so [`Self::replace`] looks again.
    pub fn held(&self) -> Held {
        let mut held = Held::default();
        for place in std::iter::once(self.current()).chain(self.waiting()) {
            match read(&place) {
                Ok(File::Session(token)) if !held.tokens.contains(&token) => {
                    held.tokens.push(token)
                }
                Err(_) => held.unreadable = true,
                _ => {}
            }
        }
        held
    }

    /// Makes `new` the current session. The one it replaces waits on the device unless it is in
    /// `spent`, and so do `own`, which this copy used but may not have stored. With `known`, a session
    /// on the disk that is not in it stops this.
    pub fn replace(
        &mut self,
        new: &Token,
        own: &[Token],
        spent: &[Token],
        known: Option<&[Token]>,
    ) -> io::Result<Replaced> {
        let _lock = self.lock()?;
        if let Some(known) = known {
            let held = self.held();
            if held.unreadable {
                return Err(io::ErrorKind::Other.into());
            }
            if held.tokens.iter().any(|token| !known.contains(token)) {
                return Ok(Replaced::Changed);
            }
        }
        let current = self.current();
        let mut moved = Vec::new();
        // Where the current file went, to bring it back if the new one cannot be written.
        let mut aside = None;
        match read(&current)? {
            File::Session(token) if token == *new => {}
            File::Session(token) if !spent.contains(&token) => {
                let place = self.free_place()?;
                fs::rename(&current, &place)?;
                aside = Some(place);
                moved.push(token);
            }
            File::Damaged => {
                let place = (0..WAITING)
                    .map(|n| current.with_extension(format!("damaged{n}")))
                    .find(|place| !place.exists())
                    .ok_or(io::ErrorKind::StorageFull)?;
                fs::rename(&current, &place)?;
                aside = Some(place);
            }
            _ => {}
        }
        let stored = (|| {
            for own in own {
                if !self.held().tokens.contains(own) {
                    write(&self.free_place()?, own)?;
                    moved.push(own.clone());
                }
            }
            write(&current, new)
        })();
        if let Err(error) = stored {
            if let Some(place) = aside {
                let _ = fs::rename(place, &current);
            }
            return Err(error);
        }
        self.clear(self.waiting(), new);
        Ok(Replaced::Yes(moved))
    }

    /// The service said that this session has ended.
    pub fn forget(&mut self, token: &Token) -> io::Result<()> {
        let _lock = self.lock()?;
        self.clear(std::iter::once(self.current()).chain(self.waiting()), token);
        Ok(())
    }

    /// The service said that this session is not a guest's, so it needs no waiting place.
    pub fn release(&mut self, token: &Token) -> io::Result<()> {
        let _lock = self.lock()?;
        self.clear(self.waiting(), token);
        Ok(())
    }

    fn clear(&self, places: impl Iterator<Item = PathBuf>, token: &Token) {
        for place in places {
            if matches!(read(&place), Ok(File::Session(found)) if found == *token) {
                // One that stays is asked about again.
                let _ = fs::remove_file(place);
            }
        }
    }

    fn free_place(&self) -> io::Result<PathBuf> {
        self.waiting()
            .find(|place| matches!(read(place), Ok(File::None)))
            .ok_or(io::ErrorKind::StorageFull.into())
    }

    /// Held for a few file operations only, never during a request.
    fn lock(&self) -> io::Result<fs::File> {
        fs::create_dir_all(&self.directory)?;
        let file = fs::OpenOptions::new()
            .create(true)
            .truncate(false)
            .write(true)
            .open(self.current().with_extension("lock"))?;
        for _ in 0..LOCK_TRIES {
            match file.try_lock() {
                Ok(()) => return Ok(file),
                Err(fs::TryLockError::WouldBlock) => std::thread::sleep(LOCK_PAUSE),
                // A platform without file locks runs one copy of a game.
                Err(fs::TryLockError::Error(e)) if e.kind() == io::ErrorKind::Unsupported => {
                    return Ok(file);
                }
                Err(fs::TryLockError::Error(e)) => return Err(e),
            }
        }
        Err(io::ErrorKind::TimedOut.into())
    }
}

enum File {
    None,
    Session(Token),
    Damaged,
}

fn read(place: &Path) -> io::Result<File> {
    match fs::read(place) {
        Ok(bytes) => Ok(match serde_json::from_slice(&bytes) {
            Ok(Remembered::Session(token)) => File::Session(token),
            Ok(Remembered::Guest) => File::None,
            Err(_) => File::Damaged,
        }),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(File::None),
        Err(error) => Err(error),
    }
}

fn write(place: &Path, token: &Token) -> io::Result<()> {
    remembered::write(place, &Remembered::Session(token.clone()))
}
