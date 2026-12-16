//! Opt-in attribution of requested allocation bytes to the active engine scope.
//!
//! Install one `Scoped` wrapper as the application's global allocator. Counters
//! are process-wide and include allocations made through that wrapper. The
//! inner allocator receives expanded layouts, so its byte count also includes
//! the prefix reported separately as `overhead_bytes`.
//!
//! Each scope keeps its own high-water mark, and those fall on different
//! moments. Memory that never shrinks (wasm linear memory) follows the total's
//! high-water mark instead, so the counters also keep what every scope held
//! when the total last set one: `at_total_peak_bytes`.

use std::{
    alloc::{GlobalAlloc, Layout},
    future::{Future, poll_fn},
    marker::PhantomData,
    ops::Deref,
    pin::pin,
    ptr::null_mut,
    sync::{
        Mutex, OnceLock,
        atomic::{
            AtomicBool, AtomicUsize,
            Ordering::{Acquire, Relaxed, Release},
        },
    },
};

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq, serde::Serialize)]
#[repr(u8)]
#[serde(rename_all = "kebab-case")]
/// Subsystem charged for allocations made while its guard is active.
pub enum Scope {
    /// Content loading and asset storage.
    Assets,
    /// Streaming texture data into memory.
    TextureStream,
    /// Renderer resources and draw preparation.
    Render,
    /// Graphics backend allocations.
    Wgpu,
    /// Interface layout and drawing.
    Ui,
    /// Sound playback and mixing.
    Audio,
    /// Network transport and replication.
    Net,
    /// Animation evaluation and rig storage.
    Anim,
    /// Visual effect simulation and rendering.
    Vfx,
    /// Game callbacks and game-owned state.
    Game,
    #[default]
    /// Allocations outside a more specific scope.
    Other,
}

const SCOPES: [&str; Scope::Other as usize + 1] = [
    "assets",
    "texture-stream",
    "render",
    "wgpu",
    "ui",
    "audio",
    "net",
    "anim",
    "vfx",
    "game",
    "other",
];

/// Number of distinct game labels retained for the lifetime of the process.
pub const GAME_LABEL_LIMIT: usize = 16;
const BUCKETS: usize = SCOPES.len() + GAME_LABEL_LIMIT;
const _: () = assert!(BUCKETS <= u8::MAX as usize + 1);
static GAME_LABELS: Mutex<[Option<&'static str>; GAME_LABEL_LIMIT]> =
    Mutex::new([None; GAME_LABEL_LIMIT]);

fn game_bucket(name: &'static str) -> usize {
    let mut labels = GAME_LABELS.lock().unwrap();
    // Entries are filled in order and never removed. The allocator uses the
    // resulting byte tag directly without taking the registry lock.
    for (index, entry) in labels.iter_mut().enumerate() {
        if *entry == Some(name) || entry.is_none() {
            *entry = Some(name);
            return SCOPES.len() + index;
        }
    }
    Scope::Game as usize
}

#[cfg(all(target_arch = "wasm32", not(target_feature = "atomics")))]
static mut CURRENT: usize = Scope::Other as usize;

#[cfg(not(all(target_arch = "wasm32", not(target_feature = "atomics"))))]
thread_local! {
    static CURRENT: std::cell::Cell<usize> = const { std::cell::Cell::new(Scope::Other as usize) };
}

fn replace_scope(scope: usize) -> usize {
    #[cfg(all(target_arch = "wasm32", not(target_feature = "atomics")))]
    {
        // SAFETY: This browser configuration executes Rust on one thread.
        unsafe {
            let previous = CURRENT;
            CURRENT = scope;
            previous
        }
    }
    #[cfg(not(all(target_arch = "wasm32", not(target_feature = "atomics"))))]
    CURRENT
        .try_with(|current| current.replace(scope))
        .unwrap_or(Scope::Other as usize)
}

fn current_scope() -> usize {
    #[cfg(all(target_arch = "wasm32", not(target_feature = "atomics")))]
    // SAFETY: This browser configuration executes Rust on one thread.
    unsafe {
        CURRENT
    }
    #[cfg(not(all(target_arch = "wasm32", not(target_feature = "atomics"))))]
    CURRENT
        .try_with(std::cell::Cell::get)
        .unwrap_or(Scope::Other as usize)
}

/// Restores the previous tag on drop. Keep guards lexically nested on their
/// creating thread and use `scoped_future` for work that can suspend.
#[must_use]
pub struct Guard {
    previous: usize,
    _thread: PhantomData<*mut ()>,
}

impl Drop for Guard {
    fn drop(&mut self) {
        replace_scope(self.previous);
    }
}

/// Attribute this thread’s allocations to the given subsystem until the guard drops.
pub fn enter(scope: Scope) -> Guard {
    enter_bucket(scope as usize)
}

#[doc(hidden)]
/// Lazily registered allocation label used by named game scopes.
pub struct GameLabel {
    name: &'static str,
    bucket: OnceLock<usize>,
}

impl GameLabel {
    /// Prepare a static label for registration on first use.
    pub const fn new(name: &'static str) -> Self {
        Self {
            name,
            bucket: OnceLock::new(),
        }
    }

    /// Charge allocations to this label until the guard drops. New labels share the game scope once
    /// the label registry fills up.
    pub fn enter(&self) -> Guard {
        enter_bucket(*self.bucket.get_or_init(|| game_bucket(self.name)))
    }
}

fn enter_bucket(scope: usize) -> Guard {
    Guard {
        previous: replace_scope(scope),
        _thread: PhantomData,
    }
}

/// Captures the active tag so an engine API can restore it around caller code.
#[derive(Clone, Copy)]
pub struct ScopeContext(usize);

impl ScopeContext {
    /// Save the calling thread’s attribution for later use.
    pub fn capture() -> Self {
        Self(current_scope())
    }

    /// Restore captured attribution on this thread until the guard drops.
    pub fn enter(self) -> Guard {
        enter_bucket(self.0)
    }
}

/// Enters the scope for each poll and restores it before yielding.
pub async fn scoped_future<T>(scope: Scope, future: impl Future<Output = T>) -> T {
    let mut future = pin!(future);
    poll_fn(|cx| {
        let _guard = enter(scope);
        future.as_mut().poll(cx)
    })
    .await
}

struct Counter {
    live: AtomicUsize,
    peak: AtomicUsize,
}

impl Counter {
    const fn new() -> Self {
        Self {
            live: AtomicUsize::new(0),
            peak: AtomicUsize::new(0),
        }
    }

    /// Returns the live bytes after a growth, and zero otherwise.
    fn resize(&self, old: usize, new: usize) -> usize {
        if new > old {
            let growth = new - old;
            let live = self.live.fetch_add(growth, Relaxed) + growth;
            self.peak.fetch_max(live, Relaxed);
            live
        } else {
            self.live.fetch_sub(old - new, Relaxed);
            0
        }
    }

    fn bytes(&self) -> Bytes {
        let live = self.live.load(Relaxed);
        Bytes {
            live_bytes: live,
            peak_bytes: self.peak.load(Relaxed).max(live),
        }
    }
}

static COUNTERS: [Counter; BUCKETS] = [const { Counter::new() }; BUCKETS];
static TOTAL: Counter = Counter::new();
static OVERHEAD: AtomicUsize = AtomicUsize::new(0);

/// The composition at the total peak is copied again once the total has risen
/// this far past the last copy, so a load that climbs steadily copies once per
/// step instead of once per allocation. `snapshot` closes the remaining gap
/// when the heap is at its peak as it reads.
pub const TOTAL_PEAK_STEP: usize = 64 * 1024;
static AT_TOTAL_PEAK: [AtomicUsize; BUCKETS] = [const { AtomicUsize::new(0) }; BUCKETS];
/// Total live bytes when `AT_TOTAL_PEAK` was last copied.
static TOTAL_PEAK_RECORDED: AtomicUsize = AtomicUsize::new(0);
/// A growth that leaves the total above this copies the composition.
static TOTAL_PEAK_NEXT: AtomicUsize = AtomicUsize::new(0);
static TOTAL_PEAK_RECORDING: AtomicBool = AtomicBool::new(false);

/// Copies every scope's live bytes. Runs inside the allocator, so it must not
/// allocate or block: a thread that finds another one copying skips its turn.
#[cold]
#[inline(never)]
fn record_total_peak(live: usize, next: usize) {
    if TOTAL_PEAK_RECORDING.swap(true, Acquire) {
        return;
    }
    if live > TOTAL_PEAK_RECORDED.load(Relaxed) {
        for (at_peak, counter) in AT_TOTAL_PEAK.iter().zip(&COUNTERS) {
            at_peak.store(counter.live.load(Relaxed), Relaxed);
        }
        TOTAL_PEAK_RECORDED.store(live, Relaxed);
        TOTAL_PEAK_NEXT.store(next, Relaxed);
    }
    TOTAL_PEAK_RECORDING.store(false, Release);
}

#[derive(Clone, Copy, Debug, serde::Serialize)]
/// Requested heap usage for a scope or the whole tracked allocator.
pub struct Bytes {
    /// Bytes still outstanding at sampling time.
    pub live_bytes: usize,
    /// Largest observed number of simultaneously live bytes.
    pub peak_bytes: usize,
}

#[derive(Clone, Copy, Debug, serde::Serialize)]
/// Heap measurements attributed to a single named scope.
pub struct ScopeBytes {
    /// Report label for the subsystem or game allocation group.
    pub scope: &'static str,
    #[serde(flatten)]
    /// Current and peak usage for this scope alone.
    pub bytes: Bytes,
    /// Live bytes of this scope when the total heap last set a high-water
    /// mark. Compare with `Snapshot::at_total_peak_bytes`.
    pub at_total_peak_bytes: usize,
}

/// Built-in scopes followed by the game labels registered so far.
#[derive(Clone, Copy, Debug)]
pub struct ScopeEntries {
    entries: [ScopeBytes; BUCKETS],
    len: usize,
}

impl Deref for ScopeEntries {
    type Target = [ScopeBytes];

    fn deref(&self) -> &Self::Target {
        &self.entries[..self.len]
    }
}

impl serde::Serialize for ScopeEntries {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serde::Serialize::serialize(self.deref(), serializer)
    }
}

#[derive(Clone, Copy, Debug, serde::Serialize)]
/// Sample of allocator totals and their breakdown by owner.
pub struct Snapshot {
    /// Live and peak requested bytes across all scopes.
    pub total: Bytes,
    /// Per-owner counters whose individual peaks may occur at different times.
    pub scopes: ScopeEntries,
    /// Live extra bytes used for allocation tracking.
    pub overhead_bytes: usize,
    /// Total live bytes at the moment the per-scope `at_total_peak_bytes` were
    /// copied: at most `TOTAL_PEAK_STEP` below `total.peak_bytes`.
    pub at_total_peak_bytes: usize,
}

impl Snapshot {
    /// Returns the fallback bucket under a descriptive name. The serialized
    /// row retains its original key, `other`, and is counted only once.
    pub fn unscoped(&self) -> ScopeBytes {
        ScopeBytes {
            scope: "unscoped",
            ..self.scopes[Scope::Other as usize]
        }
    }
}

/// Reads the counters without allocating. With concurrent native allocation,
/// the counters can reflect different instants. The browser snapshot is exact.
pub fn snapshot() -> Snapshot {
    // A heap that is at its peak right now reports this exact moment.
    let live = TOTAL.live.load(Relaxed);
    if live > TOTAL_PEAK_RECORDED.load(Relaxed) {
        record_total_peak(live, live.saturating_add(TOTAL_PEAK_STEP));
    }
    let labels = *GAME_LABELS.lock().unwrap();
    let mut entries = [ScopeBytes {
        scope: "",
        bytes: Bytes {
            live_bytes: 0,
            peak_bytes: 0,
        },
        at_total_peak_bytes: 0,
    }; BUCKETS];
    let names = SCOPES.into_iter().chain(labels.into_iter().flatten());
    let mut len = 0;
    for (index, scope) in names.enumerate() {
        entries[index] = ScopeBytes {
            scope,
            bytes: COUNTERS[index].bytes(),
            at_total_peak_bytes: AT_TOTAL_PEAK[index].load(Relaxed),
        };
        len += 1;
    }
    Snapshot {
        total: TOTAL.bytes(),
        scopes: ScopeEntries { entries, len },
        overhead_bytes: OVERHEAD.load(Relaxed),
        at_total_peak_bytes: TOTAL_PEAK_RECORDED.load(Relaxed),
    }
}

/// The returned display value keeps the counts from this call. Equal byte counts
/// sort by scope name. Install [Scoped] to record allocations. With no recorded
/// allocations the report contains only the two zero totals.
/// Captures live requested bytes for logging, largest nonempty scope first.
/// The final two lines always show unscoped bytes and the overall total.
/// Like [`snapshot`], this excludes allocator prefixes and can observe
/// concurrent native allocations at different instants.
///
/// ```
/// use amper_client_core::heap;
/// use std::alloc::System;
///
/// #[global_allocator]
/// static ALLOCATOR: heap::Scoped<System> = heap::Scoped::new(System);
///
/// fn main() {
///     println!("{}", heap::report());
/// }
/// ```
pub fn report() -> impl std::fmt::Display {
    let mut stats = snapshot();
    let rows = &mut stats.scopes.entries[..stats.scopes.len];
    rows.sort_unstable_by_key(|row| (std::cmp::Reverse(row.bytes.live_bytes), row.scope));
    Report(stats)
}

struct Report(Snapshot);

impl std::fmt::Display for Report {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let mut unscoped = 0;
        for row in self.0.scopes.iter() {
            if row.scope == SCOPES[Scope::Other as usize] {
                unscoped = row.bytes.live_bytes;
            } else if row.bytes.live_bytes != 0 {
                writeln!(f, "{}: {}", row.scope, row.bytes.live_bytes)?;
            }
        }
        writeln!(f, "unscoped: {unscoped}")?;
        write!(f, "total: {}", self.0.total.live_bytes)
    }
}

/// Adds an aligned prefix containing the allocating scope. A prefix avoids a
/// lookup table, allocator recursion, and a limit on the number of tracked
/// pointers. Its size is the requested alignment, including for over-aligned
/// allocations. Successful reallocations keep their original scope and
/// charge only the change in payload size. Failed ones leave accounting intact.
pub struct Scoped<A>(A);

static ALLOCATIONS: AtomicUsize = AtomicUsize::new(0);

/// Successful fresh allocations through Scoped, excluding reallocations.
pub fn allocations() -> usize {
    ALLOCATIONS.load(Relaxed)
}

impl<A: GlobalAlloc> Scoped<A> {
    /// Wrap an allocator to attribute requested bytes to active scopes.
    pub const fn new(inner: A) -> Self {
        Self(inner)
    }

    /// Access the underlying allocator without the accounting wrapper.
    pub fn inner(&self) -> &A {
        &self.0
    }
}

fn backing_layout(size: usize, align: usize) -> Option<Layout> {
    Layout::from_size_align(size.checked_add(align)?, align).ok()
}

fn resize(scope: usize, old: usize, new: usize) {
    COUNTERS[scope].resize(old, new);
    let live = TOTAL.resize(old, new);
    // The scope's counter already holds this growth. Frees and shrinks stop
    // at the first test.
    if new > old && live > TOTAL_PEAK_NEXT.load(Relaxed) {
        record_total_peak(live, live.saturating_add(TOTAL_PEAK_STEP));
    }
}

impl<A: GlobalAlloc> Scoped<A> {
    unsafe fn allocate(&self, layout: Layout, zeroed: bool) -> *mut u8 {
        let align = layout.align();
        let Some(backing) = backing_layout(layout.size(), align) else {
            return null_mut();
        };
        // SAFETY: The expanded layout is valid and nonzero.
        let base = unsafe {
            if zeroed {
                self.0.alloc_zeroed(backing)
            } else {
                self.0.alloc(backing)
            }
        };
        if base.is_null() {
            return base;
        }
        let scope = current_scope();
        // SAFETY: The prefix has at least one byte and is wholly before the payload.
        unsafe { base.write(scope as u8) };
        OVERHEAD.fetch_add(align, Relaxed);
        ALLOCATIONS.fetch_add(1, Relaxed);
        resize(scope, 0, layout.size());
        // SAFETY: The allocation includes the prefix and the complete payload.
        unsafe { base.add(align) }
    }
}

// SAFETY: The same alignment-sized prefix is used in all operations, and
// translating the payload pointer back yields the pointer and layout of A.
unsafe impl<A: GlobalAlloc> GlobalAlloc for Scoped<A> {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        // SAFETY: GlobalAlloc's caller supplies a valid layout.
        unsafe { self.allocate(layout, false) }
    }

    unsafe fn alloc_zeroed(&self, layout: Layout) -> *mut u8 {
        // SAFETY: GlobalAlloc's caller supplies a valid layout.
        unsafe { self.allocate(layout, true) }
    }

    unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
        let align = layout.align();
        let backing = backing_layout(layout.size(), align).unwrap();
        // SAFETY: The caller supplies a live payload allocated by this wrapper.
        let base = unsafe { ptr.sub(align) };
        let scope = unsafe { base.read() } as usize;
        resize(scope, layout.size(), 0);
        OVERHEAD.fetch_sub(align, Relaxed);
        // SAFETY: This is the original pointer and backing layout.
        unsafe { self.0.dealloc(base, backing) };
    }

    unsafe fn realloc(&self, ptr: *mut u8, layout: Layout, new_size: usize) -> *mut u8 {
        let align = layout.align();
        let Some(new_backing) = backing_layout(new_size, align) else {
            return null_mut();
        };
        let backing = backing_layout(layout.size(), align).unwrap();
        // SAFETY: The caller supplies a live payload with its current layout.
        let base = unsafe { ptr.sub(align) };
        let scope = unsafe { base.read() } as usize;
        // SAFETY: Both backing layouts are valid with equal alignment. The
        // inner allocator preserves the prefix and the surviving payload.
        let base = unsafe { self.0.realloc(base, backing, new_backing.size()) };
        if base.is_null() {
            return base;
        }
        resize(scope, layout.size(), new_size);
        // SAFETY: The resized allocation includes the same prefix.
        unsafe { base.add(align) }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::alloc::System;

    /// The counters are process-wide: tests that allocate take turns and start from zero.
    fn fresh_counters() -> std::sync::MutexGuard<'static, ()> {
        static TURN: Mutex<()> = Mutex::new(());
        let turn = TURN.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
        assert_eq!(TOTAL.live.load(Relaxed), 0);
        for (counter, at_peak) in COUNTERS.iter().zip(&AT_TOTAL_PEAK) {
            assert_eq!(counter.live.load(Relaxed), 0);
            counter.peak.store(0, Relaxed);
            at_peak.store(0, Relaxed);
        }
        TOTAL.peak.store(0, Relaxed);
        TOTAL_PEAK_RECORDED.store(0, Relaxed);
        TOTAL_PEAK_NEXT.store(0, Relaxed);
        turn
    }

    #[test]
    fn report_freezes_sorted_live_rows_without_changing_snapshot_keys() {
        let _turn = fresh_counters();
        assert_eq!(report().to_string(), "unscoped: 0\ntotal: 0");
        let charges = [
            (Scope::Ui as usize, 12),
            (Scope::Assets as usize, 12),
            (game_bucket("game/world"), 40),
            (Scope::Other as usize, 51),
        ];
        for (scope, size) in charges {
            resize(scope, 0, size);
        }
        let captured = report();
        let raw = snapshot();
        for (scope, size) in charges {
            resize(scope, size, 0);
        }
        assert_eq!(raw.scopes[Scope::Other as usize].scope, "other");
        assert_eq!(raw.scopes[Scope::Other as usize].bytes.live_bytes, 51);
        assert_eq!(
            captured.to_string(),
            "game/world: 40\nassets: 12\nui: 12\nunscoped: 51\ntotal: 115"
        );
    }

    #[test]
    fn total_peak_keeps_what_each_scope_held_then() {
        const KIB: usize = 1024;
        let _turn = fresh_counters();
        let allocator = Scoped::new(System);
        let layout = |size| Layout::from_size_align(size, 8).unwrap();
        let alloc = |scope, size| {
            let _scope = enter(scope);
            // SAFETY: The layout is nonzero and the result is checked.
            let ptr = unsafe { allocator.alloc(layout(size)) };
            assert!(!ptr.is_null());
            ptr
        };
        let at_peak = |scope: Scope| snapshot().scopes[scope as usize].at_total_peak_bytes;

        // A load transient in assets beside retained game state: the total peaks at 400 KiB.
        let staging = alloc(Scope::Assets, 300 * KIB);
        let world = alloc(Scope::Game, 100 * KIB);
        // SAFETY: Each pointer is live and freed or resized with its current layout.
        unsafe { allocator.dealloc(staging, layout(300 * KIB)) };
        let atlas = alloc(Scope::Ui, 200 * KIB);

        // Ui peaks later, below the total peak, and is absent from it. Assets is gone but was most of it.
        let stats = snapshot();
        assert_eq!(stats.total.live_bytes, 300 * KIB);
        assert_eq!(stats.total.peak_bytes, 400 * KIB);
        assert_eq!(stats.at_total_peak_bytes, 400 * KIB);
        assert_eq!(stats.scopes[Scope::Ui as usize].bytes.peak_bytes, 200 * KIB);
        assert_eq!(
            [Scope::Assets, Scope::Game, Scope::Ui].map(at_peak),
            [300 * KIB, 100 * KIB, 0]
        );

        // A new peak less than one step above the last copy is left to the reader, which sees it exactly.
        let buffer = alloc(Scope::Wgpu, 110 * KIB);
        const { assert!(110 * KIB - 100 * KIB < TOTAL_PEAK_STEP) };
        assert_eq!(TOTAL_PEAK_RECORDED.load(Relaxed), 400 * KIB);
        assert_eq!(
            [Scope::Assets, Scope::Game, Scope::Ui, Scope::Wgpu].map(at_peak),
            [0, 100 * KIB, 200 * KIB, 110 * KIB]
        );

        // Growing an allocation in place sets a peak too, charged to the scope that owns it.
        // SAFETY: As above.
        let world = unsafe { allocator.realloc(world, layout(100 * KIB), 400 * KIB) };
        assert!(!world.is_null());
        assert_eq!(TOTAL_PEAK_RECORDED.load(Relaxed), 710 * KIB);
        // SAFETY: As above.
        unsafe {
            allocator.dealloc(world, layout(400 * KIB));
            allocator.dealloc(atlas, layout(200 * KIB));
            allocator.dealloc(buffer, layout(110 * KIB));
        }

        let stats = snapshot();
        assert_eq!(stats.total.live_bytes, 0);
        assert_eq!(stats.total.peak_bytes, 710 * KIB);
        assert_eq!(
            stats
                .scopes
                .iter()
                .map(|row| row.at_total_peak_bytes)
                .sum::<usize>(),
            stats.at_total_peak_bytes
        );
        let json = serde_json::to_value(stats).unwrap();
        assert_eq!(json["at_total_peak_bytes"], 710 * KIB);
        assert_eq!(json["scopes"][Scope::Game as usize]["scope"], "game");
        assert_eq!(
            json["scopes"][Scope::Game as usize]["at_total_peak_bytes"],
            400 * KIB
        );
    }

    #[test]
    fn pending_future_restores_its_callers_scope() {
        use std::task::{Context, Poll, Waker};

        let _game = enter(Scope::Game);
        let mut first_poll = true;
        let mut work = pin!(scoped_future(
            Scope::Assets,
            poll_fn(|_| {
                assert_eq!(current_scope(), Scope::Assets as usize);
                if std::mem::take(&mut first_poll) {
                    Poll::Pending
                } else {
                    Poll::Ready(())
                }
            }),
        ));
        let mut cx = Context::from_waker(Waker::noop());
        assert_eq!(work.as_mut().poll(&mut cx), Poll::Pending);
        assert_eq!(current_scope(), Scope::Game as usize);
        assert_eq!(work.as_mut().poll(&mut cx), Poll::Ready(()));
        assert_eq!(current_scope(), Scope::Game as usize);
    }

    #[test]
    fn nested_allocations_keep_their_owner_through_realloc_and_free() {
        let _turn = fresh_counters();
        let allocator = Scoped::new(System);
        let layout = |size| Layout::from_size_align(size, 64).unwrap();
        let live = |scope: Scope| snapshot().scopes[scope as usize].bytes.live_bytes;

        // SAFETY: Every allocation is checked before use, then resized or
        // freed with its current layout.
        unsafe {
            let (first, second) = {
                let _assets = enter(Scope::Assets);
                let first = {
                    let _ui = enter(Scope::Ui);
                    allocator.alloc_zeroed(layout(65))
                };
                (first, allocator.alloc(layout(23)))
            };
            assert!(!first.is_null() && !second.is_null());
            assert_eq!((first as usize % 64, second as usize % 64), (0, 0));
            assert!((0..65).all(|i| first.add(i).read() == 0));
            assert_eq!((live(Scope::Ui), live(Scope::Assets)), (65, 23));

            first.add(16).write(42);
            let _game = enter(Scope::Game);
            // The payload size is valid on its own, but the prefix would overflow the layout.
            let max_size = isize::MAX as usize & !63;
            assert!(allocator.realloc(first, layout(65), max_size).is_null());
            assert_eq!(snapshot().total.live_bytes, 88);

            let first = allocator.realloc(first, layout(65), 135);
            assert!(!first.is_null());
            assert_eq!(first as usize % 64, 0);
            assert_eq!(first.add(16).read(), 42);
            assert_eq!((live(Scope::Ui), live(Scope::Game)), (135, 0));
            let first = allocator.realloc(first, layout(135), 19);
            assert!(!first.is_null());
            assert_eq!(first.add(16).read(), 42);
            assert_eq!(snapshot().total.live_bytes, 42);
            assert_eq!(snapshot().overhead_bytes, 128);

            allocator.dealloc(first, layout(19));
            allocator.dealloc(second, layout(23));
            let stats = snapshot();
            assert_eq!(stats.total.live_bytes, 0);
            assert_eq!(stats.total.peak_bytes, 158);
            assert_eq!(stats.scopes[Scope::Ui as usize].bytes.peak_bytes, 135);
            assert_eq!(stats.overhead_bytes, 0);
            assert_eq!((live(Scope::Ui), live(Scope::Assets)), (0, 0));

            let world = crate::heap_scope!(Game("world"), allocator.alloc(layout(31)));
            let defs = crate::heap_scope!(Game("defs"), allocator.alloc(layout(47)));
            let world_again = crate::heap_scope!(Game("world"), allocator.alloc(layout(11)));
            assert!(!world.is_null() && !defs.is_null() && !world_again.is_null());
            let stats = snapshot();
            let json = serde_json::to_value(stats).unwrap();
            let scope_live = |name: &str| {
                json["scopes"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .find(|row| row["scope"] == name)
                    .unwrap()["live_bytes"]
                    .as_u64()
                    .unwrap()
            };
            assert_eq!(scope_live("game/world"), 42);
            assert_eq!(scope_live("game/defs"), 47);
            assert_eq!(scope_live("game"), 0);
            assert_eq!(stats.total.live_bytes, 89);
            assert_eq!(
                stats
                    .scopes
                    .iter()
                    .map(|row| row.bytes.live_bytes)
                    .sum::<usize>(),
                stats.total.live_bytes
            );

            allocator.dealloc(world, layout(31));
            allocator.dealloc(defs, layout(47));
            allocator.dealloc(world_again, layout(11));
            assert_eq!(snapshot().total.live_bytes, 0);
        }
        assert_eq!(current_scope(), Scope::Other as usize);
    }
}
