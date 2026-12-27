#![no_main]

use libfuzzer_sys::fuzz_target;

fuzz_target!(|data: &[u8]| {
    let _ = amper_update::Manifest::parse(data);
    let _ = amper_update::Manifest::parse_signed(data, &[[3; 32]]);
    if let Ok(file) = amper_update::SideFile::new("game", "servers.json") {
        let _ = file.check(data, &[[3; 32]], None);
    }
    if let Ok(text) = std::str::from_utf8(data) {
        let _ = amper_update::parse_regions(text);
    }
});
