//! Audio bank and cue usage checks.

use amper_audio::{Audio, measure_clip};
use amper_client_core::{DataPath, Error, asset_path::relative_uri};
use std::{
    collections::BTreeSet,
    fs, io,
    path::{Path, PathBuf},
};

const HELP: &str = "amper audio-check [BANK.json | DIRECTORY] [--scan DIRECTORY]
Check each sounds.json under DIRECTORY (default .), or a single bank.
Scan literal cue names in source and data under --scan (default input directory).
Missing, undecodable or full-scale files fail the check. Unused sounds warn.";

/// Check one bank or discover `sounds.json` files under a directory and warn about unused cues.
///
/// # Errors
///
/// Reports invalid arguments, unreadable inputs and missing, undecodable or full-scale audio.
pub fn run(args: &[String]) -> Result<(), Error> {
    let mut input = None;
    let mut scan = None;
    let mut args = args.iter();
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "-h" | "--help" => {
                println!("{HELP}");
                return Ok(());
            }
            "--scan" => scan = Some(PathBuf::from(args.next().ok_or(HELP)?)),
            _ if !arg.starts_with('-') && input.is_none() => input = Some(PathBuf::from(arg)),
            _ => return Err(HELP.into()),
        }
    }
    let input = input.unwrap_or_else(|| PathBuf::from(".")).canonicalize()?;
    let mut banks = Vec::new();
    let root = if input.is_dir() {
        walk(&input, &mut |p| {
            if p.file_name().is_some_and(|n| n == "sounds.json") {
                banks.push(p.to_owned());
            }
            Ok(())
        })?;
        input
    } else {
        banks.push(input.clone());
        input.parent().unwrap().to_owned()
    };
    if banks.is_empty() {
        return Err("no sounds.json banks found".into());
    }
    banks.sort();
    let mut names = BTreeSet::new();
    let mut files = BTreeSet::new();
    let mut errors = 0;
    for bank in &banks {
        let mut audio = Audio::null(0, 0);
        if let Err(error) = audio.load_bank(&DataPath::new(bank)) {
            println!("bad declaration {}: {error}", bank.display());
            errors += 1;
            continue;
        }
        for (name, uris) in audio.sound_files() {
            names.insert(name.to_owned());
            for uri in uris {
                files.insert(bank.parent().unwrap().join(relative_uri(uri)?));
            }
        }
    }
    for file in files {
        let path = file.display();
        let bytes = match fs::read(&file) {
            Ok(bytes) => bytes,
            Err(error) => {
                let label = if error.kind() == io::ErrorKind::NotFound {
                    "missing file"
                } else {
                    "read error"
                };
                println!("{label}: {path}: {error}");
                errors += 1;
                continue;
            }
        };
        match measure_clip(bytes.into()) {
            Err(error) => {
                println!("bad format: {path}: {error}");
                errors += 1;
            }
            Ok(levels) => {
                let loudness = levels
                    .lufs
                    .map_or_else(|| "-inf".to_owned(), |n| format!("{n:.1}"));
                let warning = if levels.peak >= 0.9999695 {
                    errors += 1;
                    " clipping"
                } else {
                    ""
                };
                println!("{path}: peak {:.6}, {loudness} LUFS{warning}", levels.peak);
            }
        }
    }
    let scan = scan.unwrap_or(root).canonicalize()?;
    walk(&scan, &mut |file| {
        if banks.binary_search_by(|p| p.as_path().cmp(file)).is_ok() {
            return Ok(());
        }
        let ext = file.extension().and_then(|s| s.to_str()).unwrap_or("");
        if matches!(
            ext,
            "json" | "rs" | "toml" | "lua" | "cs" | "js" | "ts" | "ron" | "json5"
        ) {
            let text = fs::read_to_string(file)?;
            if ext == "json"
                && let Ok(value) = serde_json::from_str(&text)
            {
                references(&value, &mut names);
            } else {
                for quote in ['"', '\''] {
                    for literal in text.split(quote).skip(1).step_by(2) {
                        names.remove(literal);
                    }
                }
            }
        }
        Ok(())
    })?;
    for name in names {
        println!("unused sound: {name}");
    }
    if errors > 0 {
        return Err(format!("{errors} audio errors").into());
    }
    Ok(())
}

fn references(value: &serde_json::Value, names: &mut BTreeSet<String>) {
    use serde_json::Value;
    match value {
        Value::String(name) => {
            names.remove(name);
        }
        Value::Array(items) => {
            for item in items {
                references(item, names)
            }
        }
        Value::Object(items) => {
            for item in items.values() {
                references(item, names)
            }
        }
        _ => {}
    }
}

fn walk(root: &Path, visit: &mut impl FnMut(&Path) -> io::Result<()>) -> io::Result<()> {
    for entry in fs::read_dir(root)? {
        let entry = entry?;
        let kind = entry.file_type()?;
        let path = entry.path();
        if kind.is_dir() {
            let name = entry.file_name();
            let name = name.to_string_lossy();
            if !name.starts_with('.') && !matches!(&*name, "target" | "node_modules") {
                walk(&path, visit)?
            }
        } else if kind.is_file() {
            visit(&path)?
        }
    }
    Ok(())
}
