#![no_main]

use libfuzzer_sys::fuzz_target;

use amper_assets::{Texture, TextureUsage};

fuzz_target!(|data: &[u8]| {
    for usage in [TextureUsage::Color, TextureUsage::Data] {
        let _ = Texture::from_bytes("fuzz".into(), usage, data);
    }
});
