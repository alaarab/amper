//! Keep executable-relative offsets so a stripped panic can be walked offline.
use std::fmt::Write;

#[cfg(unix)]
fn base(ip: *mut std::ffi::c_void) -> Option<usize> {
    let mut info = std::mem::MaybeUninit::uninit();
    // SAFETY: dladdr only looks up the address and initializes info on success.
    #[allow(unsafe_code, reason = "ASLR slide for the current executable")]
    unsafe {
        if libc::dladdr(ip, info.as_mut_ptr()) == 0 {
            None
        } else {
            Some(info.assume_init().dli_fbase as usize)
        }
    }
}

pub(super) fn offsets() -> String {
    let mut text = String::new();
    #[cfg(unix)]
    let executable = base(offsets as *const () as *mut _);
    #[cfg(windows)]
    let executable = {
        #[link(name = "kernel32")]
        #[allow(unsafe_code)]
        unsafe extern "system" {
            fn GetModuleHandleW(name: *const u16) -> *mut std::ffi::c_void;
        }
        // SAFETY: a null name requests the process executable without changing its reference count.
        #[allow(unsafe_code)]
        unsafe {
            GetModuleHandleW(std::ptr::null())
        }
    };
    backtrace::trace(|frame| {
        #[cfg(unix)]
        let image = base(frame.ip()).filter(|base| Some(*base) == executable);
        #[cfg(windows)]
        let image = frame
            .module_base_address()
            .filter(|base| *base == executable)
            .map(|base| base as usize);
        #[cfg(not(any(unix, windows)))]
        let image = None::<usize>;
        if let Some(start) = image
            && let Some(pc) = (frame.ip() as usize).checked_sub(start)
        {
            let _ = writeln!(text, "amper-pc {:x}", pc.saturating_sub(1));
        }
        true
    });
    text
}
