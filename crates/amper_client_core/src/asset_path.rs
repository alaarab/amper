//! Relative dependency paths shared by asset and audio loaders.

use std::path::{Component, PathBuf};

use crate::Error;

/// Decodes a relative asset URI and rejects paths that escape its parent.
pub fn relative_uri(uri: &str) -> Result<PathBuf, Error> {
    let invalid = || -> Error { format!("invalid asset dependency URI {uri:?}").into() };
    if uri.bytes().any(|byte| byte <= 0x20 || byte == 0x7f) {
        return Err(invalid());
    }
    let mut decoded = Vec::with_capacity(uri.len());
    let mut chars = uri.bytes();
    while let Some(byte) = chars.next() {
        if byte == b'%' {
            let mut hex = || {
                chars
                    .next()
                    .and_then(|b| (b as char).to_digit(16))
                    .map(|b| b as u8)
            };
            decoded.push(hex().ok_or_else(invalid)? * 16 + hex().ok_or_else(invalid)?);
        } else {
            decoded.push(byte);
        }
    }
    let decoded = String::from_utf8(decoded)?;
    let path = PathBuf::from(&decoded);
    if decoded.is_empty()
        || decoded.contains([':', '\\', '?', '#'])
        || decoded.bytes().any(|byte| byte < 0x20 || byte == 0x7f)
        || !path
            .components()
            .any(|part| matches!(part, Component::Normal(_)))
        || path
            .components()
            .any(|p| !matches!(p, Component::Normal(_) | Component::CurDir))
    {
        return Err(invalid());
    }
    Ok(path
        .components()
        .filter(|part| matches!(part, Component::Normal(_)))
        .collect())
}

/// Encodes a validated URL path one segment at a time. A decoded percent sign
/// stays literal, and the relative path cannot become a URL authority.
pub fn dependency_url_path(uri: &str) -> Result<String, Error> {
    use std::fmt::Write as _;

    let path = relative_uri(uri)?;
    let mut encoded = String::from("./");
    for (index, part) in path.components().enumerate() {
        if index != 0 {
            encoded.push('/');
        }
        for byte in part.as_os_str().as_encoded_bytes().iter().copied() {
            if byte.is_ascii_alphanumeric()
                || matches!(byte, b'-' | b'_' | b'.' | b'~' | b'(' | b')')
            {
                encoded.push(char::from(byte));
            } else {
                write!(encoded, "%{byte:02X}")?;
            }
        }
    }
    Ok(encoded)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dependency_uris_cannot_be_reinterpreted_by_fetch() {
        for uri in [
            " //evil.example/x",
            "..\n/..",
            "a\tb",
            "a\u{7f}b",
            "%2f%2fevil/x",
            "a/%2e%2e/x",
        ] {
            assert!(dependency_url_path(uri).is_err(), "{uri:?}");
        }
        assert_eq!(
            dependency_url_path("./nested/a%20b.png").unwrap(),
            "./nested/a%20b.png"
        );
        assert_eq!(
            dependency_url_path("./nested/%252e%252e%2f中.png").unwrap(),
            "./nested/%252e%252e/%E4%B8%AD.png"
        );
    }
}
