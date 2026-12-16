//! Allocation-free bit encoding and baseline deltas for the engine wire format.

use core::fmt;

/// The buffer is full or the value cannot be represented by its wire field.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Full;

impl fmt::Display for Full {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("wire buffer full or value out of range")
    }
}

impl core::error::Error for Full {}

/// A truncated or invalid wire value.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Bad;

impl fmt::Display for Bad {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("invalid or truncated wire data")
    }
}

impl core::error::Error for Bad {}

/// Match-specific field widths negotiated in Welcome.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct WireCx {
    /// Negotiated width in bits for a definition ID represented by a u16.
    pub id_bits: u8,
    /// Negotiated widths in bits for the two unsigned position components, each at most 16.
    pub pos_bits: [u8; 2],
}

/// Full encoding for control messages and other standalone records.
///
/// `write` and `read` are exact inverses. Implementations normally come from
/// `#[derive(Wire)]` in `amper_derive`, which also emits [`Wire::SCHEMA`].
pub trait Wire: Sized {
    /// Fingerprint of the standalone record layout for compatibility checks.
    const SCHEMA: u64;
    /// Encodes the complete record using the negotiated widths.
    ///
    /// # Errors
    /// Fails if the buffer is too small or a field cannot represent its value.
    fn write(&self, w: &mut BitWriter<'_>, cx: &WireCx) -> Result<(), Full>;
    /// Decodes a standalone record using the sender’s field widths.
    ///
    /// # Errors
    /// Rejects truncated or invalid record data.
    fn read(r: &mut BitReader<'_>, cx: &WireCx) -> Result<Self, Bad>;
}

/// Baseline encoding. Call a field's change codec when its parent mask marks it changed.
pub trait Delta: Clone + Default {
    /// Fingerprint of the baseline change format for compatibility checks.
    const SCHEMA: u64;
    /// Checks whether the baseline can stand in for this value without sending a change.
    fn same(&self, base: &Self) -> bool;
    /// Encodes a changed value relative to the receiver’s baseline.
    ///
    /// # Errors
    /// Fails on insufficient space or an unrepresentable change.
    fn write_change(&self, base: &Self, w: &mut BitWriter<'_>, cx: &WireCx) -> Result<(), Full>;
    /// Reconstructs a changed value from the same baseline used by the writer.
    ///
    /// # Errors
    /// Rejects truncated data or an invalid change.
    fn read_change(base: &Self, r: &mut BitReader<'_>, cx: &WireCx) -> Result<Self, Bad>;

    /// Writes spawn-only fields and a change against the default value.
    fn write_spawn(&self, w: &mut BitWriter<'_>, cx: &WireCx) -> Result<(), Full> {
        self.write_new(w, cx)
    }

    /// Reads spawn-only fields and applies a change against the default value.
    fn read_spawn(r: &mut BitReader<'_>, cx: &WireCx) -> Result<Self, Bad> {
        Self::read_new(r, cx)
    }

    /// Encodes a new container entry, whose baseline is its type's default.
    fn write_new(&self, w: &mut BitWriter<'_>, cx: &WireCx) -> Result<(), Full> {
        self.write_change(&Self::default(), w, cx)
    }

    /// Decodes a new container entry, whose baseline is its type's default.
    fn read_new(r: &mut BitReader<'_>, cx: &WireCx) -> Result<Self, Bad> {
        Self::read_change(&Self::default(), r, cx)
    }
}

/// The empty payload costs no bits. A match with no events, presses, requests
/// or effects uses `()` for those streams: it derives the fingerprints
/// `#[derive(Wire)]` and `#[derive(Delta)]` give an empty struct.
impl Wire for () {
    const SCHEMA: u64 = schema_fold(&[20, 0]);

    fn write(&self, _: &mut BitWriter<'_>, _: &WireCx) -> Result<(), Full> {
        Ok(())
    }

    fn read(_: &mut BitReader<'_>, _: &WireCx) -> Result<Self, Bad> {
        Ok(())
    }
}

/// The empty change: `()` is always the same as its baseline.
impl Delta for () {
    const SCHEMA: u64 = schema_fold(&[21, 0]);

    fn same(&self, _: &Self) -> bool {
        true
    }

    fn write_change(&self, _: &Self, _: &mut BitWriter<'_>, _: &WireCx) -> Result<(), Full> {
        Ok(())
    }

    fn read_change(_: &Self, _: &mut BitReader<'_>, _: &WireCx) -> Result<Self, Bad> {
        Ok(())
    }
}

mod bits;
#[doc(hidden)]
pub mod field;
mod fuzz;

pub use bits::{BitReader, BitWriter};
pub use fuzz::fuzz_codec;

/// Folds the fingerprints of the protocol's wire types in declaration order.
pub const fn schema_fold(schemas: &[u64]) -> u64 {
    let mut hash = 14_695_981_039_346_656_037u64;
    let mut index = 0;
    while index < schemas.len() {
        let bytes = schemas[index].to_le_bytes();
        let mut byte = 0;
        while byte < bytes.len() {
            hash ^= bytes[byte] as u64;
            hash = hash.wrapping_mul(1_099_511_628_211);
            byte += 1;
        }
        index += 1;
    }
    hash
}

/// Checks a full encoding against the exact length and bytes of a golden fixture.
#[track_caller]
pub fn check_golden(actual: &BitWriter<'_>, bits: usize, bytes: &[u8]) {
    assert_eq!(actual.bits(), bits, "golden bit length");
    assert_eq!(actual.as_bytes(), bytes, "golden bytes");
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_empty_payload_writes_and_reads_nothing() {
        let cx = WireCx::default();
        let mut buffer = [0xFF; 1];
        let mut writer = BitWriter::new(&mut buffer);
        ().write(&mut writer, &cx).unwrap();
        ().write_change(&(), &mut writer, &cx).unwrap();
        assert_eq!(writer.bits(), 0, "an empty payload costs no bits");
        assert!(().same(&()));

        let mut reader = BitReader::new(writer.as_bytes());
        assert_eq!(<()>::read(&mut reader, &cx), Ok(()));
        assert_eq!(<()>::read_change(&(), &mut reader, &cx), Ok(()));
    }

    #[test]
    fn the_empty_payload_matches_an_empty_structs_fingerprints() {
        // `#[derive(Wire)]` and `#[derive(Delta)]` label a struct as `[tag, field count]`
        // (amper_derive's expand.rs): tag 20 for full encoding, 21 for a delta.
        assert_eq!(<() as Wire>::SCHEMA, schema_fold(&[20, 0]));
        assert_eq!(<() as Delta>::SCHEMA, schema_fold(&[21, 0]));
    }
}
