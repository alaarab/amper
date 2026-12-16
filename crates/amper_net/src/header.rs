//! Datagram headers and wrapping sequence arithmetic.

use amper_core::{
    Tick,
    wire::{Bad, BitReader, BitWriter, Full},
};

use crate::slots::QPos;
use std::time::Duration;

pub const MAX_WIRE_TICK: Tick = Tick::MAX;
pub(crate) const SUBSTITUTION_TICKS: u32 = 4;
/// How long the server resends one keyframe before it replaces it with a
/// fresh one. It sends no snapshots to that client in between.
pub(crate) const KEYFRAME_REPLACE: Duration = Duration::from_secs(2);

#[inline]
pub const fn newer(seq: u16, other: u16) -> bool {
    seq.wrapping_sub(other) as i16 > 0
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Ack {
    pub seq: u16,
    pub bits: u32,
}

impl Ack {
    pub fn contains(self, seq: u16) -> bool {
        match self.seq.wrapping_sub(seq) {
            0 => true,
            n @ 1..=32 => self.bits & (1 << (n - 1)) != 0,
            _ => false,
        }
    }

    pub fn record(&mut self, seq: u16) {
        match seq.wrapping_sub(self.seq) as i16 {
            0 => {}
            n @ 1..=32 => {
                self.bits = self.bits.checked_shl(n as u32).unwrap_or(0) | (1 << (n - 1));
                self.seq = seq;
            }
            33.. => *self = Self { seq, bits: 0 },
            n @ -32..=-1 => self.bits |= 1 << (-n - 1),
            _ => {}
        }
    }
}

/// Build with [Protocol::new]: the struct can gain fields.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub struct Protocol {
    pub version: u8,
    pub generation: u32,
}

impl Protocol {
    pub const fn new(version: u8, generation: u32) -> Self {
        Self {
            version,
            generation,
        }
    }

    fn write(self, w: &mut BitWriter<'_>, kind: u8, flags: u8) -> Result<(), Full> {
        w.write_bits(self.version.into(), 8)?;
        w.write_bits(kind.into(), 3)?;
        w.write_bits(flags.into(), 5)?;
        w.write_bits(u64::from(self.generation as u8), 8)
    }

    fn read(self, r: &mut BitReader<'_>, kind: u8, allowed_flags: u8) -> Result<u8, Bad> {
        if r.read_bits(8)? != u64::from(self.version) || r.read_bits(3)? != u64::from(kind) {
            return Err(Bad);
        }
        let flags = r.read_bits(5)? as u8;
        if flags & !allowed_flags != 0 || r.read_bits(8)? != u64::from(self.generation as u8) {
            return Err(Bad);
        }
        Ok(flags)
    }

    pub fn matches(self, payload: &[u8]) -> bool {
        payload.first() == Some(&self.version) && payload.get(2) == Some(&(self.generation as u8))
    }
}

/// Start from [SnapshotFlags::new] or `default()` and set the flags that apply:
/// the struct can gain fields.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[non_exhaustive]
pub struct SnapshotFlags {
    pub finished: bool,
    pub waiting: bool,
    pub bot: bool,
}

impl SnapshotFlags {
    /// No flag set.
    pub const fn new() -> Self {
        Self {
            finished: false,
            waiting: false,
            bot: false,
        }
    }

    pub const fn with_finished(mut self, finished: bool) -> Self {
        self.finished = finished;
        self
    }

    pub const fn with_waiting(mut self, waiting: bool) -> Self {
        self.waiting = waiting;
        self
    }

    pub const fn with_bot(mut self, bot: bool) -> Self {
        self.bot = bot;
        self
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Echo {
    pub stamp: u16,
    pub held_ms: u8,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SnapshotPrefix {
    pub seq: u16,
    pub base: u16,
    pub flags: SnapshotFlags,
    echo: bool,
}

impl SnapshotPrefix {
    pub fn read(r: &mut BitReader<'_>, protocol: Protocol) -> Result<Self, Bad> {
        let flags = protocol.read(r, 0, 0b01111)?;
        let seq = r.read_bits(16)? as u16;
        let distance = r.read_bits(5)? as u16;
        if distance == 0 {
            return Err(Bad);
        }
        Ok(Self {
            seq,
            base: seq.wrapping_sub(distance),
            flags: SnapshotFlags {
                finished: flags & 2 != 0,
                waiting: flags & 4 != 0,
                bot: flags & 8 != 0,
            },
            echo: flags & 1 != 0,
        })
    }

    pub fn read_body(self, r: &mut BitReader<'_>, base_tick: Tick) -> Result<SnapshotHeader, Bad> {
        let tick = base_tick
            .checked_add(r.read_var(4, 8, 12, 32)?)
            .ok_or(Bad)?;
        if tick <= base_tick {
            return Err(Bad);
        }
        let margin = r.read_signed(6)? as i8;
        let substituted = r.read_bits(4)? as u8;
        let echo = if self.echo {
            Some(Echo {
                stamp: r.read_bits(16)? as u16,
                held_ms: r.read_bits(8)? as u8,
            })
        } else {
            None
        };
        Ok(SnapshotHeader {
            seq: self.seq,
            base: self.base,
            flags: self.flags,
            tick,
            margin,
            substituted,
            echo,
        })
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SnapshotHeader {
    pub seq: u16,
    pub base: u16,
    pub flags: SnapshotFlags,
    pub tick: Tick,
    pub margin: i8,
    pub substituted: u8,
    pub echo: Option<Echo>,
}

impl SnapshotHeader {
    pub fn write(
        self,
        w: &mut BitWriter<'_>,
        protocol: Protocol,
        base_tick: Tick,
    ) -> Result<(), Full> {
        let distance = self.seq.wrapping_sub(self.base);
        let ticks = self
            .tick
            .checked_sub(base_tick)
            .filter(|&ticks| ticks != 0)
            .ok_or(Full)?;
        if !(1..=31).contains(&distance) {
            return Err(Full);
        }
        let flags = u8::from(self.echo.is_some())
            | (u8::from(self.flags.finished) << 1)
            | (u8::from(self.flags.waiting) << 2)
            | (u8::from(self.flags.bot) << 3);
        protocol.write(w, 0, flags)?;
        w.write_bits(self.seq.into(), 16)?;
        w.write_bits(distance.into(), 5)?;
        w.write_var(ticks, 4, 8, 12, 32)?;
        w.write_signed(i64::from(self.margin.clamp(-32, 31)), 6)?;
        w.write_bits(self.substituted.into(), 4)?;
        if let Some(echo) = self.echo {
            w.write_bits(echo.stamp.into(), 16)?;
            w.write_bits(echo.held_ms.into(), 8)?;
        }
        Ok(())
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct InputHeader {
    pub seq: u16,
    pub ack: Ack,
    pub tick: Tick,
    pub count: u8,
    pub stamp: Option<u16>,
    /// False when the client sampled no input for `tick` and the held window is
    /// a placeholder: an acknowledgement pulse before its first input or for a
    /// waiting or bot-driven seat, or the transport's keepalive. The server
    /// ignores the window and counts the datagram, so neither side takes it for
    /// a player who released the controls.
    pub sampled: bool,
}

/// A seatless peer's snapshot acknowledgement and quantised camera position.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct SpectatorFeedback {
    pub seq: u16,
    pub ack: Option<Ack>,
    pub focus: QPos,
}

impl SpectatorFeedback {
    pub const BYTES: usize = 15;

    pub fn write(self, bytes: &mut [u8; Self::BYTES], protocol: Protocol) -> Result<usize, Full> {
        let mut w = BitWriter::new(bytes);
        protocol.write(&mut w, 2, u8::from(self.ack.is_some()))?;
        w.write_bits(self.seq.into(), 16)?;
        if let Some(ack) = self.ack {
            w.write_bits(ack.seq.into(), 16)?;
            w.write_bits(ack.bits.into(), 32)?;
        }
        for axis in self.focus {
            w.write_bits(axis.into(), 16)?;
        }
        Ok(w.finish().len())
    }

    pub fn read(bytes: &[u8], protocol: Protocol) -> Result<Self, Bad> {
        let mut r = BitReader::new(bytes);
        let flags = protocol.read(&mut r, 2, 1)?;
        let seq = r.read_bits(16)? as u16;
        let ack = if flags != 0 {
            Some(Ack {
                seq: r.read_bits(16)? as u16,
                bits: r.read_bits(32)? as u32,
            })
        } else {
            None
        };
        let focus = [r.read_bits(16)? as u16, r.read_bits(16)? as u16];
        r.finish()?;
        Ok(Self { seq, ack, focus })
    }
}

impl InputHeader {
    pub fn write(self, w: &mut BitWriter<'_>, protocol: Protocol) -> Result<(), Full> {
        if !(1..=8).contains(&self.count) || self.tick < u32::from(self.count - 1) {
            return Err(Full);
        }
        let flags = u8::from(self.stamp.is_some()) | (u8::from(!self.sampled) << 1);
        protocol.write(w, 1, flags)?;
        w.write_bits(self.seq.into(), 16)?;
        w.write_bits(self.ack.seq.into(), 16)?;
        w.write_bits(self.ack.bits.into(), 32)?;
        w.write_bits(self.tick.into(), 32)?;
        w.write_bits(u64::from(self.count - 1), 3)?;
        if let Some(stamp) = self.stamp {
            w.write_bits(stamp.into(), 16)?;
        }
        Ok(())
    }

    pub fn read(r: &mut BitReader<'_>, protocol: Protocol) -> Result<Self, Bad> {
        let flags = protocol.read(r, 1, 0b11)?;
        let seq = r.read_bits(16)? as u16;
        let ack = Ack {
            seq: r.read_bits(16)? as u16,
            bits: r.read_bits(32)? as u32,
        };
        let tick = r.read_bits(32)? as Tick;
        let count = r.read_bits(3)? as u8 + 1;
        if tick < u32::from(count - 1) {
            return Err(Bad);
        }
        let stamp = if flags & 1 != 0 {
            Some(r.read_bits(16)? as u16)
        } else {
            None
        };
        Ok(Self {
            seq,
            ack,
            tick,
            count,
            stamp,
            sampled: flags & 2 == 0,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn acks_follow_newest_across_wrap_and_mark_late_arrivals() {
        let mut ack = Ack {
            seq: u16::MAX - 1,
            bits: 0,
        };
        ack.record(0);
        assert_eq!(ack, Ack { seq: 0, bits: 0b10 });
        ack.record(u16::MAX);
        assert_eq!(ack, Ack { seq: 0, bits: 0b11 });
        ack.record(32);
        assert_eq!(
            ack,
            Ack {
                seq: 32,
                bits: 1 << 31
            }
        );
        assert!(!ack.contains(u16::MAX));
        assert!(ack.contains(0));
    }

    #[test]
    fn an_unsampled_input_header_sets_flag_bit_one() {
        let protocol = Protocol::new(7, 0x0102);
        let header = InputHeader {
            seq: 0x0304,
            ack: Ack {
                seq: 0x0506,
                bits: 0x0708_090a,
            },
            tick: 0x0b0c0d,
            count: 1,
            stamp: None,
            sampled: true,
        };
        let bytes = |header: InputHeader| {
            let mut bytes = [0; 16];
            let mut w = BitWriter::new(&mut bytes);
            header.write(&mut w, protocol).unwrap();
            let len = w.finish().len();
            (bytes, len)
        };
        let (sampled, len) = bytes(header);
        let unsampled = InputHeader {
            sampled: false,
            ..header
        };
        let (flagged, flagged_len) = bytes(unsampled);
        // Version, then kind in the low three bits and flags above them.
        assert_eq!(sampled[..2], [7, 1]);
        assert_eq!(flagged[..2], [7, 1 | 2 << 3]);
        assert_eq!((&sampled[2..], len), (&flagged[2..], flagged_len));
        for (bytes, expected) in [(sampled, header), (flagged, unsampled)] {
            let read = InputHeader::read(&mut BitReader::new(&bytes[..len]), protocol);
            assert_eq!(read, Ok(expected));
        }
    }
}
