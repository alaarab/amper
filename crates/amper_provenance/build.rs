use std::{env, path::Path, process::Command};

fn git(dir: &Path, args: &[&str]) -> Option<String> {
    let out = Command::new("git")
        .current_dir(dir)
        .args(args)
        .output()
        .ok()?;
    out.status
        .success()
        .then(|| String::from_utf8_lossy(&out.stdout).trim().to_owned())
}

fn revision(dir: &Path) -> String {
    for name in [
        "HEAD",
        &git(dir, &["symbolic-ref", "-q", "HEAD"]).unwrap_or_default(),
    ] {
        if !name.is_empty()
            && let Some(path) = git(
                dir,
                &["rev-parse", "--path-format=absolute", "--git-path", name],
            )
        {
            println!("cargo:rerun-if-changed={path}");
        }
    }
    git(dir, &["rev-parse", "HEAD"]).unwrap_or_default()
}
fn main() {
    println!("cargo:rerun-if-env-changed=AMPER_BUILD_ROOT");
    let out = env::var("OUT_DIR").unwrap();
    let root = env::var("AMPER_BUILD_ROOT")
        .ok()
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| out.clone());
    let profile = Path::new(&out)
        .ancestors()
        .skip_while(|p| p.file_name().is_none_or(|s| s != "build"))
        .nth(1)
        .unwrap()
        .file_name()
        .unwrap()
        .to_string_lossy();
    println!(
        "cargo:rustc-env=STAMP={}|{}|{}",
        revision(Path::new(&root)),
        revision(Path::new(".")),
        profile
    );
}
