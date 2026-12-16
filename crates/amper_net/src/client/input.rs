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
