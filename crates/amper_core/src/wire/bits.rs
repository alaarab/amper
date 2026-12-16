//! Read and write packed fields starting at the low bit of each byte.
use super::{Bad, Full};

pub(super) const fn mask(bits: u8) -> u64 {
    if bits >= 64 {
        u64::MAX
    } else {
        (1 << bits) - 1
    }
}

pub(super) const fn fits_signed(value: i64, bits: u8) -> bool {
    match bits {
        0 => value == 0,
        1..=63 => (value << (64 - bits)) >> (64 - bits) == value,
        64 => true,
        _ => false,
    }
}

#[derive(Clone, Copy)]
struct Classes {
    relative: [u8; 3],
    absolute: u8,
}

impl Classes {
    fn new(a: u8, b: u8, c: u8, absolute: u8) -> Option<Self> {
        (a <= b && b <= c && c <= 32 && absolute <= 32).then_some(Self {
            relative: [a, b, c],
            absolute,
        })
    }

    fn class(self, value: u32) -> Option<u8> {
        let needed = (32 - value.leading_zeros()) as u8;
        self.relative
            .iter()
            .position(|&width| width >= needed)
            .map(|index| index as u8)
    }

    fn width(self, class: u8) -> u8 {
        self.relative
            .get(usize::from(class))
            .copied()
            .unwrap_or(self.absolute)
    }
}

#[inline]
fn zigzag(value: i32) -> u32 {
    ((value << 1) ^ (value >> 31)) as u32
}

#[inline]
fn unzigzag(value: u32) -> i32 {
    (value >> 1) as i32 ^ -((value & 1) as i32)
}

/// Writes an LSB-first stream into a caller-owned buffer.
#[derive(Debug)]
pub struct BitWriter<'a> {
    buf: &'a mut [u8],
    bits: usize,
}

impl<'a> BitWriter<'a> {
    /// Starts writing at bit zero in caller-owned storage.
    pub fn new(buf: &'a mut [u8]) -> Self {
        Self { buf, bits: 0 }
    }

    /// Number of payload bits written, excluding final byte padding.
    pub fn bits(&self) -> usize {
        self.bits
    }

    /// Saves the bit position for a later [`Self::rewind`] after a speculative write.
    pub fn mark(&self) -> usize {
        self.bits
    }

    /// Discards bits after a mark, clearing any discarded bits in the last retained byte.
    pub fn rewind(&mut self, mark: usize) {
        if mark < self.bits {
            self.bits = mark;
            let tail = (mark % 8) as u8;
            if tail != 0 {
                self.buf[mark / 8] &= mask(tail) as u8;
            }
        }
    }

    /// Borrows the written prefix including any partially filled final byte.
    pub fn as_bytes(&self) -> &[u8] {
        &self.buf[..self.bits.div_ceil(8)]
    }

    /// Consumes the writer and lends the used bytes, rounded up to a whole byte, for the buffer lifetime.
    pub fn finish(self) -> &'a [u8] {
        &self.buf[..self.bits.div_ceil(8)]
    }

    /// Writes an unsigned value. The width may be zero only for a zero value.
    /// A failed write leaves the cursor and buffer unchanged.
    #[inline]
    pub fn write_bits(&mut self, value: u64, bits: u8) -> Result<(), Full> {
        if bits > 64 || value > mask(bits) {
            return Err(Full);
        }
        let end = self.checked_end(usize::from(bits))?;
        if bits == 0 {
            return Ok(());
        }
        let byte = self.bits / 8;
        let shift = (self.bits % 8) as u8;
        let length = end.div_ceil(8) - byte;
        let head = if shift == 0 {
            0
        } else {
            u64::from(self.buf[byte]) & mask(shift)
        };
        let packed = (value << shift) | head;
        if length == 1 {
            self.buf[byte] = packed as u8;
        } else {
            let first = length.min(8);
            self.buf[byte..byte + first].copy_from_slice(&packed.to_le_bytes()[..first]);
            if length == 9 {
                self.buf[byte + 8] = (value >> (64 - shift)) as u8;
            }
        }
        self.bits = end;
        Ok(())
    }

    /// Packs a flag into one bit, using one for true.
    ///
    /// # Errors
    /// Fails if no bit remains.
    #[inline]
    pub fn write_bool(&mut self, value: bool) -> Result<(), Full> {
        self.write_bits(u64::from(value), 1)
    }

    /// Writes a two’s complement integer in zero to 64 bits. Zero width accepts only zero.
    ///
    /// # Errors
    /// Fails on invalid width, out-of-range value or insufficient space.
    #[inline]
    pub fn write_signed(&mut self, value: i64, bits: u8) -> Result<(), Full> {
        if !fits_signed(value, bits) {
            return Err(Full);
        }
        self.write_bits(value as u64 & mask(bits), bits)
    }

    /// Writes an unsigned value with the smallest fitting class.
    #[inline]
    pub fn write_var(&mut self, value: u32, a: u8, b: u8, c: u8, abs: u8) -> Result<(), Full> {
        let classes = Classes::new(a, b, c, abs).ok_or(Full)?;
        self.write_class(classes, Some(value), u64::from(value))
    }

    /// Writes a zigzag difference or an absolute value. Absolute signed values use two's complement.
    #[inline]
    #[allow(clippy::too_many_arguments)]
    pub fn write_var_delta(
        &mut self,
        value: i64,
        base: i64,
        a: u8,
        b: u8,
        c: u8,
        abs: u8,
        signed: bool,
    ) -> Result<(), Full> {
        let classes = Classes::new(a, b, c, abs).ok_or(Full)?;
        let delta = value
            .checked_sub(base)
            .and_then(|delta| i32::try_from(delta).ok())
            .map(zigzag);
        let absolute = if signed {
            if !fits_signed(value, abs) {
                return Err(Full);
            }
            value as u64 & mask(abs)
        } else {
            u64::try_from(value).map_err(|_| Full)?
        };
        if absolute > mask(abs) {
            return Err(Full);
        }
        self.write_class(classes, delta, absolute)
    }

    /// Encodes a wrapping difference from the baseline tick, falling back to a full 32-bit tick.
    ///
    /// # Errors
    /// Fails if the encoding exceeds the available space.
    #[inline]
    pub fn write_tick(&mut self, value: u32, base: u32) -> Result<(), Full> {
        let classes = Classes {
            relative: [4, 8, 12],
            absolute: 32,
        };
        let delta = zigzag(value.wrapping_sub(base) as i32);
        self.write_class(classes, Some(delta), u64::from(value))
    }

    /// Encodes changed float bits by omitting the leading zeros and highest set bit of their XOR.
    ///
    /// # Errors
    /// Fails when the bit patterns match or the buffer lacks space.
    #[inline]
    pub fn write_f32_xor(&mut self, value: f32, base: f32) -> Result<(), Full> {
        let xor = value.to_bits() ^ base.to_bits();
        if xor == 0 {
            return Err(Full);
        }
        let leading = xor.leading_zeros() as u8;
        let payload = 31 - leading;
        self.write_bits(
            ((u64::from(xor) & mask(payload)) << 5) | u64::from(leading),
            5 + payload,
        )
    }

    /// Appends exactly `bits` source bits, including an optional partial final byte.
    pub fn write_stream(&mut self, bytes: &[u8], bits: usize) -> Result<(), Full> {
        let full = bits / 8;
        let tail = (bits % 8) as u8;
        if bytes.len() < bits.div_ceil(8) {
            return Err(Full);
        }
        let end = self.checked_end(bits)?;
        if self.bits.is_multiple_of(8) {
            let start = self.bits / 8;
            self.buf[start..start + full].copy_from_slice(&bytes[..full]);
            self.bits = end - usize::from(tail);
        } else {
            for &byte in &bytes[..full] {
                self.write_bits(u64::from(byte), 8)?;
            }
        }
        if tail != 0 {
            self.write_bits(u64::from(bytes[full]) & mask(tail), tail)?;
        }
        Ok(())
    }

    #[inline]
    fn checked_end(&self, bits: usize) -> Result<usize, Full> {
        let end = self.bits.checked_add(bits).ok_or(Full)?;
        (end.div_ceil(8) <= self.buf.len())
            .then_some(end)
            .ok_or(Full)
    }

    #[inline]
    fn write_class(
        &mut self,
        classes: Classes,
        relative: Option<u32>,
        absolute: u64,
    ) -> Result<(), Full> {
        let selected = relative.and_then(|value| Some((classes.class(value)?, u64::from(value))));
        let (class, value) = selected.unwrap_or((3, absolute));
        let width = classes.width(class);
        if value > mask(width) {
            return Err(Full);
        }
        self.write_bits((value << 2) | u64::from(class), 2 + width)
    }
}

/// Reads an LSB-first stream within the boundaries of a borrowed slice.
#[derive(Clone, Debug)]
pub struct BitReader<'a> {
    buf: &'a [u8],
    bits: usize,
}

impl<'a> BitReader<'a> {
    /// Starts decoding at the first byte’s least significant bit.
    pub fn new(buf: &'a [u8]) -> Self {
        Self { buf, bits: 0 }
    }

    /// Number of bits consumed since the start of the input.
    pub fn bits(&self) -> usize {
        self.bits
    }

    /// Unread capacity in bits, including any final byte padding.
    pub fn remaining_bits(&self) -> usize {
        self.buf.len().saturating_mul(8).saturating_sub(self.bits)
    }

    /// Requires zero padding up to the next byte boundary and no trailing bytes.
    pub fn finish(mut self) -> Result<(), Bad> {
        let padding = ((8 - self.bits % 8) % 8) as u8;
        if self.bits.div_ceil(8) == self.buf.len() && self.read_bits(padding)? == 0 {
            Ok(())
        } else {
            Err(Bad)
        }
    }

    /// Decodes zero to 64 bits as an unsigned integer, with zero width yielding zero.
    ///
    /// # Errors
    /// Rejects larger widths or truncated input without advancing.
    #[inline]
    pub fn read_bits(&mut self, bits: u8) -> Result<u64, Bad> {
        if bits > 64 {
            return Err(Bad);
        }
        let end = self.bits.checked_add(usize::from(bits)).ok_or(Bad)?;
        let last = end.div_ceil(8);
        if last > self.buf.len() {
            return Err(Bad);
        }
        if bits == 0 {
            return Ok(0);
        }
        let byte = self.bits / 8;
        let shift = self.bits % 8;
        let length = last - byte;
        let value = if length == 1 {
            u64::from(self.buf[byte]) >> shift
        } else {
            let first = length.min(8);
            let mut packed = [0; 8];
            packed[..first].copy_from_slice(&self.buf[byte..byte + first]);
            let head = u64::from_le_bytes(packed) >> shift;
            if length == 9 {
                head | (u64::from(self.buf[byte + 8]) << (64 - shift))
            } else {
                head
            }
        };
        self.bits = end;
        Ok(value & mask(bits))
    }

    /// Consumes a single flag bit, interpreting one as true.
    ///
    /// # Errors
    /// Fails at the end of the input.
    #[inline]
    pub fn read_bool(&mut self) -> Result<bool, Bad> {
        Ok(self.read_bits(1)? != 0)
    }

    /// Sign-extends a zero to 64 bit two’s complement field, treating zero width as zero.
    ///
    /// # Errors
    /// Rejects larger widths or truncated input.
    #[inline]
    pub fn read_signed(&mut self, bits: u8) -> Result<i64, Bad> {
        let value = self.read_bits(bits)?;
        Ok(sign_extend(value, bits))
    }

    /// Reads an unsigned value whose two-bit tag selects the first fitting width among `a`, `b` and `c`, or the fourth class for an absolute value.
    ///
    /// # Errors
    /// Rejects invalid widths, truncation and nonminimal class choices.
    #[inline]
    pub fn read_var(&mut self, a: u8, b: u8, c: u8, abs: u8) -> Result<u32, Bad> {
        let classes = Classes::new(a, b, c, abs).ok_or(Bad)?;
        let (class, payload) = self.read_class(classes)?;
        if class == 3 && classes.class(payload).is_some() {
            return Err(Bad);
        }
        Ok(payload)
    }

    /// Applies a zigzag difference to the baseline or decodes an absolute value with the requested signedness.
    ///
    /// # Errors
    /// Rejects invalid widths, truncation, noncanonical classes and out-of-range results.
    #[inline]
    pub fn read_var_delta(
        &mut self,
        base: i64,
        a: u8,
        b: u8,
        c: u8,
        abs: u8,
        signed: bool,
    ) -> Result<i64, Bad> {
        let classes = Classes::new(a, b, c, abs).ok_or(Bad)?;
        let (class, payload) = self.read_class(classes)?;
        if class == 3 {
            let value = if signed {
                sign_extend(u64::from(payload), abs)
            } else {
                i64::from(payload)
            };
            if value
                .checked_sub(base)
                .and_then(|d| i32::try_from(d).ok())
                .and_then(|d| classes.class(zigzag(d)))
                .is_some()
            {
                return Err(Bad);
            }
            return Ok(value);
        }
        let value = base.checked_add(i64::from(unzigzag(payload))).ok_or(Bad)?;
        let fits = if signed {
            fits_signed(value, abs)
        } else {
            u64::try_from(value).is_ok_and(|v| v <= mask(abs))
        };
        fits.then_some(value).ok_or(Bad)
    }

    /// Reconstructs a wrapping tick from a compact difference or an absolute 32-bit value.
    ///
    /// # Errors
    /// Rejects truncation or a nonminimal encoding.
    #[inline]
    pub fn read_tick(&mut self, base: u32) -> Result<u32, Bad> {
        let classes = Classes {
            relative: [4, 8, 12],
            absolute: 32,
        };
        let (class, payload) = self.read_class(classes)?;
        if class == 3 {
            if classes
                .class(zigzag(payload.wrapping_sub(base) as i32))
                .is_some()
            {
                return Err(Bad);
            }
            Ok(payload)
        } else {
            Ok(base.wrapping_add_signed(unzigzag(payload)))
        }
    }

    /// Reconstructs the changed float’s exact bits from a compressed XOR with the baseline.
    ///
    /// # Errors
    /// Fails if the leading-zero count or payload is truncated.
    #[inline]
    pub fn read_f32_xor(&mut self, base: f32) -> Result<f32, Bad> {
        let leading = self.read_bits(5)? as u8;
        let payload = 31 - leading;
        let xor = (1 << payload) | self.read_bits(payload)? as u32;
        Ok(f32::from_bits(base.to_bits() ^ xor))
    }

    #[inline]
    fn read_class(&mut self, classes: Classes) -> Result<(u8, u32), Bad> {
        let class = self.read_bits(2)? as u8;
        let value = self.read_bits(classes.width(class))? as u32;
        if class < 3 && classes.class(value) != Some(class) {
            return Err(Bad);
        }
        Ok((class, value))
    }
}

#[inline]
fn sign_extend(value: u64, bits: u8) -> i64 {
    if bits == 0 {
        0
    } else {
        ((value << (64 - bits)) as i64) >> (64 - bits)
    }
}
