//! Rooms that fail alone. A panic in one room closes that room, and every other room, the lobby
//! and the server keep running.
//!
//! [`Rooms`] holds a game's rooms and who is in them. Every call into a room goes through
//! [`Rooms::run`] or [`Rooms::run_all`]. If it panics, the room is dropped, its players are free
//! to join another, the full error is on the log, and [`Rooms::take_failed`] names the
//! connections to tell. A game with [`ServerLoop`](super::ServerLoop) gets the same from
//! [`ServerLoop::isolate`](super::ServerLoop::isolate).
//!
//! State that rooms share stays whole, because a room cannot reach it halfway: the closures must
//! be [`UnwindSafe`], so one that borrows the lobby mutably does not compile. Return what should
//! change and apply it after the call. State behind a lock goes through [`edit`] and [`read`].
//!
//! This needs `panic = "unwind"`, Rust's default. It cannot contain a room that never returns, a
//! stack overflow, or running out of memory: those still end the process.

use crate::transport::{ConnId, ServerTransport, close_code};
use std::{
    any::Any,
    backtrace::Backtrace,
    cell::{Cell, RefCell},
    collections::BTreeMap,
    fmt,
    io::Write,
    panic::{AssertUnwindSafe, RefUnwindSafe, UnwindSafe, catch_unwind},
    sync::{Mutex, MutexGuard, Once},
};

/// Plain words for the players of a room that failed. They fit every transport's close reason.
pub const ROOM_FAILED: &str = "This match had a problem and was closed. Please start a new one.";

/// A panic that [`contain`] stopped. Displays everything known about it.
#[derive(Debug)]
pub struct Failure {
    /// What the panic said.
    pub message: String,
    /// File, line and column of the panic.
    pub place: Option<String>,
    /// The calls that led to the panic, when they were captured.
    pub backtrace: Option<String>,
}

impl fmt::Display for Failure {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "panic: {}", self.message)?;
        if let Some(place) = &self.place {
            write!(f, "\nat {place}")?;
        }
        if let Some(backtrace) = &self.backtrace {
            write!(f, "\n{backtrace}")?;
        }
        Ok(())
    }
}

impl std::error::Error for Failure {}

thread_local! {
    /// How many [`contain`] calls this thread is inside.
    static DEPTH: Cell<usize> = const { Cell::new(0) };
    /// Where the latest panic inside one came from.
    static SEEN: RefCell<Option<(Option<String>, String)>> = const { RefCell::new(None) };
}

/// Only a panic hook sees where a panic started. The hook that was there still runs, so crash
/// reports are written as before.
fn watch() {
    static WATCH: Once = Once::new();
    // The hook cannot be changed while this thread unwinds; that failure then has no backtrace.
    if std::thread::panicking() {
        return;
    }
    WATCH.call_once(|| {
        let previous = std::panic::take_hook();
        std::panic::set_hook(Box::new(move |info| {
            if DEPTH.try_with(Cell::get).unwrap_or(0) > 0 {
                let seen = (
                    info.location().map(ToString::to_string),
                    Backtrace::force_capture().to_string(),
                );
                let _ = SEEN.try_with(|last| last.replace(Some(seen)));
            }
            previous(info);
        }));
    });
}

fn message(payload: &(dyn Any + Send)) -> String {
    payload
        .downcast_ref::<String>()
        .cloned()
        .or_else(|| payload.downcast_ref::<&str>().map(ToString::to_string))
        .unwrap_or_else(|| "the panic carried no text".into())
}

/// Runs `work` and gives back its panic as an error. The compiler refuses a closure that could
/// leave state outside it half changed.
///
/// # Errors
/// Returns the panic of `work`.
pub fn contain<T>(work: impl FnOnce() -> T + UnwindSafe) -> Result<T, Failure> {
    watch();
    // This call may run in a destructor while an outer panic unwinds; keep what that one saw.
    let outer = SEEN.take();
    DEPTH.set(DEPTH.get() + 1);
    let result = catch_unwind(work);
    DEPTH.set(DEPTH.get() - 1);
    let seen = SEEN.replace(outer);
    result.map_err(|payload| {
        let (place, backtrace) = seen.unzip();
        let message = message(payload.as_ref());
        // A payload may panic in its own destructor.
        if let Err(second) = catch_unwind(AssertUnwindSafe(|| drop(payload))) {
            std::mem::forget(second);
        }
        Failure {
            message,
            place: place.flatten(),
            backtrace,
        }
    })
}

/// Writes one entry to the log. Unlike `eprintln!` it cannot panic when stderr is gone.
pub fn log(entry: fmt::Arguments<'_>) {
    let _ = writeln!(std::io::stderr(), "{entry}");
}

/// Locks shared state even after a panic elsewhere left the lock poisoned. Only for work that
/// keeps the state whole at every step, such as a frequent refresh of one entry; [`edit`] is
/// the safe default.
pub fn lock<S>(state: &Mutex<S>) -> MutexGuard<'_, S> {
    state.lock().unwrap_or_else(|poisoned| {
        state.clear_poison();
        poisoned.into_inner()
    })
}

/// Changes shared state as a whole or not at all: `change` works on a copy, which takes the
/// place of the original when it returns. A panic leaves the state as it was and the lock usable.
///
/// # Errors
/// Returns the panic of `change`.
pub fn edit<S: Clone, T>(
    state: &Mutex<S>,
    change: impl FnOnce(&mut S) -> T + UnwindSafe,
) -> Result<T, Failure> {
    let mut state = lock(state);
    let mut next = state.clone();
    let next_mut = AssertUnwindSafe(&mut next);
    let result = contain(move || {
        let next = next_mut;
        change(next.0)
    })?;
    *state = next;
    Ok(result)
}

/// Reads shared state. A panic leaves the lock usable.
///
/// # Errors
/// Returns the panic of `look`.
pub fn read<S, T>(state: &Mutex<S>, look: impl FnOnce(&S) -> T + UnwindSafe) -> Result<T, Failure> {
    let state = lock(state);
    let state = AssertUnwindSafe(&*state);
    contain(move || {
        let state = state;
        look(state.0)
    })
}

/// A room that a panic closed.
#[derive(Debug)]
pub struct Failed<K> {
    /// The code of the closed room.
    pub room: K,
    /// Everyone who was in it. They are in no room now.
    pub connections: Vec<ConnId>,
    /// The panic that closed it.
    pub failure: Failure,
}

impl<K> Failed<K> {
    /// Closes the room's connections with [`close_code::ROOM_FAILED`]. Send a message of your own
    /// first if your client shows one; a client can also tell from
    /// [`Close::is_room_failed`](crate::transport::Close::is_room_failed).
    pub fn close(&self, transport: &mut impl ServerTransport) {
        for &conn in &self.connections {
            transport.close(conn, close_code::ROOM_FAILED, ROOM_FAILED);
        }
    }
}

/// Writes a room's failure to the log and drops what is left of the room.
pub(super) fn fail<K: fmt::Display, T>(
    room: K,
    remains: T,
    connections: Vec<ConnId>,
    failure: Failure,
) -> Failed<K> {
    log(format_args!(
        "event=room_failed room={room} connections={} {failure}",
        connections.len()
    ));
    // What the panic left behind can panic again when it is dropped.
    if let Err(second) = contain(AssertUnwindSafe(|| drop(remains))) {
        log(format_args!("event=room_failed_again room={room} {second}"));
    }
    Failed {
        room,
        connections,
        failure,
    }
}

/// A server's rooms by code, and the room each connection is in.
#[derive(Debug)]
pub struct Rooms<K, T> {
    rooms: BTreeMap<K, T>,
    members: BTreeMap<ConnId, K>,
    failed: Vec<Failed<K>>,
}

impl<K, T> Default for Rooms<K, T> {
    fn default() -> Self {
        Self {
            rooms: BTreeMap::new(),
            members: BTreeMap::new(),
            failed: Vec::new(),
        }
    }
}

impl<K: Ord + Clone + fmt::Display, T> Rooms<K, T> {
    /// How many rooms are open.
    pub fn len(&self) -> usize {
        self.rooms.len()
    }

    /// Whether no room is open.
    pub fn is_empty(&self) -> bool {
        self.rooms.is_empty()
    }

    /// Every room by code, for reading plain values without protection, as with [`Self::get`].
    pub fn iter(&self) -> impl Iterator<Item = (&K, &T)> {
        self.rooms.iter()
    }

    /// The codes of the open rooms, in order.
    pub fn keys(&self) -> impl Iterator<Item = &K> {
        self.rooms.keys()
    }

    /// Opens a room.
    ///
    /// # Errors
    /// Gives the room back when the code is taken.
    pub fn insert(&mut self, code: K, room: T) -> Result<(), T> {
        if self.rooms.contains_key(&code) {
            return Err(room);
        }
        self.rooms.insert(code, room);
        Ok(())
    }

    /// Closes a room in order. Its connections stay open and are in no room.
    pub fn remove(&mut self, code: &K) -> Option<T> {
        self.members.retain(|_, room| room != code);
        self.rooms.remove(code)
    }

    /// Puts a connection in a room. False when the room is gone or the connection is in one.
    pub fn enter(&mut self, conn: ConnId, code: &K) -> bool {
        if self.members.contains_key(&conn) || !self.rooms.contains_key(code) {
            return false;
        }
        self.members.insert(conn, code.clone());
        true
    }

    /// Takes a connection out of its room, which hears nothing of it.
    pub fn leave(&mut self, conn: ConnId) -> Option<K> {
        self.members.remove(&conn)
    }

    /// The room a connection is in.
    pub fn room_of(&self, conn: ConnId) -> Option<&K> {
        self.members.get(&conn)
    }

    /// The connections that are in the room `code`.
    pub fn connections(&self, code: &K) -> impl Iterator<Item = ConnId> {
        self.members
            .iter()
            .filter(move |(_, room)| *room == code)
            .map(|(&conn, _)| conn)
    }

    /// Looks at a room without protection. Call only what cannot panic; use [`Self::run`] for
    /// everything else.
    pub fn get(&self, code: &K) -> Option<&T> {
        self.rooms.get(code)
    }

    /// Calls into one room. `None` when there is no such room, or when the call panicked: then
    /// the room is gone and waits in [`Self::take_failed`].
    pub fn run<R>(&mut self, code: &K, work: impl FnOnce(&mut T) -> R + UnwindSafe) -> Option<R> {
        let room = AssertUnwindSafe(self.rooms.get_mut(code)?);
        let result = contain(move || {
            let room = room;
            work(room.0)
        });
        match result {
            Ok(result) => Some(result),
            Err(failure) => {
                let remains = self.rooms.remove(code);
                let connections = self.connections(code).collect();
                self.members.retain(|_, room| room != code);
                self.failed
                    .push(fail(code.clone(), remains, connections, failure));
                None
            }
        }
    }

    /// Calls into every room in turn, each on its own. `done` hears the result of each that
    /// returned; it runs outside the room and may change shared state.
    pub fn run_all<R>(
        &mut self,
        work: impl Fn(&K, &mut T) -> R + RefUnwindSafe,
        mut done: impl FnMut(&K, R),
    ) {
        let codes: Vec<K> = self.rooms.keys().cloned().collect();
        for code in &codes {
            let (key, work) = (AssertUnwindSafe(code), &work);
            let result = self.run(code, move |room| {
                let key = key;
                work(key.0, room)
            });
            if let Some(result) = result {
                done(code, result);
            }
        }
    }

    /// The rooms that failed since the last call. Tell their players, for example with
    /// [`Failed::close`]; until then their connections stay open and in no room.
    #[must_use = "the players of a failed room still wait to be told"]
    pub fn take_failed(&mut self) -> Vec<Failed<K>> {
        std::mem::take(&mut self.failed)
    }
}

#[cfg(test)]
mod tests;
