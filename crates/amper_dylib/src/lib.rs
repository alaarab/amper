//! A dynamic-library build of the client facade, for fast iterative native linking.
//!
//! This crate is the same API as `amper_client`, compiled as a `dylib`. A game links against
//! it in a development build so that relinking after a code change does not rebuild and
//! relink every dependency. Shipping builds use `amper_client` directly.
//!
//! # Main types
//!
//! Everything from `amper_client` is re-exported at this crate's root: `app`, `Game`,
//! `AppConfig`, `scene` types and the subsystem crates. See that crate for the API; this one
//! adds native game logic reload via `hot`.
//!
//! # Features
//!
//! Enable `dev` to expose the live editor through `amper_client`.
//!
//! # Platform notes
//!
//! The dylib is a native-only development aid. A `wasm32` build cannot load a dynamic
//! library, so browser builds depend on `amper_client` directly.
//!
//! Loading a dylib that was built against a different version of the client is undefined
//! behaviour: rebuild both together.

pub use amper_client::*;

#[cfg(not(target_arch = "wasm32"))]
pub use amper_hot as hot;

#[cfg(all(test, not(target_arch = "wasm32")))]
#[test]
fn hot_facade_preserves_binary_component_payloads() {
    use hot::api::{key, request};
    let packet = request(key("actor"), key("state"))
        .bytes(&[0, 255, 0, 1])
        .unwrap();
    assert_eq!(packet.payload(), &[0, 255, 0, 1]);
    assert!(request(0, 0).bytes(&[0; 257]).is_none());
}

#[test]
fn facade_keeps_client_types_interchangeable() {
    let config: amper_client::headless::HeadlessConfig = headless::HeadlessConfig::default();
    assert!(matches!(config.gpu, amper_client::headless::Gpu::None));
}
