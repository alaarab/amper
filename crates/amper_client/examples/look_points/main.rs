//! One fixed scene per picture-quality point, for stills and GPU pass times.
//! Run with `--example look_points -- --help`. See the look bench chapter of the book.
#![allow(clippy::disallowed_methods)] // Presentation trigonometry.
#[cfg(not(target_arch = "wasm32"))]
mod capture;
mod drawn;
mod scenes;

fn main() -> Result<(), amper_client::Error> {
    #[cfg(not(target_arch = "wasm32"))]
    return capture::run(std::env::args().skip(1));
    #[cfg(target_arch = "wasm32")]
    Ok(())
}
