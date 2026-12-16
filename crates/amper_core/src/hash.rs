//! Canonical state hashing. FNV-1a over 64-bit words with explicit wrapping arithmetic, so the
//! value is the same natively and on wasm32. Floats hash by their bits.

/// Incremental FNV-1a over 64-bit words. Feed every field of the canonical state in a fixed
/// order and call [`Hasher64::finish`]; floats must be hashed by their bits.
#[derive(Clone, Copy, Debug)]
pub struct Hasher64(u64);

const OFFSET: u64 = 14_695_981_039_346_656_037;
const PRIME: u64 = 1_099_511_628_211;

impl Default for Hasher64 {
    fn default() -> Self {
        Hasher64(OFFSET)
    }
}

impl Hasher64 {
    /// Starts an empty hash at the FNV-1a offset basis.
    pub fn new() -> Self {
        Self::default()
    }
    /// Mixes all eight bytes of a word in little-endian order.
    #[inline]
    pub fn u64(&mut self, v: u64) -> &mut Self {
        for byte in v.to_le_bytes() {
            self.0 ^= byte as u64;
            self.0 = self.0.wrapping_mul(PRIME);
        }
        self
    }
    /// Mixes the low 32 bits as a zero-extended word, even for negative values.
    #[inline]
    pub fn i32(&mut self, v: i32) -> &mut Self {
        self.u64(v as u32 as u64)
    }
    /// Mixes the value as a zero-extended 64-bit word.
    #[inline]
    pub fn u32(&mut self, v: u32) -> &mut Self {
        self.u64(v as u64)
    }
    /// Mixes one 64-bit word, zero for false or one for true.
    #[inline]
    pub fn bool(&mut self, v: bool) -> &mut Self {
        self.u64(v as u64)
    }
    /// Mixes the exact float bits as a zero-extended word, preserving signed zeros and NaN payloads.
    #[inline]
    pub fn f32(&mut self, v: f32) -> &mut Self {
        self.u64(v.to_bits() as u64)
    }
    /// Mixes the byte count as a 64-bit word followed by the raw bytes in order.
    pub fn bytes(&mut self, v: &[u8]) -> &mut Self {
        self.u64(v.len() as u64);
        for &byte in v {
            self.0 ^= byte as u64;
            self.0 = self.0.wrapping_mul(PRIME);
        }
        self
    }
    /// Samples the accumulated hash without consuming or resetting the hasher.
    pub fn finish(&self) -> u64 {
        self.0
    }
}
