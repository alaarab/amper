//! Compare declared, built and deployed engine revisions.
use amper_provenance::same_revision;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::{
    fs, io,
    path::{Path, PathBuf},
    process::Command,
};

const HELP: &str = "amper pins [--json] [--config FILE] [REPO ...]";
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Repo {
    path: PathBuf,
    provenance: Option<PathBuf>,
    live: Option<Live>,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Live {
    source: String,
    pointer: Option<String>,
}
#[derive(Serialize, Debug)]
struct Row {
    path: PathBuf,
    declared: Option<String>,
    built: Option<String>,
    source: Option<&'static str>,
    live: Option<String>,
    drift: bool,
}

fn revision(value: &Value) -> Option<String> {
    value["engine_rev"]
        .as_str()
        .or_else(|| value["provenance"]["engine_rev"].as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
}

fn read_live(root: &Path, live: &Live) -> io::Result<String> {
    let bytes = if live.source.starts_with("https://") || live.source.starts_with("http://") {
        let out = Command::new("curl")
            .args(["-q", "-fsS", "--max-time", "10", "--", &live.source])
            .output()?;
        if !out.status.success() {
            return Err(io::Error::other(
                String::from_utf8_lossy(&out.stderr).into_owned(),
            ));
        }
        out.stdout
    } else {
        fs::read(root.join(&live.source))?
    };
    let json: Value = serde_json::from_slice(&bytes)?;
    let rev = match &live.pointer {
        Some(pointer) => json
            .pointer(pointer)
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_owned),
        None => revision(&json),
    };
    rev.ok_or_else(|| io::Error::other("missing live engine revision"))
}

fn locked(lock: &str) -> Option<String> {
    for package in lock.split("[[package]]") {
        if !package.lines().any(|s| s.trim() == "name = \"amper_core\"") {
            continue;
        }
        for line in package.lines() {
            if let Some(source) = line.trim().strip_prefix("source = \"git+")
                && let Some((_, rev)) = source.trim_end_matches('"').rsplit_once('#')
                && !rev.is_empty()
            {
                return Some(rev.into());
            }
        }
    }
    None
}

fn optional(path: &Path) -> io::Result<Option<String>> {
    match fs::read_to_string(path) {
        Ok(s) => Ok(Some(s)),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e),
    }
}
fn inspect(repo: Repo) -> io::Result<Row> {
    let path = repo.path;
    if !path.is_dir() {
        return Err(io::Error::other("missing repository directory"));
    }
    let declared = optional(&path.join("AMPER_REV"))?
        .map(|s| s.trim().to_owned())
        .filter(|s| !s.is_empty());
    let receipt = match repo.provenance {
        Some(file) => Some(fs::read_to_string(path.join(file))?),
        None => optional(&path.join("provenance.json"))?,
    };
    let mut built = receipt
        .map(|data| serde_json::from_str(&data))
        .transpose()?
        .as_ref()
        .and_then(revision);
    let verified = built.is_some();
    if !verified {
        built = optional(&path.join("Cargo.lock"))?
            .as_deref()
            .and_then(locked);
    }
    let live = repo
        .live
        .as_ref()
        .map(|live| read_live(&path, live))
        .transpose()?;
    let known: Vec<_> = [&declared, &built, &live].into_iter().flatten().collect();
    let drift = known
        .iter()
        .any(|a| known.iter().any(|b| !same_revision(a, b)));
    Ok(Row {
        path,
        declared,
        source: built
            .as_ref()
            .map(|_| if verified { "provenance" } else { "Cargo.lock" }),
        built,
        live,
        drift,
    })
}

fn local(path: PathBuf) -> Repo {
    Repo {
        path,
        provenance: None,
        live: None,
    }
}
fn siblings(root: &Path) -> io::Result<Vec<Repo>> {
    let mut repos = vec![];
    for entry in fs::read_dir(root)? {
        let path = entry?.path();
        if path.join("AMPER_REV").is_file() {
            repos.push(local(path))
        }
    }
    repos.sort_by(|a, b| a.path.cmp(&b.path));
    Ok(repos)
}

/// Compare engine revisions across repositories. Drift appears in the report without failing the command.
///
/// # Errors
///
/// Reports invalid options, repository access failures and errors reading configured sources or
/// parsing provenance. Missing optional revisions can yield `UNKNOWN` without failing.
pub fn run(args: &[String]) -> io::Result<()> {
    let mut args = args.iter();
    let mut json = false;
    let mut repos = vec![];
    let mut configured = false;
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--help" | "-h" => {
                println!("{HELP}");
                return Ok(());
            }
            "--json" => json = true,
            "--config" => {
                configured = true;
                let file = Path::new(args.next().ok_or_else(|| io::Error::other(HELP))?);
                let list: Vec<Repo> = serde_json::from_slice(&fs::read(file)?)?;
                for mut repo in list {
                    repo.path = file.parent().unwrap().join(repo.path);
                    repos.push(repo);
                }
            }
            s if s.starts_with('-') => return Err(io::Error::other(HELP)),
            _ => repos.push(local(arg.into())),
        }
    }
    if repos.is_empty() && !configured {
        repos = siblings(Path::new(".."))?
    }
    let mut rows = vec![];
    for repo in repos {
        let path = repo.path.clone();
        rows.push(inspect(repo).map_err(|e| io::Error::other(format!("{}: {e}", path.display())))?);
    }
    if json {
        println!("{}", serde_json::to_string_pretty(&rows)?)
    } else {
        println!("REPO\tDECLARED\tBUILT\tSOURCE\tLIVE\tSTATUS");
        for row in rows {
            let status = if row.drift {
                "DRIFT"
            } else if row.declared.is_none() || row.built.is_none() {
                "UNKNOWN"
            } else if row.source == Some("Cargo.lock") {
                "RESOLVED"
            } else {
                "OK"
            };
            println!(
                "{}\t{}\t{}\t{}\t{}\t{}",
                row.path.display(),
                row.declared.as_deref().unwrap_or("-"),
                row.built.as_deref().unwrap_or("-"),
                row.source.unwrap_or("-"),
                row.live.as_deref().unwrap_or("-"),
                status
            );
        }
    }
    Ok(())
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    #[test]
    fn discovery_receipt_precedence_and_live_drift() -> io::Result<()> {
        let dir = tempfile::tempdir()?;
        let root = dir.path().join("repo");
        fs::create_dir(&root)?;
        fs::write(root.join("AMPER_REV"), "abcdef0\n")?;
        fs::write(
            root.join("Cargo.lock"),
            "[[package]]\nname = \"amper_core\"\nsource = \"git+https://example.org/repo#abcdef012345\"",
        )?;
        let row = inspect(siblings(dir.path())?.pop().unwrap())?;
        assert_eq!(row.built.as_deref(), Some("abcdef012345"));
        assert!(!row.drift);
        assert_eq!(row.source, Some("Cargo.lock"));
        fs::write(root.join("provenance.json"), r#"{"engine_rev":null}"#)?;
        assert_eq!(inspect(local(root.clone()))?.source, Some("Cargo.lock"));
        fs::write(
            root.join("provenance.json"),
            r#"{"provenance":{"engine_rev":"abcdef0111"}}"#,
        )?;
        fs::write(
            root.join("live.json"),
            r#"{"release":{"commit":"abcdef0222"}}"#,
        )?;
        let mut repo = local(root);
        repo.live = Some(Live {
            source: "live.json".into(),
            pointer: Some("/release/commit".into()),
        });
        let row = inspect(repo)?;
        assert_eq!(row.built.as_deref(), Some("abcdef0111"));
        assert!(row.drift);
        assert_eq!(row.source, Some("provenance"));
        Ok(())
    }
}
