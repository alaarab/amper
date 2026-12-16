//! Seeded random streams (PCG32, XSH-RR). The C# rules use no randomness; bots and the proof
//! game do, and every stream is seeded from the match seed so replays reproduce it.

/// A seeded PCG32 stream. Construct independent streams with [`Rng::new`]; every value is a
/// pure function of the seed and the stream, so replays reproduce bot decisions exactly.
#[derive(Clone, Debug)]
pub struct Rng {
    state: u64,
    inc: u64,
}

impl Rng {
    /// Save the exact PCG position and stream for a deterministic resume.
    pub fn checkpoint(&self) -> (u64, u64) {
        (self.state, self.inc >> 1)
    }

    /// Resume without consuming the two draws used by seeding.
    pub fn from_checkpoint((state, stream): (u64, u64)) -> Self {
        Self {
            state,
            inc: (stream << 1) | 1,
        }
    }

    /// A stream for `seed`; `stream` separates independent sequences under one seed.
    pub fn new(seed: u64, stream: u64) -> Self {
        let mut rng = Rng {
            state: 0,
            inc: (stream << 1) | 1,
        };
        rng.next_u32();
        rng.state = rng.state.wrapping_add(seed);
        rng.next_u32();
        rng
    }

    /// Advances the stream once and draws a value across the full unsigned 32-bit range.
    pub fn next_u32(&mut self) -> u32 {
        let old = self.state;
        self.state = old
            .wrapping_mul(6_364_136_223_846_793_005)
            .wrapping_add(self.inc);
        let xorshifted = (((old >> 18) ^ old) >> 27) as u32;
        let rot = (old >> 59) as u32;
        xorshifted.rotate_right(rot)
    }

    /// Uniform in [0, 1) with 24 bits of precision (exact in f32).
    pub fn next_f32(&mut self) -> f32 {
        (self.next_u32() >> 8) as f32 * (1.0 / 16_777_216.0)
    }

    /// Uniform in [0, n). `n` must be positive.
    pub fn below(&mut self, n: u32) -> u32 {
        assert!(n > 0);
        let threshold = n.wrapping_neg() % n;
        loop {
            let r = self.next_u32();
            if r >= threshold {
                return r % n;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn same_seed_same_stream() {
        let mut a = Rng::new(42, 7);
        let mut b = Rng::new(42, 7);
        for _ in 0..1000 {
            assert_eq!(a.next_u32(), b.next_u32());
        }
        let mut c = Rng::new(42, 8);
        assert_ne!(Rng::new(42, 7).next_u32(), c.next_u32());
    }
}
