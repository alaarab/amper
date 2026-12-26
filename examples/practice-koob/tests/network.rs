//! Exercise the generated records against the compiled rules and the network codec.
use amper_core::wire::{BitReader, BitWriter, Delta, Wire, WireCx};
use amper_koob::{
    Engine,
    network::{Network, check_join},
};

pub mod packets {
    include!(concat!(env!("OUT_DIR"), "/tests/packets.network.rs"));
}
pub mod single {
    include!(concat!(env!("OUT_DIR"), "/tests/single.network.rs"));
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
    let script = amper_koob::code!("tests/packets")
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
    let script = amper_koob::code!("tests/single")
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
