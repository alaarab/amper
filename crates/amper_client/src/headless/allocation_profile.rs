//! Opt-in Linux debug profiling for the GPU gate. Resolve reported PCs with
//! `addr2line -iCf -e <test executable> <PC ...>`.
#![allow(unsafe_code)]

use std::{
    cell::RefCell,
    collections::BTreeMap,
    ffi::{c_char, c_int, c_void},
    fs::File,
    io::{self, BufWriter, Write},
    path::Path,
};

type Stack = [usize; 32];

thread_local! {
    static SAMPLE: RefCell<Option<Sample>> = const { RefCell::new(None) };
}

struct Sample {
    recording: bool,
    stacks: Vec<Stack>,
    dropped: usize,
}

unsafe extern "C" {
    fn backtrace(buffer: *mut *mut c_void, size: c_int) -> c_int;
    fn dladdr(address: *const c_void, info: *mut DlInfo) -> c_int;
}

#[repr(C)]
struct DlInfo {
    filename: *const c_char,
    base: *mut c_void,
    symbol: *const c_char,
    symbol_address: *mut c_void,
}

pub(super) fn record() {
    let _ = SAMPLE.try_with(|sample| {
        let Ok(mut sample) = sample.try_borrow_mut() else {
            return;
        };
        let Some(sample) = sample.as_mut().filter(|sample| sample.recording) else {
            return;
        };
        if sample.stacks.len() == sample.stacks.capacity() {
            sample.dropped += 1;
            return;
        }
        let mut addresses = [std::ptr::null_mut(); 32];
        // SAFETY: backtrace writes at most the supplied number of pointers.
        unsafe { backtrace(addresses.as_mut_ptr(), addresses.len() as c_int) };
        sample
            .stacks
            .push(addresses.map(|address| address as usize));
    });
}

pub(super) struct Phase;

impl Phase {
    pub(super) fn start() -> Self {
        SAMPLE.with_borrow_mut(|sample| {
            if let Some(sample) = sample {
                sample.recording = true;
            }
        });
        Self
    }
}

impl Drop for Phase {
    fn drop(&mut self) {
        SAMPLE.with_borrow_mut(|sample| {
            if let Some(sample) = sample {
                sample.recording = false;
            }
        });
    }
}

pub(super) struct Profile {
    out: BufWriter<File>,
    base: usize,
    ids: BTreeMap<Stack, usize>,
}

impl Profile {
    pub(super) fn new(path: &Path) -> io::Result<Self> {
        let mut info = std::mem::MaybeUninit::<DlInfo>::uninit();
        // SAFETY: dladdr writes DlInfo when it returns nonzero.
        assert_ne!(
            unsafe { dladdr(record as *const c_void, info.as_mut_ptr()) },
            0
        );
        let base = unsafe { info.assume_init() }.base as usize;
        let mut out = BufWriter::new(File::create(path)?);
        writeln!(out, "executable {}", std::env::current_exe()?.display())?;
        let sample = Sample {
            recording: false,
            stacks: Vec::with_capacity(512),
            dropped: 0,
        };
        SAMPLE.with_borrow_mut(|slot| *slot = Some(sample));
        Ok(Self {
            out,
            base,
            ids: BTreeMap::new(),
        })
    }

    pub(super) fn write_frame(&mut self, expected: u64) -> io::Result<()> {
        // Take the sample out of TLS so writes and map growth can allocate normally.
        let mut sample = SAMPLE
            .with_borrow_mut(Option::take)
            .expect("active profile");
        assert_eq!(sample.dropped, 0, "allocation profile exceeded capacity");
        assert_eq!(sample.stacks.len() as u64, expected);
        for stack in &sample.stacks {
            let next = self.ids.len();
            if let std::collections::btree_map::Entry::Vacant(entry) = self.ids.entry(*stack) {
                entry.insert(next);
                write!(self.out, "stack {next}")?;
                for &address in stack.iter().take_while(|&&address| address != 0) {
                    write!(self.out, " {:#x}", address.saturating_sub(self.base + 1))?;
                }
                writeln!(self.out)?;
            }
        }
        write!(self.out, "frame")?;
        for stack in sample.stacks.drain(..) {
            write!(self.out, " {}", self.ids[&stack])?;
        }
        writeln!(self.out)?;
        SAMPLE.with_borrow_mut(|slot| *slot = Some(sample));
        Ok(())
    }
    pub(super) fn finish(mut self) -> io::Result<()> {
        self.out.flush()
    }
}

impl Drop for Profile {
    fn drop(&mut self) {
        // Drop the buffer outside the TLS borrow.
        SAMPLE.with_borrow_mut(Option::take);
    }
}
