#![no_main]

use libfuzzer_sys::fuzz_target;

use std::path::Path;

fuzz_target!(|data: &[u8]| {
    let _ = amper_assets::AnimSidecar::from_json(data);
    let _ = amper_assets::AnimSidecar::from_export_report(data);
    let _ = amper_assets::bake::BakedGi::decode(data);
    let _ = amper_assets::material_file::Surface::read(data, Path::new("/nonexistent"));
    let _ = amper_assets::material_file::material(data);
    let _ = amper_assets::font::import_msdf(data, 0, u16::from(b'A'), 32);
});
