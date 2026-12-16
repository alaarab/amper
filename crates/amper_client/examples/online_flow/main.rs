//! Native loopback match and gallery.
#![allow(clippy::disallowed_methods)]
#[cfg(any(feature = "net-server", target_arch = "wasm32", test))]
mod live;
#[cfg(all(not(target_arch = "wasm32"), feature = "net-server"))]
mod loopback;
#[cfg(target_arch = "wasm32")]
mod web;

#[cfg(not(target_arch = "wasm32"))]
fn main() -> Result<(), amper_client::Error> {
    #[cfg(feature = "net-server")]
    return loopback::run();
    #[cfg(not(feature = "net-server"))]
    Err("enable net-server for loopback".into())
}

#[cfg(target_arch = "wasm32")]
fn main() {
    web::run();
}
