//! Merge raw JSON before applying defaults so omitted profile fields stay inherited.
use super::{Result, UnitConfig, blender::read_json, config};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{fs, path::Path};

/// Identity of an override file applied before unit configuration defaults.
pub struct Profile {
    /// Profile filename stem used in the default output directory name.
    pub name: String,
    /// Hex SHA-256 of the original profile file bytes.
    pub sha256: String,
}

/// Merge profile values into `art.json` and validate the resulting unit settings.
///
/// # Errors
///
/// Rejects invalid files, names, settings and attempts to override the unit name or build.
pub fn load(dir: &Path, file: &Path) -> Result<(UnitConfig, Profile)> {
    let name = file
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or_default();
    if name.is_empty()
        || !name
            .bytes()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, b'_' | b'-'))
    {
        return Err(format!(
            "{}: profile name must use letters, digits, '_' or '-'",
            file.display()
        ));
    }
    let bytes = fs::read(file).map_err(|e| format!("{}: {e}", file.display()))?;
    let patch: Value =
        serde_json::from_slice(&bytes).map_err(|e| format!("{}: {e}", file.display()))?;
    let fields = patch
        .as_object()
        .ok_or_else(|| format!("{}: expected an object", file.display()))?;
    let path = dir.join(config::FILE);
    let mut base: Value = read_json(&path)?;
    // Check the base schema separately so a typo there is attributed to art.json.
    serde_json::from_value::<UnitConfig>(base.clone())
        .map_err(|e| format!("{}: {e}", path.display()))?;
    let mut errors = Vec::new();
    for (key, value) in fields {
        if matches!(key.as_str(), "build" | "name") {
            errors.push(format!("{key} cannot be overridden"));
            continue;
        }
        let mut candidate = base.clone();
        merge(&mut candidate[key], value);
        if let Err(error) = serde_json::from_value::<UnitConfig>(candidate.clone()) {
            // Retry individual fields so one bad key doesn't hide the rest of the profile.
            if let Some(object) = value.as_object().filter(|o| {
                !o.is_empty()
                    && matches!(
                        key.as_str(),
                        "budgets" | "review" | "pack" | "export" | "skeleton"
                    )
            }) {
                for (field, v) in object {
                    let mut part = base.clone();
                    merge(&mut part[key], &json!({field:v}));
                    match serde_json::from_value::<UnitConfig>(part.clone()) {
                        Ok(_) => base = part,
                        Err(e) => errors.push(format!("{key}.{field}: {e}")),
                    }
                }
            } else if let Some(clips) = value.as_array().filter(|_| key == "clips") {
                base[key] = entries::<config::ClipSpec>(
                    clips,
                    key,
                    json!({"name":"?","loop":false}),
                    &mut errors,
                );
            } else {
                errors.push(format!("{key}: {error}"));
            }
        } else {
            base = candidate;
        }
    }
    let config: UnitConfig =
        serde_json::from_value(base).map_err(|e| format!("{}: {e}", file.display()))?;
    errors.extend(config.problems(dir));
    if !errors.is_empty() {
        return Err(format!("{}:\n  {}", file.display(), errors.join("\n  ")));
    }
    Ok((
        config,
        Profile {
            name: name.into(),
            sha256: super::provenance::hex(&Sha256::digest(bytes)),
        },
    ))
}

fn merge(base: &mut Value, patch: &Value) {
    if let (Value::Object(dest), Value::Object(src)) = (&mut *base, patch) {
        for (key, value) in src {
            merge(dest.entry(key).or_insert(Value::Null), value);
        }
    } else {
        *base = patch.clone();
    }
}
// Validate list entries independently. Use placeholders for malformed fields only
// while collecting errors so semantic checks still run on the remaining fields.
fn entries<T: serde::de::DeserializeOwned>(
    items: &[Value],
    path: &str,
    template: Value,
    errors: &mut Vec<String>,
) -> Value {
    let mut result = Vec::new();
    for (index, item) in items.iter().enumerate() {
        let prefix = format!("{path}[{index}]");
        let Some(fields) = item.as_object() else {
            errors.push(format!("{prefix}: expected an object"));
            result.push(template.clone());
            continue;
        };
        let mut valid = template.clone();
        for key in template.as_object().unwrap().keys() {
            if !fields.contains_key(key) {
                errors.push(format!("{prefix}.{key}: missing field"));
            }
        }
        for (field, value) in fields {
            let field_path = format!("{prefix}.{field}");
            let mut candidate = valid.clone();
            candidate[field] = if path == "clips"
                && field == "events"
                && let Some(events) = value.as_array()
            {
                entries::<config::Event>(events, &field_path, json!({"name":"?","frame":0}), errors)
            } else {
                value.clone()
            };
            match serde_json::from_value::<T>(candidate.clone()) {
                Ok(_) => valid = candidate,
                Err(e) => errors.push(format!("{field_path}: {e}")),
            }
        }
        result.push(valid);
    }
    Value::Array(result)
}
