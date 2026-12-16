#![no_main]

use libfuzzer_sys::fuzz_target;

use amper_accounts::ticket::{Keys, Verifier};

// Any key works: the target checks that verification never panics.
const KEY: [u8; 32] = [
    0x3d, 0x40, 0x17, 0xc3, 0xe8, 0x43, 0x89, 0x5a, 0x92, 0xb7, 0x0a, 0xa7, 0x4d, 0x1b, 0x7e, 0xbc,
    0x9c, 0x98, 0x2c, 0xcf, 0x2e, 0xc4, 0x96, 0x8c, 0xc0, 0xcd, 0x55, 0xf1, 0x2a, 0xf4, 0x66, 0x0c,
];

fuzz_target!(|data: &[u8]| {
    let _ = serde_json::from_slice::<std::collections::BTreeMap<String, String>>(data);
    let _ = amper_net::lobby::shared_friends(data);
    let _ = serde_json::from_slice::<amper_net::lobby::SocialRequest>(data);
    let _ = serde_json::from_slice::<amper_net::lobby::SocialReply>(data);
    let _ = serde_json::from_slice::<amper_accounts::friends::Query>(data);
    let _ = serde_json::from_slice::<amper_accounts::friends::Reply>(data);
    let Ok(ticket) = std::str::from_utf8(data) else {
        return;
    };
    let verifier = Verifier::new(Keys::from([("k1".to_owned(), KEY)]));
    let _ = verifier.verify(ticket, "game", 1_800_000_000);
});
