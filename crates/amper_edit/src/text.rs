//! Keep authored whitespace and number spelling. Use the canonical serializer
//! for additions/removals that change the shape of a JSON container.
use super::Storage;
use serde_json::{Value, value::RawValue};
use std::{collections::BTreeMap, io};

pub(super) fn preserve(source: &[u8], canonical: &[u8]) -> io::Result<Vec<u8>> {
    let old: Storage = serde_json::from_slice(source)?;
    // Preserve the shared CLI/Inspector encoding when the source already uses it.
    // Otherwise keep the author's spelling and whitespace outside changed containers.
    let mut original = serde_json::to_vec_pretty(&old)?;
    original.push(b'\n');
    if source == original {
        return Ok(canonical.to_vec());
    }
    let before: Value = serde_json::from_slice(&original)?;
    let after: Value = serde_json::from_slice(canonical)?;
    if before == after {
        return Ok(source.to_vec());
    }
    let raw: &RawValue = serde_json::from_slice(source)?;
    let mut changes = Vec::new();
    if !diff(raw, &before, &after, &mut changes)? {
        if let Some(bytes) = replace_changed_entities(source, &before, &after)? {
            return Ok(bytes);
        }
        return Ok(canonical.to_vec());
    }
    splice(source, changes)
}

fn splice(source: &[u8], mut changes: Vec<(&str, &Value)>) -> io::Result<Vec<u8>> {
    changes.sort_by_key(|(raw, _)| raw.as_ptr());
    let mut result = Vec::new();
    let mut cursor = 0;
    for (token, value) in changes {
        // RawValue borrows its token directly from source.
        let offset = token.as_ptr() as usize - source.as_ptr() as usize;
        result.extend_from_slice(&source[cursor..offset]);
        serde_json::to_writer(&mut result, value)?;
        cursor = offset + token.len();
    }
    result.extend_from_slice(&source[cursor..]);
    Ok(result)
}

// A structural edit needs a new container token, but its siblings stay byte-for-byte intact.
fn diff_child<'a>(
    token: &'a RawValue,
    old: &Value,
    new: &'a Value,
    changes: &mut Vec<(&'a str, &'a Value)>,
) -> io::Result<()> {
    let checkpoint = changes.len();
    if !diff(token, old, new, changes)? {
        changes.truncate(checkpoint);
        changes.push((token.get(), new));
    }
    Ok(())
}

fn diff<'a>(
    raw: &'a RawValue,
    a: &Value,
    b: &'a Value,
    changes: &mut Vec<(&'a str, &'a Value)>,
) -> io::Result<bool> {
    if a == b {
        return Ok(true);
    }
    match (a, b) {
        (Value::Object(a), Value::Object(b)) => {
            let fields: BTreeMap<String, &RawValue> = serde_json::from_str(raw.get())?;
            if a.len() != b.len() {
                return Ok(false);
            }
            for (k, v) in b {
                let (Some(old), Some(token)) = (a.get(k), fields.get(k)) else {
                    return Ok(false);
                };
                diff_child(token, old, v, changes)?;
            }
        }
        (Value::Array(a), Value::Array(b)) => {
            if a.len() != b.len() {
                return Ok(false);
            }
            let items: Vec<&RawValue> = serde_json::from_str(raw.get())?;
            for ((old, new), token) in a.iter().zip(b).zip(items) {
                diff_child(token, old, new, changes)?;
            }
        }
        _ => changes.push((raw.get(), b)),
    }
    Ok(true)
}

/// Ordinary map deserialization silently overwrites an earlier entity with the same id.
pub(super) fn document(bytes: &[u8]) -> io::Result<Storage> {
    use serde::de::{self, Deserializer};
    struct Entities;
    impl<'de> de::Visitor<'de> for Entities {
        type Value = Storage;
        fn expecting(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
            f.write_str("an object keyed by unique entity ids")
        }
        fn visit_map<M: de::MapAccess<'de>>(self, mut map: M) -> Result<Storage, M::Error> {
            let mut doc = Storage::new();
            while let Some((id, entity)) = map.next_entry()? {
                if doc.insert(id, entity).is_some() {
                    return Err(de::Error::custom("duplicate entity id"));
                }
            }
            Ok(doc)
        }
    }
    let mut input = serde_json::Deserializer::from_slice(bytes);
    let doc = input.deserialize_map(Entities)?;
    input.end()?;
    Ok(doc)
}

#[cfg(not(target_arch = "wasm32"))]
/// Writes a temporary file and renames it over the destination after flushing.
///
/// # Errors
/// Propagates writer, temporary file and replacement failures.
pub fn replace(
    path: &std::path::Path,
    write: impl FnOnce(&mut std::fs::File) -> io::Result<()>,
) -> io::Result<()> {
    replace_checked(path, write, None)
}

/// Check the original bytes again after flushing the temporary file. A writer
/// racing the final check and rename still needs external coordination.
#[cfg(not(target_arch = "wasm32"))]
pub fn save_if_unchanged(path: &std::path::Path, expected: &[u8], bytes: &[u8]) -> io::Result<()> {
    replace_checked(
        path,
        |file| std::io::Write::write_all(file, bytes),
        Some(expected),
    )
}

#[cfg(not(target_arch = "wasm32"))]
fn replace_checked(
    path: &std::path::Path,
    write: impl FnOnce(&mut std::fs::File) -> io::Result<()>,
    expected: Option<&[u8]>,
) -> io::Result<()> {
    let target = match path.canonicalize() {
        Ok(p) => p,
        Err(e) if e.kind() == io::ErrorKind::NotFound => std::path::absolute(path)?,
        Err(e) => return Err(e),
    };
    let parent = target
        .parent()
        .ok_or_else(|| io::Error::other("missing scene directory"))?;
    let mut temp = tempfile::NamedTempFile::new_in(parent)?;
    if let Ok(meta) = target.metadata() {
        temp.as_file().set_permissions(meta.permissions())?
    }
    write(temp.as_file_mut())?;
    temp.as_file().sync_all()?;
    if let Some(expected) = expected
        && std::fs::read(&target)? != expected
    {
        return Err(io::Error::other("file changed on disk, reload first"));
    }
    temp.persist(target).map_err(|e| e.error)?;
    Ok(())
}

#[cfg(all(test, not(target_arch = "wasm32")))]
#[test]
fn interrupted_save_keeps_original() -> io::Result<()> {
    use std::io::Write;
    let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../.scratch");
    std::fs::create_dir_all(&root)?;
    let dir = tempfile::tempdir_in(root)?;
    let file = dir.path().join("scene.json");
    std::fs::write(&file, b"original")?;
    assert!(
        replace(&file, |out| {
            out.write_all(b"partial")?;
            Err(io::Error::other("interrupted"))
        })
        .is_err()
    );
    assert_eq!(std::fs::read(&file)?, b"original");
    assert!(
        replace_checked(
            &file,
            |out| {
                out.write_all(b"stale")?;
                std::fs::write(&file, b"external")
            },
            Some(b"original")
        )
        .is_err()
    );
    assert_eq!(std::fs::read(&file)?, b"external");
    replace(&file, |out| out.write_all(b"complete"))?;
    assert_eq!(std::fs::read(&file)?, b"complete");
    Ok(())
}

/// Replace one JSON property or append missing object keys. Preserve every
/// unrelated token, including the spelling of unchanged array elements.
pub fn patch_json(source: &[u8], path: &[&str], value: Value) -> io::Result<Vec<u8>> {
    let mut raw: &RawValue = serde_json::from_slice(source)?;
    for (i, key) in path.iter().enumerate() {
        if raw.get().starts_with('[') {
            let items: Vec<&RawValue> = serde_json::from_str(raw.get())?;
            raw = *items
                .get(key.parse::<usize>().map_err(io::Error::other)?)
                .ok_or_else(|| io::Error::other("missing array item"))?;
            continue;
        }
        let fields: BTreeMap<String, &RawValue> = serde_json::from_str(raw.get())?;
        if let Some(next) = fields.get(*key) {
            raw = next;
            continue;
        }
        let mut nested = value;
        for child in path[i + 1..].iter().rev() {
            nested = serde_json::json!({(*child): nested});
        }
        let object = raw.get();
        let end = object.as_ptr() as usize - source.as_ptr() as usize
            + object[..object.len() - 1].trim_end().len();
        let mut out = source[..end].to_vec();
        if !fields.is_empty() {
            out.extend_from_slice(b", ");
        }
        serde_json::to_writer(&mut out, key)?;
        out.extend_from_slice(b": ");
        serde_json::to_writer(&mut out, &nested)?;
        out.extend_from_slice(&source[end..]);
        return Ok(out);
    }
    let before = serde_json::from_str(raw.get())?;
    let mut changes = Vec::new();
    if !diff(raw, &before, &value, &mut changes)? {
        changes = vec![(raw.get(), &value)];
    }
    splice(source, changes)
}

// Plain and linked entities have different JSON shapes. Replace only the
// affected values when scene IDs are stable, preserving surrounding text.
fn replace_changed_entities(
    source: &[u8],
    before: &Value,
    after: &Value,
) -> io::Result<Option<Vec<u8>>> {
    let (Some(old), Some(new)) = (before.as_object(), after.as_object()) else {
        return Ok(None);
    };
    if old.len() != new.len() || old.keys().any(|id| !new.contains_key(id)) {
        return Ok(None);
    }
    let raw: BTreeMap<String, &RawValue> = serde_json::from_slice(source)?;
    let mut changes = Vec::new();
    for (id, value) in new {
        if value != &old[id] {
            let Some(token) = raw.get(id) else {
                return Ok(None);
            };
            changes.push((token.get(), value));
        }
    }
    splice(source, changes).map(Some)
}
#[test]
fn structural_edits_preserve_sibling_tokens() {
    let source = br#"{ "keep" : 1.00, "list" : [1], "map": { "a": 1, "b": 2 } }"#;
    let updated = serde_json::json!({"keep":1.0,"list":[1,2],"map":{"a":4,"c":2}});
    let result = patch_json(source, &[], updated).unwrap();
    assert_eq!(
        result,
        br#"{ "keep" : 1.00, "list" : [1,2], "map": {"a":4,"c":2} }"#
    );
}
