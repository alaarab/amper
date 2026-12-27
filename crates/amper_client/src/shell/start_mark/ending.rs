//! Takes the mark back when the system ends the process without the event loop hearing of it.
#![allow(unsafe_code)]

#[cfg(target_os = "windows")]
pub(in crate::shell) use system::watch_window;
pub(super) use system::{USES_NUMBER, forget, watch};

/// A signal such as the one a session or a launcher sends, or Ctrl+C, and `std::process::exit`.
#[cfg(all(unix, not(any(target_os = "android", target_os = "ios"))))]
mod system {
    use std::{
        fs::File,
        os::fd::AsRawFd,
        sync::{
            Once,
            atomic::{AtomicI32, AtomicI64, Ordering},
        },
    };

    /// A handler can run at any moment, so the file behind the number must never be another one.
    pub(in super::super) const USES_NUMBER: bool = true;
    static NUMBER: AtomicI32 = AtomicI32::new(-1);
    static KEPT: AtomicI64 = AtomicI64::new(0);
    /// A child made by `fork` inherits all of this, but not the start.
    static OWNER: AtomicI32 = AtomicI32::new(0);

    pub(in super::super) fn watch(file: &File, kept: u64) {
        KEPT.store(kept as i64, Ordering::Release);
        OWNER.store(std::process::id() as i32, Ordering::Release);
        NUMBER.store(file.as_raw_fd(), Ordering::Release);
        static INSTALL: Once = Once::new();
        INSTALL.call_once(|| {
            // SAFETY: `exited` and `signalled` call only functions that are allowed there, and the
            // structures are plain data that the calls fill in.
            unsafe {
                libc::atexit(exited);
                for signal in [libc::SIGTERM, libc::SIGINT, libc::SIGHUP] {
                    let mut current: libc::sigaction = std::mem::zeroed();
                    // A game or a launcher that handles or ignores the signal keeps its way.
                    if libc::sigaction(signal, std::ptr::null(), &mut current) != 0
                        || current.sa_sigaction != libc::SIG_DFL
                    {
                        continue;
                    }
                    let mut action: libc::sigaction = std::mem::zeroed();
                    action.sa_sigaction = signalled as extern "C" fn(libc::c_int) as usize;
                    // Back to the default before the handler runs, which then ends the process.
                    action.sa_flags = libc::SA_RESETHAND | libc::SA_RESTART;
                    libc::sigemptyset(&mut action.sa_mask);
                    libc::sigaction(signal, &action, std::ptr::null_mut());
                }
            }
        });
    }

    pub(in super::super) fn forget() {
        NUMBER.store(-1, Ordering::Release);
    }

    extern "C" fn exited() {
        let number = NUMBER.load(Ordering::Acquire);
        // SAFETY: both calls are allowed in a signal handler, and in this process the file behind
        // a number stored here is never closed.
        unsafe {
            if number >= 0 && libc::getpid() == OWNER.load(Ordering::Acquire) {
                libc::ftruncate(number, KEPT.load(Ordering::Acquire) as libc::off_t);
            }
        }
    }

    extern "C" fn signalled(signal: libc::c_int) {
        // SAFETY: all calls are allowed in a signal handler.
        unsafe {
            let mut current: libc::sigaction = std::mem::zeroed();
            // A handler installed later may call this one and go on. Then the process stays, and
            // so does the mark.
            if libc::sigaction(signal, std::ptr::null(), &mut current) == 0
                && current.sa_sigaction == libc::SIG_DFL
            {
                exited();
                libc::raise(signal);
            }
        }
    }
}

/// Windows tells a window that the session ends, and then ends the process.
#[cfg(target_os = "windows")]
mod system {
    use std::{fs::File, sync::Mutex};
    use windows_sys::Win32::{
        Foundation::{HWND, LPARAM, LRESULT, WPARAM},
        UI::{
            Shell::{DefSubclassProc, SetWindowSubclass},
            WindowsAndMessaging::WM_ENDSESSION,
        },
    };

    pub(in super::super) const USES_NUMBER: bool = false;
    static MARK: Mutex<Option<(File, u64)>> = Mutex::new(None);

    pub(in super::super) fn watch(file: &File, kept: u64) {
        if let Ok(mut mark) = MARK.lock() {
            *mark = file.try_clone().ok().map(|file| (file, kept));
        }
    }

    pub(in super::super) fn forget() {
        if let Ok(mut mark) = MARK.lock() {
            *mark = None;
        }
    }

    pub(in crate::shell) fn watch_window(window: &winit::window::Window) {
        use winit::raw_window_handle::{HasWindowHandle, RawWindowHandle};
        let Ok(handle) = window.window_handle() else {
            return;
        };
        if let RawWindowHandle::Win32(handle) = handle.as_raw() {
            // SAFETY: this thread made the window, and `message` lives as long as the program.
            unsafe {
                SetWindowSubclass(handle.hwnd.get() as HWND, Some(message), 1, 0);
            }
        }
    }

    unsafe extern "system" fn message(
        window: HWND,
        message: u32,
        wparam: WPARAM,
        lparam: LPARAM,
        _: usize,
        _: usize,
    ) -> LRESULT {
        if message == WM_ENDSESSION
            && wparam != 0
            && let Ok(mark) = MARK.lock()
            && let Some((file, kept)) = &*mark
        {
            let _ = file.set_len(*kept);
        }
        // SAFETY: these are the arguments the window system called with.
        unsafe { DefSubclassProc(window, message, wparam, lparam) }
    }
}

/// Phones send an app to the background first.
#[cfg(not(any(
    target_os = "windows",
    all(unix, not(any(target_os = "android", target_os = "ios")))
)))]
mod system {
    pub(in super::super) const USES_NUMBER: bool = false;
    pub(in super::super) fn watch(_: &std::fs::File, _: u64) {}
    pub(in super::super) fn forget() {}
}
