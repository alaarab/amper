#[cfg(not(target_arch = "wasm32"))]
fn main() -> std::io::Result<()> {
    let path = std::env::args_os()
        .nth(1)
        .ok_or_else(|| std::io::Error::other("Expected project.json"))?;
    for (name, p) in amper_edit::packages::install(std::path::Path::new(&path))? {
        println!("{name} {} {}", p.version, p.root.display());
    }
    Ok(())
}
#[cfg(target_arch = "wasm32")]
fn main() {}
