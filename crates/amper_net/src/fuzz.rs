//! Deterministic round trips and mutation checks for the network codecs.

use crate::{
    client::input::{HELD_WINDOW, InputPacket, PRESS_WINDOW, REQUEST_WINDOW},
    event_ring::{EventRing, Sequenced, Timed, read_overflow, write_overflow},
    frame::{Cue, Entity, Frame, read_keyframe, read_snapshot, write_keyframe},
    header::{
        Ack, Echo, InputHeader, MAX_WIRE_TICK, Protocol, SnapshotFlags, SnapshotHeader,
        SpectatorFeedback,
    },
    priority::Priority,
    replicate::SequencedInput,
    slots::Slots,
    transport::MAX_DATAGRAM,
};
use amper_core::{
    Rng,
    wire::{Bad, BitReader, BitWriter, Delta, Full, WireCx},
};
use arrayvec::ArrayVec;

const PROTOCOL: Protocol = Protocol {
    version: 1,
    generation: 19,
};
const WIRE: WireCx = WireCx {
    id_bits: 12,
    pos_bits: [16, 14],
};
const UNITS: usize = 32;
const EFFECTS: usize = 8;

#[derive(Clone, Default)]
struct Actor((u32, [u32; 3]));

impl Delta for Actor {
    const SCHEMA: u64 = <(u32, [u32; 3])>::SCHEMA;

    fn same(&self, base: &Self) -> bool {
        self.0.same(&base.0)
    }

    fn write_change(
        &self,
        base: &Self,
        writer: &mut BitWriter<'_>,
        cx: &WireCx,
    ) -> Result<(), Full> {
        self.0.write_change(&base.0, writer, cx)
    }

    fn read_change(base: &Self, reader: &mut BitReader<'_>, cx: &WireCx) -> Result<Self, Bad> {
        Delta::read_change(&base.0, reader, cx).map(Self)
    }
}

impl Entity for Actor {
    fn net_id(&self) -> u32 {
        self.0.0
    }

    fn priority(&self, _: [u16; 2]) -> f32 {
        (1 + self.net_id() % 17) as f32
    }
}

type View = Frame<(u32, Option<i16>), Actor, Actor, UNITS, EFFECTS>;
type Input = InputPacket<(i16, bool), i16, u32>;

/// Successful round trips and the number of snapshots that exercised deferral.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Coverage {
    pub snapshots: usize,
    pub keyframes: usize,
    pub inputs: usize,
    pub overflows: usize,
    pub deferred_snapshots: usize,
}

pub fn fuzz_codec(seed: u64, iterations: usize) -> Result<Coverage, String> {
    let mut rng = Rng::new(seed, 1);
    let mut priority = Priority::default();
    let mut events = EventRing::default();
    let mut packet = [0; MAX_DATAGRAM];
    let mut coverage = Coverage::default();

    for case in 0..iterations {
        let fail = |reason: &str| format!("network codec seed {seed}, case {case}: {reason}");
        let tick = 256 + rng.below(MAX_WIRE_TICK - 511);
        let seq = case as u16;
        let header = SnapshotHeader {
            seq,
            base: seq.wrapping_sub(1 + rng.below(31) as u16),
            tick,
            flags: SnapshotFlags {
                finished: rng.below(2) == 0,
                waiting: rng.below(2) == 0,
                bot: rng.below(2) == 0,
            },
            margin: rng.below(64) as i8 - 32,
            substituted: rng.below(16) as u8,
            echo: (rng.below(2) == 0).then(|| Echo {
                stamp: rng.next_u32() as u16,
                held_ms: rng.next_u32() as u8,
            }),
        };
        let base_tick = tick - 1 - rng.below(256);
        let base = view(&mut rng);
        let current = view(&mut rng);
        let mut partial = View::default();
        events.clear();
        for _ in 0..rng.below(7) {
            events
                .push(
                    Timed {
                        tick: tick - rng.below(256),
                        event: rng.below(2) == 0,
                    },
                    |_| Err(Full),
                )
                .map_err(|_| fail("event setup overflow"))?;
        }
        let cues = [Cue {
            item: Timed { tick, event: true },
            priority: 1.0,
        }];
        // Keep the 200-byte checkpoint reserve while varying entity pressure.
        let budget = 220 + rng.below((MAX_DATAGRAM - 219) as u32) as usize;
        priority.clear();
        let work = priority
            .encode(
                &mut packet[..budget],
                PROTOCOL,
                header,
                base_tick,
                &base,
                &current,
                [0, 0],
                &events,
                &cues,
                &WIRE,
                &mut partial,
            )
            .map_err(|_| fail("snapshot encode failed"))?;
        let snapshot = |bytes: &[u8]| {
            read_snapshot::<_, _, _, bool, UNITS, EFFECTS>(bytes, PROTOCOL, base_tick, &base, &WIRE)
        };
        let (actual_header, actual) =
            snapshot(&packet[..work.length]).map_err(|_| fail("valid snapshot rejected"))?;
        if actual_header != header
            || !actual.view.same(&partial)
            || !actual
                .events
                .iter()
                .map(|event| (&event.seq, &event.item))
                .eq(events.iter().map(|event| (&event.seq, &event.item)))
        {
            return Err(fail("snapshot round trip mismatch"));
        }
        coverage.snapshots += 1;
        coverage.deferred_snapshots += usize::from(work.deferred != 0);
        mutate(&mut rng, &packet[..work.length], 3, 8, snapshot)
            .map_err(|_| fail("accepted truncated snapshot"))?;

        let len = write_keyframe(&mut packet, PROTOCOL.version, seq, tick, &current, &WIRE)
            .map_err(|_| fail("keyframe encode failed"))?;
        let keyframe =
            |bytes: &[u8]| read_keyframe::<_, _, _, UNITS, EFFECTS>(bytes, PROTOCOL.version, &WIRE);
        let (actual_seq, actual_tick, actual): (_, _, View) =
            keyframe(&packet[..len]).map_err(|_| fail("valid keyframe rejected"))?;
        if (actual_seq, actual_tick) != (seq, tick) || !actual.same(&current) {
            return Err(fail("keyframe round trip mismatch"));
        }
        coverage.keyframes += 1;
        mutate(&mut rng, &packet[..len], 2, 4, keyframe)
            .map_err(|_| fail("accepted truncated keyframe"))?;

        let input = input(&mut rng, seq, tick);
        let len = input
            .write(&mut packet, PROTOCOL, &WIRE)
            .map_err(|_| fail("input encode failed"))?;
        let decode_input = |bytes: &[u8]| Input::read(bytes, PROTOCOL, &WIRE);
        let actual = decode_input(&packet[..len]).map_err(|_| fail("valid input rejected"))?;
        if actual.header != input.header
            || actual.held != input.held
            || actual.presses != input.presses
            || actual.requests != input.requests
        {
            return Err(fail("input round trip mismatch"));
        }
        coverage.inputs += 1;
        mutate(&mut rng, &packet[..len], 3, 8, decode_input)
            .map_err(|_| fail("accepted truncated input packet"))?;

        let feedback = SpectatorFeedback {
            seq,
            ack: (case % 2 == 0).then_some(input.header.ack),
            focus: std::array::from_fn(|_| rng.next_u32() as u16),
        };
        let mut bytes = [0; SpectatorFeedback::BYTES];
        let len = feedback
            .write(&mut bytes, PROTOCOL)
            .map_err(|_| fail("spectator feedback encode failed"))?;
        let decode = |bytes: &[u8]| SpectatorFeedback::read(bytes, PROTOCOL);
        if decode(&bytes[..len]) != Ok(feedback) {
            return Err(fail("spectator feedback round trip mismatch"));
        }
        mutate(&mut rng, &bytes[..len], 3, 4, decode)
            .map_err(|_| fail("accepted truncated spectator feedback"))?;

        let event = Sequenced {
            seq,
            item: Timed {
                tick,
                event: rng.below(2) == 0,
            },
        };
        let mut writer = BitWriter::new(&mut packet);
        write_overflow(&event, PROTOCOL.version, &mut writer, &WIRE)
            .map_err(|_| fail("event overflow encode failed"))?;
        let bytes = writer.finish();
        let overflow = |bytes: &[u8]| read_overflow::<bool>(bytes, PROTOCOL.version, &WIRE);
        let actual = overflow(bytes).map_err(|_| fail("valid event overflow rejected"))?;
        if actual.seq != event.seq || actual.item != event.item {
            return Err(fail("event overflow round trip mismatch"));
        }
        coverage.overflows += 1;
        mutate(&mut rng, bytes, 2, 4, overflow)
            .map_err(|_| fail("accepted truncated event overflow"))?;
    }

    Ok(coverage)
}

fn view(rng: &mut Rng) -> View {
    let mut view = View {
        fixed: (
            rng.next_u32(),
            (rng.below(2) == 0).then(|| rng.next_u32() as i16),
        ),
        ..View::default()
    };
    populate(&mut view.units, rng, 1);
    populate(&mut view.effects, rng, 100);
    view
}

fn populate<const N: usize>(slots: &mut Slots<Actor, N>, rng: &mut Rng, first: u32) {
    for (index, slot) in slots.entities.iter_mut().enumerate() {
        if rng.below(5) != 0 {
            let id = first + index as u32 + 256 * rng.below(2);
            *slot = Some(Actor((id, std::array::from_fn(|_| rng.next_u32()))));
        }
    }
}

fn input(rng: &mut Rng, seq: u16, tick: u32) -> Input {
    let held: ArrayVec<_, HELD_WINDOW> = (0..1 + rng.below(HELD_WINDOW as u32))
        .map(|_| (rng.next_u32() as i16, rng.below(2) == 0))
        .collect();
    Input {
        header: InputHeader {
            seq,
            ack: Ack {
                seq: seq.wrapping_sub(1),
                bits: rng.next_u32(),
            },
            tick,
            count: held.len() as u8,
            stamp: (rng.below(2) == 0).then(|| rng.next_u32() as u16),
            sampled: rng.below(2) == 0,
        },
        held,
        presses: commands::<_, PRESS_WINDOW>(rng, seq, tick, |rng| rng.next_u32() as i16),
        requests: commands::<_, REQUEST_WINDOW>(rng, seq, tick, Rng::next_u32),
    }
}

fn commands<T, const N: usize>(
    rng: &mut Rng,
    seq: u16,
    tick: u32,
    value: impl Fn(&mut Rng) -> T,
) -> ArrayVec<SequencedInput<T>, N> {
    (0..rng.below(N as u32 + 1))
        .map(|index| SequencedInput {
            seq: seq.wrapping_add(index as u16),
            tick: tick - 255 + rng.below(511),
            value: value(rng),
        })
        .collect()
}

fn mutate<T>(
    rng: &mut Rng,
    bytes: &[u8],
    header: usize,
    flips: usize,
    decode: impl Fn(&[u8]) -> Result<T, Bad>,
) -> Result<(), Bad> {
    let truncated = rng.below(bytes.len() as u32) as usize;
    if decode(&bytes[..truncated]).is_ok() {
        return Err(Bad);
    }
    let mut buffer = [0; MAX_DATAGRAM];
    buffer[..bytes.len()].copy_from_slice(bytes);
    for _ in 0..flips {
        let index = header + rng.below((bytes.len() - header) as u32) as usize;
        let bit = 1 << rng.below(8);
        buffer[index] ^= bit;
        let _ = decode(&buffer[..bytes.len()]);
        buffer[index] ^= bit;
    }
    // Keep the dispatch tag and generation valid so random payloads reach the body.
    let length = header + rng.below((buffer.len() - header + 1) as u32) as usize;
    for chunk in buffer[header..length].chunks_mut(4) {
        chunk.copy_from_slice(&rng.next_u32().to_le_bytes()[..chunk.len()]);
    }
    let _ = decode(&buffer[..length]);
    Ok(())
}

/// Feed arbitrary bytes to every network decoder. Each must return an error,
/// never panic, for malformed input. Driven by the cargo-fuzz `net` target.
pub fn decode_untrusted(bytes: &[u8]) {
    let base = View::default();
    let _ = read_snapshot::<_, _, _, bool, UNITS, EFFECTS>(bytes, PROTOCOL, 1, &base, &WIRE);
    let _: Result<(_, _, View), _> = read_keyframe(bytes, PROTOCOL.version, &WIRE);
    let _ = Input::read(bytes, PROTOCOL, &WIRE);
    let _ = read_overflow::<bool>(bytes, PROTOCOL.version, &WIRE);
    let _ = SpectatorFeedback::read(bytes, PROTOCOL);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fuzz_cases_round_trip_network_messages_and_defer_entities() {
        let cases = 256;
        let report = fuzz_codec(7, cases).unwrap();
        assert_eq!(
            [
                report.snapshots,
                report.keyframes,
                report.inputs,
                report.overflows
            ],
            [cases; 4]
        );
        assert!((1..cases).contains(&report.deferred_snapshots));
    }
}
