#![no_main]

use libfuzzer_sys::fuzz_target;

fuzz_target!(|data: &[u8]| {
    let _ = amper_update::Manifest::parse(data);
    let _ = amper_update::Manifest::parse_signed(data, &[[3; 32]]);
    if let Ok(text) = std::str::from_utf8(data) {
        let _ = amper_update::parse_regions(text);
    }
});
