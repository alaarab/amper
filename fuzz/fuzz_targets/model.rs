#![no_main]

use libfuzzer_sys::fuzz_target;

fuzz_target!(|data: &[u8]| {
    let _ = amper_assets::read_zpak(data);
    let _ = amper_assets::import(data, None, |_| Err("no external files".into()));
});
