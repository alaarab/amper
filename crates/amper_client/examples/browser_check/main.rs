// A test page, not rules code: it may use the platform's float methods.
#![allow(clippy::disallowed_methods)]

//! The page `ci/browser-check.sh` drives in headless Chrome. It streams a small pack, plays a cue and
//! holds a text field, and publishes what it sees as JSON in the canvas's `data-check` attribute.
//! The script sends commands through `data-cmd`. Natively, `--write-pack FILE` rebuilds `fixture.zpak`
//! and, built with `net-server`, `--serve` runs the loopback match server the page can join.

#[cfg(target_arch = "wasm32")]
mod game;
#[cfg(not(target_arch = "wasm32"))]
mod pack;
/// The practice example's rules: the page and the server play the same small match.
#[cfg(any(
    all(target_arch = "wasm32", feature = "net"),
    all(not(target_arch = "wasm32"), feature = "net-server")
))]
#[allow(dead_code)]
#[path = "../practice/rules.rs"]
mod rules;
#[cfg(all(not(target_arch = "wasm32"), feature = "net-server"))]
mod server;
#[cfg(all(target_arch = "wasm32", feature = "net"))]
mod session;

fn main() {
    #[cfg(target_arch = "wasm32")]
    amper_client::app::run(
        amper_client::app::AppConfig {
            title: "Amper Browser Check",
            assets: amper_client::DataRoot::default(),
            settings_key: "amper-browser-check",
            ..Default::default()
        },
        game::Check::new,
    );
    #[cfg(not(target_arch = "wasm32"))]
    if let Err(error) = native() {
        eprintln!("{error}");
        std::process::exit(2);
    }
}

#[cfg(not(target_arch = "wasm32"))]
fn native() -> Result<(), amper_client::Error> {
    #[cfg(feature = "net-server")]
    if std::env::args().nth(1).as_deref() == Some("--serve") {
        return server::run();
    }
    pack::run()
}
