//! Redundant held controls and independent reliable command windows.

use crate::{
    header::{InputHeader, Protocol, newer},
    replicate::{InputAcks, SequencedInput},
    transport::MAX_DATAGRAM,
};
use amper_core::{
    Tick,
    wire::{Bad, BitReader, BitWriter, Delta, Full, Wire, WireCx},
};
use arrayvec::ArrayVec;

pub const HELD_WINDOW: usize = 8;
pub const PRESS_WINDOW: usize = 16;
pub const REQUEST_WINDOW: usize = 8;

pub struct InputPacket<I, P, Q> {
    pub header: InputHeader,
    pub held: ArrayVec<I, HELD_WINDOW>,
    pub presses: ArrayVec<SequencedInput<P>, PRESS_WINDOW>,
    pub requests: ArrayVec<SequencedInput<Q>, REQUEST_WINDOW>,
}

impl<I: Delta, P: Wire, Q: Wire> InputPacket<I, P, Q> {
    pub fn write(&self, bytes: &mut [u8], protocol: Protocol, cx: &WireCx) -> Result<usize, Full> {
        if self.held.len() != usize::from(self.header.count) {
            return Err(Full);
        }
        let capacity = bytes.len().min(MAX_DATAGRAM);
        let mut w = BitWriter::new(&mut bytes[..capacity]);
        self.header.write(&mut w, protocol)?;
        let default = I::default();
        let mut newer = &default;
        for held in &self.held {
            held.write_change(newer, &mut w, cx)?;
            newer = held;
        }
        write_commands(&self.presses, 4, self.header.tick, &mut w, cx)?;
        write_commands(&self.requests, 3, self.header.tick, &mut w, cx)?;
        Ok(w.finish().len())
    }

    /// Trim only the packet copy. The queues retain their original sequences
    /// until the server acknowledges them.
    pub(super) fn write_fitting(
        &mut self,
        bytes: &mut [u8],
        protocol: Protocol,
        cx: &WireCx,
    ) -> Result<usize, Full> {
        if let Ok(len) = self.write(bytes, protocol, cx) {
            return Ok(len);
        }
        // Prefer the newest held state and the oldest commands over redundant history.
        self.held.truncate(1);
        self.header.count = 1;
        self.header.stamp = None;
        for _ in 0..=self.presses.len() + self.requests.len() {
            if let Ok(len) = self.write(bytes, protocol, cx) {
                return Ok(len);
            }
            match (self.presses.last(), self.requests.last()) {
                (Some(press), Some(request)) if press.tick > request.tick => {
                    self.presses.pop();
                }
                (_, Some(_)) => {
                    self.requests.pop();
                }
                (Some(_), None) => {
                    self.presses.pop();
                }
                _ => break,
            }
        }
        Err(Full)
    }

    pub fn read(bytes: &[u8], protocol: Protocol, cx: &WireCx) -> Result<Self, Bad> {
        if bytes.len() > MAX_DATAGRAM {
            return Err(Bad);
        }
        let mut r = BitReader::new(bytes);
        let header = InputHeader::read(&mut r, protocol)?;
        let mut held: ArrayVec<I, HELD_WINDOW> = ArrayVec::new();
        let default = I::default();
        for _ in 0..header.count {
            let value = I::read_change(held.last().unwrap_or(&default), &mut r, cx)?;
            held.push(value);
        }
        let presses = read_commands(4, header.tick, &mut r, cx)?;
        let requests = read_commands(3, header.tick, &mut r, cx)?;
        r.finish()?;
        Ok(Self {
            header,
            held,
            presses,
            requests,
        })
    }
}

/// Check before assigning a sequence. Allow for the absolute tick encoding
/// in case acknowledgement takes long enough to outgrow a relative tick.
pub(super) fn command_fits<I: Delta, T: Wire>(
    held: &I,
    value: T,
    bits: u8,
    limit: usize,
    protocol: Protocol,
    cx: &WireCx,
) -> bool {
    let mut bytes = [0; MAX_DATAGRAM];
    let mut w = BitWriter::new(&mut bytes[..limit.min(MAX_DATAGRAM)]);
    let header = InputHeader {
        seq: 0,
        ack: crate::header::Ack { seq: 0, bits: 0 },
        tick: 0,
        count: 1,
        stamp: None,
        sampled: true,
    };
    let command = SequencedInput {
        seq: 0,
        tick: Tick::MAX,
        value,
    };
    header.write(&mut w, protocol).is_ok()
        && held.write_change(&I::default(), &mut w, cx).is_ok()
        && write_commands(&[command], bits, 0, &mut w, cx).is_ok()
        && w.write_bool(false).is_ok()
}

fn write_commands<T: Wire>(
    commands: &[SequencedInput<T>],
    bits: u8,
    tick: Tick,
    w: &mut BitWriter<'_>,
    cx: &WireCx,
) -> Result<(), Full> {
    w.write_bool(!commands.is_empty())?;
    if let Some(first) = commands.first() {
        w.write_bits(first.seq.into(), 16)?;
        w.write_bits((commands.len() - 1) as u64, bits)?;
        for (index, command) in commands.iter().enumerate() {
            if command.seq != first.seq.wrapping_add(index as u16) {
                return Err(Full);
            }
            w.write_var_delta(
                i64::from(command.tick),
                i64::from(tick),
                3,
                6,
                10,
                32,
                false,
            )?;
            command.value.write(w, cx)?;
        }
    }
    Ok(())
}

fn read_commands<T: Wire, const N: usize>(
    bits: u8,
    tick: Tick,
    r: &mut BitReader<'_>,
    cx: &WireCx,
) -> Result<ArrayVec<SequencedInput<T>, N>, Bad> {
    let mut out = ArrayVec::new();
    if r.read_bool()? {
        let first = r.read_bits(16)? as u16;
        let count = r.read_bits(bits)? as u16 + 1;
        if usize::from(count) > N {
            return Err(Bad);
        }
        for index in 0..count {
            out.push(SequencedInput {
                seq: first.wrapping_add(index),
                tick: r.read_var_delta(i64::from(tick), 3, 6, 10, 32, false)? as Tick,
                value: T::read(r, cx)?,
            });
        }
    }
    Ok(out)
}

#[derive(Clone, Copy, Debug)]
pub struct CommandFull;

pub struct Commands<P, Q> {
    pub(crate) presses: ArrayVec<SequencedInput<P>, PRESS_WINDOW>,
    pub(crate) requests: ArrayVec<SequencedInput<Q>, REQUEST_WINDOW>,
    next_press: u16,
    next_request: u16,
}

impl<P, Q> Default for Commands<P, Q> {
    fn default() -> Self {
        Self {
            presses: ArrayVec::new(),
            requests: ArrayVec::new(),
            next_press: 0,
            next_request: 0,
        }
    }
}

impl<P: Copy, Q: Copy> Commands<P, Q> {
    pub fn press(&mut self, tick: Tick, value: P) -> Result<SequencedInput<P>, CommandFull> {
        let input = SequencedInput {
            seq: self.next_press,
            tick,
            value,
        };
        self.presses.try_push(input).map_err(|_| CommandFull)?;
        self.next_press = self.next_press.wrapping_add(1);
        Ok(input)
    }

    pub fn request(&mut self, tick: Tick, value: Q) -> Result<SequencedInput<Q>, CommandFull> {
        let input = SequencedInput {
            seq: self.next_request,
            tick,
            value,
        };
        self.requests.try_push(input).map_err(|_| CommandFull)?;
        self.next_request = self.next_request.wrapping_add(1);
        Ok(input)
    }

    pub(crate) fn acknowledge(&mut self, acks: InputAcks) {
        self.presses.retain(|input| newer(input.seq, acks.press));
        self.requests.retain(|input| newer(input.seq, acks.request));
    }
}

#[derive(Clone, Copy, Debug)]
pub struct Sample<I, P, Q> {
    pub held: I,
    pub press: Option<P>,
    pub request: Option<Q>,
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::header::Ack;

    #[derive(Clone, Copy)]
    struct Payload(u16);

    impl Wire for Payload {
        const SCHEMA: u64 = 1;

        fn write(&self, w: &mut BitWriter<'_>, cx: &WireCx) -> Result<(), Full> {
            self.0.write(w, cx)?;
            w.write_stream(&[0; MAX_DATAGRAM], usize::from(self.0) * 8)
        }

        fn read(r: &mut BitReader<'_>, cx: &WireCx) -> Result<Self, Bad> {
            let len = u16::read(r, cx)?;
            for _ in 0..len {
                r.read_bits(8)?;
            }
            Ok(Self(len))
        }
    }

    #[test]
    fn large_requests_travel_in_order_and_oversized_commands_take_no_sequence() {
        let protocol = Protocol::new(1, 0);
        let cx = WireCx::default();
        let mut commands = Commands::<bool, Payload>::default();
        assert!(!command_fits(
            &1u8,
            Payload(1100),
            3,
            MAX_DATAGRAM,
            protocol,
            &cx
        ));
        assert!(command_fits(
            &1u8,
            Payload(600),
            3,
            MAX_DATAGRAM,
            protocol,
            &cx
        ));
        commands.request(1, Payload(600)).unwrap();
        commands.request(2, Payload(600)).unwrap();
        for seq in 0..2 {
            let mut packet = InputPacket {
                header: InputHeader {
                    seq,
                    ack: Ack { seq: 0, bits: 0 },
                    tick: 3,
                    count: 1,
                    stamp: None,
                    sampled: true,
                },
                held: [1u8].into_iter().collect(),
                presses: commands.presses.clone(),
                requests: commands.requests.clone(),
            };
            let mut bytes = [0; MAX_DATAGRAM];
            let len = packet.write_fitting(&mut bytes, protocol, &cx).unwrap();
            let sent =
                InputPacket::<u8, bool, Payload>::read(&bytes[..len], protocol, &cx).unwrap();
            assert_eq!(sent.requests.len(), 1);
            assert_eq!(sent.requests[0].seq, seq);
            commands.acknowledge(InputAcks {
                request: seq,
                ..InputAcks::default()
            });
        }
        assert!(commands.requests.is_empty());
    }
}
