//! Exercise the generated records against the compiled rules and the network codec.
#![cfg(test)]
use amper_core::wire::{BitReader, BitWriter, Delta, Wire, WireCx};
use amper_koob::{
    Engine, Rules,
    network::{Network, check_join},
};

pub mod packets {
    include!(concat!(env!("OUT_DIR"), "/packets.network.rs"));
}
pub mod single {
    include!(concat!(env!("OUT_DIR"), "/single.network.rs"));
}

pub mod bound {
    include!(concat!(env!("OUT_DIR"), "/bound.network.rs"));
}

pub mod rules {
    include!(concat!(env!("OUT_DIR"), "/rules.network.rs"));
}

use packets::{
    Change, Mode, Packet, Point,
    values::{List, Number, Text},
};

fn round_trip<T: Wire + Delta>(base: &T, value: &T) {
    let cx = WireCx::default();
    let mut buf = [0; 4096];
    for delta in [false, true] {
        let mut writer = BitWriter::new(&mut buf);
        if delta {
            value.write_change(base, &mut writer, &cx).unwrap();
        } else {
            value.write(&mut writer, &cx).unwrap();
        }
        let read = |bytes: &[u8]| {
            let mut reader = BitReader::new(bytes);
            let out = if delta {
                T::read_change(base, &mut reader, &cx)?
            } else {
                T::read(&mut reader, &cx)?
            };
            reader.finish()?;
            Ok::<_, amper_core::wire::Bad>(out)
        };
        let bytes = writer.as_bytes();
        assert!(value.same(&read(bytes).unwrap()));
        for end in 0..bytes.len() {
            assert!(read(&bytes[..end]).is_err(), "cut at {end}");
        }
    }
}

#[test]
fn nested_records_and_case_payloads_survive_calls_and_deltas() {
    let script = amper_koob::code!("packets")
        .built()
        .script(Engine::default())
        .unwrap();
    let quick = script.quick::<Point, Point>("point").unwrap();
    let mut seed = 31_u64;
    let mut next = || {
        seed = seed.wrapping_mul(6_364_136_223_846_793_005).wrapping_add(1);
        seed
    };
    let mut base = Packet::default();
    for i in 0..256 {
        let x = match i {
            0 => -0.0,
            1 => f64::from_bits(0x7ff8_0000_0000_1234),
            2 => f64::MAX,
            3 => f64::MIN,
            _ => f64::from_bits(next()),
        };
        let point = Point {
            x: Number(x),
            count: match i {
                0 => i64::MIN,
                1 => i64::MAX,
                _ => next() as i64,
            },
            lit: next() >> 63 != 0,
            mode: [Mode::Idle, Mode::Going, Mode::Done][i % 3],
        };
        assert!(quick.call(point).unwrap().same(&point));
        let packet = Packet {
            origin: point,
            title: Text("line\0雪".into()),
            changes: List(
                (0..(i % 7 + 1))
                    .map(|j| match (i + j) % 3 {
                        0 => Change::Move(point, next() as i64),
                        1 => Change::Clear,
                        _ => Change::Labels(
                            List(vec![Text("a".into()), Text("β".into())]),
                            Number(x),
                        ),
                    })
                    .collect(),
            ),
            rows: List(vec![
                List(vec![]),
                List(vec![i64::MIN, i64::MAX, next() as i64]),
            ]),
        };
        let value = script
            .call("echo", [packet.to_koob(&script).unwrap()])
            .unwrap();
        assert!(packet.same(&Packet::from_koob(value).unwrap()));
        round_trip(&base, &packet);
        base = packet;
    }
}

#[test]
fn single_precision_keeps_signed_zero_and_nan_bits_on_the_wire() {
    let script = amper_koob::code!("single")
        .built()
        .script(Engine::default())
        .unwrap();
    let quick = script
        .quick::<single::Sample, single::Sample>("echo")
        .unwrap();
    for value in [f32::MIN, f32::MAX, -0.0, f32::from_bits(0x7fc0_1234)] {
        let sample = single::Sample { value };
        round_trip(&single::Sample::default(), &sample);
        assert_eq!(quick.call(sample).unwrap().value.to_bits(), value.to_bits());
    }
}

#[test]
fn invalid_tags_counts_text_and_oversize_values_fail() {
    let cx = WireCx::default();
    assert!(Change::read(&mut BitReader::new(&[3]), &cx).is_err());
    assert!(Mode::read_change(&Mode::Idle, &mut BitReader::new(&[3]), &cx).is_err());
    assert!(List::<i64>::read(&mut BitReader::new(&[65]), &cx).is_err());
    assert!(Text::read(&mut BitReader::new(&[1, 254, 1]), &cx).is_err());
    let mut buf = [0; 1024];
    let mut w = BitWriter::new(&mut buf);
    assert!(List(vec![1i64; 65]).write(&mut w, &cx).is_err());
    assert!(Text("x".repeat(257)).write(&mut w, &cx).is_err());
    round_trip(&List::default(), &List(vec![1i64; 64]));
    round_trip(&Text::default(), &Text("β".repeat(128)));
}

#[test]
fn a_join_must_match_the_whole_fingerprint() {
    let id = packets::COMPATIBILITY;
    check_join(id, &id.to_le_bytes()).unwrap();
    assert!(check_join(id, &single::COMPATIBILITY.to_le_bytes()).is_err());
    assert!(check_join(id, &(id ^ (1 << 60)).to_le_bytes()).is_err());
    assert!(check_join(id, &[]).is_err());
}

#[derive(Clone, Copy, Debug, PartialEq)]
struct By {
    x: i8,
}
#[derive(Clone, Copy, Debug, PartialEq)]
struct Held {
    by: By,
    aim: i16,
}
/// None of the three has a `Default`, so nothing can take the place of a lost field.
#[derive(Clone, Copy, Debug, PartialEq)]
struct Whole {
    held: Held,
    press: u8,
}

#[test]
fn a_bound_record_comes_back_whole_from_its_nested_ones() {
    let whole = Whole {
        held: Held {
            by: By { x: i8::MIN },
            aim: i16::MAX,
        },
        press: 255,
    };
    let order = bound::Order::from(whole);
    assert_eq!((order.moveX, order.press, order.aim), (-128, 255, 32767));
    assert_eq!(Whole::try_from(order), Ok(whole));
    let wide = bound::Order {
        moveX: 128,
        ..order
    };
    let error = "Order.moveX out of range".to_string();
    assert_eq!(Whole::try_from(wide), Err(error));
}

#[test]
fn a_case_can_have_a_name_that_the_generated_code_uses() {
    use bound::Word;
    let words = [
        Word::None,
        Word::base,
        Word::Some(bound::values::Text("a".into())),
        Word::v0(-1),
    ];
    assert_eq!(Word::default(), Word::None);
    for before in &words {
        words.iter().for_each(|word| round_trip(before, word));
    }
}

/// `amper.koob` isn't in Git, so a fresh checkout only builds if `Network::rules` writes it.
#[test]
fn rules_with_the_types_of_amper_give_network_types() {
    let world = Rules::open(amper_koob::code!("rules").built()).unwrap();
    let last = rules::Move::from_koob(world.world().get("last").unwrap()).unwrap();
    assert_eq!(last, rules::Move::default());
}

/// Whatever arrives gives an error or a value within the limits that the rules can take.
#[test]
fn hostile_packets_never_panic() {
    let script = amper_koob::code!("packets")
        .built()
        .script(Engine::default())
        .unwrap();
    let cx = WireCx::default();
    let mut seed = 99_u64;
    let mut below = |n: usize| {
        seed ^= seed << 13;
        seed ^= seed >> 7;
        seed ^= seed << 17;
        (seed % n as u64) as usize
    };
    let point = Point {
        x: Number(1.5),
        count: 3,
        lit: true,
        mode: Mode::Done,
    };
    let real = Packet {
        title: Text("title".into()),
        origin: point,
        changes: List(vec![
            Change::Move(point, 1),
            Change::Clear,
            Change::Labels(List(vec![Text("x".into())]), Number(2.)),
        ]),
        rows: List(vec![List(vec![1, 2]), List(vec![])]),
    };
    // The next packet changes one item, keeps one, and has more of them.
    let mut next = real.clone();
    next.changes.0[0] = Change::Move(point, 2);
    next.changes.0.push(Change::Clear);
    next.rows.0[1].0.push(3);
    let empty = Packet::default();
    // A whole one, a change from an empty one, and a change from a full one.
    let bases = [None, Some(&empty), Some(&real)];
    let mut buf = [0; 4096];
    let sent = bases.map(|base| {
        let mut writer = BitWriter::new(&mut buf);
        match base {
            Some(base) => next.write_change(base, &mut writer, &cx).unwrap(),
            None => next.write(&mut writer, &cx).unwrap(),
        }
        writer.as_bytes().to_vec()
    });
    let (mut taken, mut refused) = ([0; 3], [0; 3]);
    for i in 0..60_000 {
        let way = i / 3 % 3;
        let bytes = match i % 3 {
            // Random bytes, and bytes that make long counts or many zeros.
            0 => (0..below(1200)).map(|_| below(256) as u8).collect(),
            1 => (0..below(1200))
                .map(|_| [0, 255, 64, 1][below(4)])
                .collect(),
            // A real packet with up to three wrong bits.
            _ => {
                let mut bytes = sent[way].clone();
                for _ in 0..=below(3) {
                    let at = below(bytes.len());
                    bytes[at] ^= 1 << below(8);
                }
                bytes
            }
        };
        let mut reader = BitReader::new(&bytes);
        let packet = match bases[way] {
            Some(base) => Packet::read_change(base, &mut reader, &cx),
            None => Packet::read(&mut reader, &cx),
        };
        let Ok(packet) = packet else {
            refused[way] += 1;
            continue;
        };
        taken[way] += 1;
        assert!(packet.title.0.len() <= 256 && packet.changes.0.len() <= 64);
        assert!(packet.rows.0.len() <= 64 && packet.rows.0.iter().all(|r| r.0.len() <= 64));
        if taken[way] % 8 == 0 {
            let value = packet.to_koob(&script).unwrap();
            let back = script.call("echo", [value]).unwrap();
            assert!(packet.same(&Packet::from_koob(back).unwrap()));
        }
    }
    let enough = |counts: [i32; 3]| counts.iter().all(|&count| count > 1000);
    assert!(enough(taken) && enough(refused), "{taken:?} {refused:?}");
}

/// Counts the memory that this thread asks for.
mod memory {
    use std::{
        alloc::{GlobalAlloc, Layout, System},
        cell::Cell,
    };

    thread_local!(static ASKED: Cell<usize> = const { Cell::new(0) });
    struct Counting;

    // SAFETY: every call goes on to System as it is. The rest of the trait uses these two.
    #[allow(unsafe_code)]
    unsafe impl GlobalAlloc for Counting {
        unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
            let _ = ASKED.try_with(|asked| asked.set(asked.get() + layout.size()));
            // SAFETY: the caller's layout is valid.
            unsafe { System.alloc(layout) }
        }
        unsafe fn dealloc(&self, at: *mut u8, layout: Layout) {
            // SAFETY: this came from System with the same layout.
            unsafe { System.dealloc(at, layout) }
        }
    }
    #[global_allocator]
    static COUNTING: Counting = Counting;

    pub fn asked(during: impl FnOnce()) -> usize {
        let before = ASKED.get();
        during();
        ASKED.get() - before
    }
}

/// A count is only believed as far as there is something behind it.
#[test]
fn a_claimed_length_takes_no_memory() {
    let cx = WireCx::default();
    let empty = |read: &dyn Fn(&mut BitReader<'_>) -> bool, bytes: &[u8]| {
        let asked = memory::asked(|| assert!(read(&mut BitReader::new(bytes)), "{bytes:?}"));
        assert_eq!(asked, 0, "{bytes:?}");
    };
    // 64 items are allowed, 127 is the most that the count can say. For a text it is 256 and 511.
    for count in [64, 127] {
        empty(&|r| List::<i64>::read(r, &cx).is_err(), &[count]);
        empty(&|r| List::<List<i64>>::read(r, &cx).is_err(), &[count]);
        empty(
            &|r| List::<i64>::read_change(&List::default(), r, &cx).is_err(),
            &[count],
        );
    }
    for count in [[0, 1], [255, 1]] {
        empty(&|r| Text::read(r, &cx).is_err(), &count);
    }
    // The counter does count.
    assert!(memory::asked(|| drop(vec![0_u8; 100])) >= 100);
}

#[test]
fn bytes_behind_a_packet_are_refused() {
    let cx = WireCx::default();
    let mut buf = [0; 1024];
    let mut writer = BitWriter::new(&mut buf);
    Packet::default().write(&mut writer, &cx).unwrap();
    let mut bytes = writer.as_bytes().to_vec();
    bytes.push(0);
    let mut reader = BitReader::new(&bytes);
    Packet::read(&mut reader, &cx).unwrap();
    assert!(reader.finish().is_err());
}
