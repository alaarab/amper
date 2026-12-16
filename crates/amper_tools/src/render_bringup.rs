//! Single-scene renderer checks through an external adapter.

use std::process::Command;

use amper_client::Error;

/// Invoke the game adapter with `golden-render`, a scene manifest, output PNG path and backend.
///
/// # Errors
///
/// Rejects invalid arguments or backend names and reports launch failures or unsuccessful exits.
pub fn run(args: &[String]) -> Result<(), Error> {
    let [adapter, scene, output, backend] = args else {
        return Err(
            "amper render-bringup <game-adapter> <scene.json> <output.png> <backend>".into(),
        );
    };
    amper_tools::golden::Backend::parse(backend.as_ref())?;
    let status = Command::new(adapter)
        .args(["golden-render", scene, output, backend])
        .status()?;
    if !status.success() {
        return Err(format!("game adapter exited with {status}").into());
    }
    Ok(())
}
