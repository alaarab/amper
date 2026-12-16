//! Byte-first comparison and semantic diagnosis for JSONL simulation traces.

use amper_core::Tick;
use serde_json::Value;
use sha2::{Digest, Sha256};
use std::fmt::{self, Write};
use std::io::{self, BufRead, Read, Write as IoWrite};

/// Lowercase hex SHA-256 of everything `reader` yields. Used to compare a trace without
/// keeping it in memory.
pub fn sha256(mut reader: impl Read) -> io::Result<String> {
    let mut digest = DigestWriter::default();
    io::copy(&mut reader, &mut digest)?;
    Ok(digest.finish())
}

/// A `std::io::Write` sink that hashes the bytes written to it and yields the hex digest.
#[derive(Default)]
pub struct DigestWriter(Sha256);

impl DigestWriter {
    /// Consume the writer and encode the SHA-256 of all bytes written as 64 lowercase hex
    /// digits.
    pub fn finish(self) -> String {
        let mut hex = String::with_capacity(64);
        for byte in self.0.finalize() {
            write!(hex, "{byte:02x}").expect("writing to a string");
        }
        hex
    }
}

impl IoWrite for DigestWriter {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        self.0.update(bytes);
        Ok(bytes.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

/// The first place two traces differ: the line, optional tick, JSON path and both values.
#[derive(Debug, PartialEq, Eq)]
pub struct Difference {
    /// One-based number of the first line whose bytes differ, including a line present on only
    /// one side.
    pub line: usize,
    /// Simulation tick from the left record's `t` field, falling back to the right record when
    /// unavailable.
    pub tick: Option<Tick>,
    /// Location of the differing value, rooted at `$` with dotted keys and zero-based array
    /// indices.
    pub path: String,
    /// Diagnostic text for the left value or raw line, including a marker for a missing value.
    pub left: String,
    /// Diagnostic text for the corresponding right value or raw line.
    pub right: String,
}

impl fmt::Display for Difference {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        if let Some(tick) = self.tick {
            write!(f, "tick {tick}, ")?;
        } else {
            write!(f, "line {}, ", self.line)?;
        }
        write!(
            f,
            "{}\nleft  {}\nright {}",
            self.path, self.left, self.right
        )
    }
}

/// Compare JSONL traces line by line and diagnose the first differing field. Formatting alone
/// counts as a difference, and identical streams yield `None`.
///
/// # Errors
///
/// Propagates read errors, including invalid UTF-8. Malformed JSON still participates in the
/// comparison.
pub fn first_difference(
    mut left: impl BufRead,
    mut right: impl BufRead,
) -> io::Result<Option<Difference>> {
    let mut lhs = String::new();
    let mut rhs = String::new();
    for line in 1.. {
        lhs.clear();
        rhs.clear();
        left.read_line(&mut lhs)?;
        right.read_line(&mut rhs)?;
        if lhs == rhs {
            if lhs.is_empty() {
                return Ok(None);
            }
            continue;
        }

        let a = serde_json::from_str::<Value>(&lhs).ok();
        let b = serde_json::from_str::<Value>(&rhs).ok();
        let tick = a
            .as_ref()
            .and_then(|value| value.get("t"))
            .and_then(Value::as_u64)
            .and_then(|tick| Tick::try_from(tick).ok())
            .or_else(|| {
                b.as_ref()
                    .and_then(|value| value.get("t"))
                    .and_then(Value::as_u64)
                    .and_then(|tick| Tick::try_from(tick).ok())
            });
        let mut path = String::from("$");
        let values = find_field(a.as_ref(), b.as_ref(), &mut path);
        let describe_line = |line: &str| {
            if line.is_empty() {
                "<end of file>".to_owned()
            } else {
                format!("{line:?}")
            }
        };
        let (left, right) = values.map_or_else(
            || (describe_line(&lhs), describe_line(&rhs)),
            |(left, right)| (describe(left), describe(right)),
        );
        return Ok(Some(Difference {
            line,
            tick,
            path,
            left,
            right,
        }));
    }
    unreachable!("trace comparison ends at EOF or a difference");
}

fn find_field<'a>(
    lhs: Option<&'a Value>,
    rhs: Option<&'a Value>,
    path: &mut String,
) -> Option<(Option<&'a Value>, Option<&'a Value>)> {
    if lhs == rhs {
        return None;
    }
    let prefix = path.len();
    match (lhs, rhs) {
        (Some(Value::Array(a)), Some(Value::Array(b))) => {
            for i in 0..a.len().max(b.len()) {
                write!(path, "[{i}]").expect("writing to a string");
                if let Some(difference) = find_field(a.get(i), b.get(i), path) {
                    return Some(difference);
                }
                path.truncate(prefix);
            }
        }
        (Some(Value::Object(a)), Some(Value::Object(b))) => {
            for key in a.keys().chain(b.keys().filter(|key| !a.contains_key(*key))) {
                write!(path, ".{key}").expect("writing to a string");
                if let Some(difference) = find_field(a.get(key), b.get(key), path) {
                    return Some(difference);
                }
                path.truncate(prefix);
            }
        }
        _ => {}
    }
    Some((lhs, rhs))
}

fn describe(value: Option<&Value>) -> String {
    let Some(value) = value else {
        return "<missing>".to_owned();
    };
    if let Some(text) = value.as_str()
        && text.len() == 8
        && let Ok(bits) = u32::from_str_radix(text, 16)
    {
        format!("{value} ({:?} f32)", f32::from_bits(bits))
    } else {
        value.to_string()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reports_first_differing_trace_tick_and_decoded_field() {
        let a = b"{\"t\":0,\"u\":[]}\n{\"t\":1,\"u\":[{\"pos\":[\"3f800000\",\"00000000\"]}]}\n";
        let b = b"{\"t\":0,\"u\":[]}\n{\"t\":1,\"u\":[{\"pos\":[\"3f800000\",\"80000000\"]}]}\n";
        let diff = first_difference(&a[..], &b[..]).unwrap().unwrap();
        assert_eq!(diff.tick, Some(1));
        assert_eq!(diff.path, "$.u[0].pos[1]");
        assert_eq!(diff.left, "\"00000000\" (0.0 f32)");
        assert_eq!(diff.right, "\"80000000\" (-0.0 f32)");
    }
}
