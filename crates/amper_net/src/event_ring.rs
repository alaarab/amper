//! Sequenced reliable events and the overflow control frame.

use crate::header::newer;
use amper_core::{
    Tick,
    wire::{Bad, BitReader, BitWriter, Full, Wire, WireCx},
};
use arrayvec::ArrayVec;
use std::collections::VecDeque;

pub const EVENT_OVERFLOW: u8 = 8;
pub const EVENT_CAPACITY: usize = 64;
pub const EVENT_BUDGET: usize = 256;

#[derive(Clone, Debug, PartialEq)]
pub struct Timed<E> {
    pub tick: Tick,
    pub event: E,
}

/// Snapshot encoding for a game's event. Override the timed methods when
/// the event kind precedes the age in the game's wire layout.
pub trait EventWire: Wire {
    fn write_timed(&self, age: Tick, w: &mut BitWriter<'_>, cx: &WireCx) -> Result<(), Full> {
        write_age(age, w)?;
        self.write(w, cx)
    }

    fn read_timed(r: &mut BitReader<'_>, cx: &WireCx) -> Result<(Tick, Self), Bad> {
        let age = read_age(r)?;
        Ok((age, Self::read(r, cx)?))
    }
}

impl EventWire for bool {}

/// A game with no reliable events uses `()` and sends no event payload bits.
impl EventWire for () {}

pub fn write_age(age: Tick, w: &mut BitWriter<'_>) -> Result<(), Full> {
    w.write_var(age, 2, 4, 8, 32)
}

pub fn read_age(r: &mut BitReader<'_>) -> Result<Tick, Bad> {
    r.read_var(2, 4, 8, 32)
}

impl<E: EventWire> Timed<E> {
    pub(crate) fn write(&self, tick: Tick, w: &mut BitWriter<'_>, cx: &WireCx) -> Result<(), Full> {
        self.event
            .write_timed(tick.checked_sub(self.tick).ok_or(Full)?, w, cx)
    }

    pub(crate) fn read(tick: Tick, r: &mut BitReader<'_>, cx: &WireCx) -> Result<Self, Bad> {
        let (age, event) = E::read_timed(r, cx)?;
        Ok(Self {
            tick: tick.checked_sub(age).ok_or(Bad)?,
            event,
        })
    }
}

#[derive(Clone, Debug)]
pub struct Sequenced<E> {
    pub seq: u16,
    pub item: Timed<E>,
}

pub struct EventRing<E> {
    pending: VecDeque<Sequenced<E>>,
    next: u16,
}

impl<E> Default for EventRing<E> {
    fn default() -> Self {
        Self {
            pending: VecDeque::with_capacity(EVENT_CAPACITY),
            next: 0,
        }
    }
}

impl<E> EventRing<E> {
    pub fn clear(&mut self) {
        self.pending.clear();
        self.next = 0;
    }

    /// Delivers the oldest event to the reliable stream before freeing its slot.
    pub fn push(
        &mut self,
        item: Timed<E>,
        mut overflow: impl FnMut(&Sequenced<E>) -> Result<(), Full>,
    ) -> Result<(), Full> {
        if self.pending.len() == EVENT_CAPACITY {
            overflow(&self.pending[0])?;
            self.pending.pop_front();
        }
        self.pending.push_back(Sequenced {
            seq: self.next,
            item,
        });
        self.next = self.next.wrapping_add(1);
        Ok(())
    }

    /// Send the pending prefix and one oversized event on the reliable stream.
    pub fn push_overflow(
        &mut self,
        item: Timed<E>,
        mut send: impl FnMut(&Sequenced<E>) -> Result<(), Full>,
    ) -> Result<(), Full> {
        self.flush(&mut send)?;
        send(&Sequenced {
            seq: self.next,
            item,
        })?;
        self.next = self.next.wrapping_add(1);
        Ok(())
    }

    pub(crate) fn flush(
        &mut self,
        mut send: impl FnMut(&Sequenced<E>) -> Result<(), Full>,
    ) -> Result<(), Full> {
        while let Some(event) = self.pending.front() {
            send(event)?;
            self.pending.pop_front();
        }
        Ok(())
    }

    pub fn acknowledge(&mut self, through: u16) {
        while self
            .pending
            .front()
            .is_some_and(|event| event.seq == through || newer(through, event.seq))
        {
            self.pending.pop_front();
        }
    }

    pub fn iter(&self) -> impl Iterator<Item = &Sequenced<E>> {
        self.pending.iter()
    }
}

/// A reliable event can be delivered by either the control stream or a snapshot.
pub(crate) struct EventReceiver<E> {
    next: u16,
    pending: Vec<Sequenced<E>>,
}

impl<E> Default for EventReceiver<E> {
    fn default() -> Self {
        Self {
            next: 0,
            pending: Vec::with_capacity(EVENT_CAPACITY),
        }
    }
}

impl<E> EventReceiver<E> {
    pub fn clear(&mut self) {
        self.next = 0;
        self.pending.clear();
    }

    pub fn receive(&mut self, event: Sequenced<E>, mut sink: impl FnMut(Timed<E>)) {
        if event.seq == self.next {
            sink(event.item);
            self.next = self.next.wrapping_add(1);
            while self
                .pending
                .last()
                .is_some_and(|event| event.seq == self.next)
            {
                sink(self.pending.pop().expect("pending event").item);
                self.next = self.next.wrapping_add(1);
            }
        } else if newer(event.seq, self.next) {
            let distance = event.seq.wrapping_sub(self.next);
            if let Err(index) = self
                .pending
                .binary_search_by(|entry| distance.cmp(&entry.seq.wrapping_sub(self.next)))
            {
                self.pending.insert(index, event);
            }
        }
    }
}

pub fn write_overflow<E: Wire>(
    event: &Sequenced<E>,
    version: u8,
    w: &mut BitWriter<'_>,
    cx: &WireCx,
) -> Result<(), Full> {
    w.write_bits(version.into(), 8)?;
    w.write_bits(EVENT_OVERFLOW.into(), 8)?;
    w.write_bits(event.seq.into(), 16)?;
    w.write_bits(event.item.tick.into(), 32)?;
    event.item.event.write(w, cx)
}

pub fn read_overflow<E: Wire>(bytes: &[u8], version: u8, cx: &WireCx) -> Result<Sequenced<E>, Bad> {
    let mut r = BitReader::new(bytes);
    if r.read_bits(8)? != u64::from(version) || r.read_bits(8)? != u64::from(EVENT_OVERFLOW) {
        return Err(Bad);
    }
    let seq = r.read_bits(16)? as u16;
    let tick = r.read_bits(32)? as Tick;
    let event = E::read(&mut r, cx)?;
    r.finish()?;
    Ok(Sequenced {
        seq,
        item: Timed { tick, event },
    })
}

pub type Reliable<E> = ArrayVec<Sequenced<E>, EVENT_CAPACITY>;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn overflow_on_control_fills_a_gap_before_replayed_datagram_events() {
        let mut sent = Vec::new();
        let mut ring = EventRing::default();
        for event in 0..=64u16 {
            ring.push(Timed { tick: 10, event }, |event| {
                let mut bytes = [0; 32];
                let mut writer = BitWriter::new(&mut bytes);
                write_overflow(event, 1, &mut writer, &WireCx::default())?;
                sent.push(read_overflow::<u16>(writer.finish(), 1, &WireCx::default()).unwrap());
                Ok(())
            })
            .unwrap();
        }

        let mut receiver = EventReceiver::default();
        let mut delivered = Vec::new();
        for event in ring.iter() {
            receiver.receive(event.clone(), |item| delivered.push(item.event));
        }
        assert!(delivered.is_empty());
        for event in sent {
            receiver.receive(event, |item| delivered.push(item.event));
        }
        for event in ring.iter() {
            receiver.receive(event.clone(), |item| delivered.push(item.event));
        }
        assert_eq!(delivered, (0..=64).collect::<Vec<_>>());
        ring.acknowledge(64);
        assert!(ring.iter().next().is_none());
    }
}
