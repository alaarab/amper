use amper_core::wire::{Bad, BitReader, BitWriter, Full, Wire, WireCx, fuzz_codec};
use proptest::prelude::*;

fn low_mask(bits: u8) -> u64 {
    u64::MAX.checked_shr(u32::from(64 - bits)).unwrap_or(0)
}

proptest! {
    #[test]
    fn arbitrary_widths_are_lsb_first(
        values in prop::collection::vec((any::<u64>(), 0u8..=64), 1..40),
    ) {
        let mut backing = [0xff; 320];
        let mut writer = BitWriter::new(&mut backing);
        let mut expected_bits = Vec::new();
        for &(raw, width) in &values {
            writer.write_bits(raw & low_mask(width), width).unwrap();
            expected_bits.extend((0..width).map(|bit| raw & (1 << bit) != 0));
        }
        prop_assert_eq!(writer.bits(), expected_bits.len());
        for (i, bit) in expected_bits.into_iter().enumerate() {
            prop_assert_eq!(writer.as_bytes()[i / 8] & (1 << (i % 8)) != 0, bit);
        }
        let mut reader = BitReader::new(writer.finish());
        for (raw, width) in values {
            prop_assert_eq!(reader.read_bits(width), Ok(raw & low_mask(width)));
        }
        prop_assert_eq!(reader.finish(), Ok(()));
    }

    #[test]
    fn signed_values_are_sign_extended(
        prefix in 0u8..8, raw in any::<i64>(), width in 1u8..=64,
    ) {
        let value = (raw << (64 - width)) >> (64 - width);
        let mut storage = [0; 9];
        let mut w = BitWriter::new(&mut storage);
        w.write_bits(0, prefix).unwrap();
        w.write_signed(value, width).unwrap();
        let mut r = BitReader::new(w.finish());
        r.read_bits(prefix).unwrap();
        prop_assert_eq!(r.read_signed(width), Ok(value));
        prop_assert_eq!(r.finish(), Ok(()));
    }

    #[test]
    fn var_classes_choose_the_smallest_fitting_payload(
        raw in any::<u32>(), class in 0usize..4,
        a in 0u8..=8, b in 9u8..=16, c in 17u8..=24,
    ) {
        let widths = [a, b, c, 32];
        let value = raw & low_mask(widths[class]) as u32;
        let expected = widths.iter().position(|&w| u64::from(value) <= low_mask(w)).unwrap();
        let mut bytes = [0; 5];
        let mut w = BitWriter::new(&mut bytes);
        w.write_var(value, a, b, c, 32).unwrap();
        prop_assert_eq!(w.bits(), 2 + usize::from(widths[expected]));
        prop_assert_eq!(w.as_bytes()[0] & 3, expected as u8);
        let mut r = BitReader::new(w.finish());
        prop_assert_eq!(r.read_var(a, b, c, 32), Ok(value));
        prop_assert_eq!(r.finish(), Ok(()));
    }

    #[test]
    fn relative_values_use_zigzag_and_fall_back_to_the_absolute_value(
        value in any::<i16>(), base in any::<i16>(), nearby in any::<bool>(),
    ) {
        let base = if nearby { value.saturating_add(base % 500) } else { base };
        let value = i64::from(value);
        let base = i64::from(base);
        let delta = value - base;
        let zigzag = if delta < 0 { -2 * delta - 1 } else { 2 * delta } as u64;
        let class = [4, 8, 12].iter().position(|&bits| zigzag <= low_mask(bits)).unwrap_or(3);
        let mut bytes = [0; 3];
        let mut w = BitWriter::new(&mut bytes);
        w.write_var_delta(value, base, 4, 8, 12, 16, true).unwrap();
        prop_assert_eq!(w.as_bytes()[0] & 3, class as u8);
        let mut r = BitReader::new(w.finish());
        prop_assert_eq!(r.read_var_delta(base, 4, 8, 12, 16, true), Ok(value));
        prop_assert_eq!(r.finish(), Ok(()));
    }

    #[test]
    fn ticks_round_trip_across_wrap_or_an_absolute_jump(
        base in any::<u32>(), relative in -2048i32..2048, absolute in any::<u32>(),
        wrap in any::<bool>(),
    ) {
        let value = if wrap { base.wrapping_add_signed(relative) } else { absolute };
        let mut bytes = [0; 5];
        let mut w = BitWriter::new(&mut bytes);
        w.write_tick(value, base).unwrap();
        let delta = value.wrapping_sub(base) as i32;
        prop_assert_eq!(w.as_bytes()[0] & 3 == 3, !(-2048..2048).contains(&delta));
        let mut r = BitReader::new(w.finish());
        prop_assert_eq!(r.read_tick(base), Ok(value));
        prop_assert_eq!(r.finish(), Ok(()));
    }

    #[test]
    fn xor_round_trips_all_float_patterns(base in any::<u32>(), xor in 1u32..=u32::MAX) {
        xor_pair(base, base ^ xor);
    }

    #[test]
    fn stream_appends_at_any_alignment(
        data in prop::collection::vec(any::<u8>(), 1..25), prefix in 0u8..8, trim in 0usize..8,
    ) {
        let bits = data.len() * 8 - trim;
        let mut storage = [0xff; 25];
        let mut w = BitWriter::new(&mut storage);
        w.write_bits(low_mask(prefix), prefix).unwrap();
        w.write_stream(&data, bits).unwrap();
        prop_assert_eq!(w.bits(), usize::from(prefix) + bits);
        let mut r = BitReader::new(w.finish());
        prop_assert_eq!(r.read_bits(prefix), Ok(low_mask(prefix)));
        for (i, byte) in data.into_iter().enumerate() {
            let width = (bits - i * 8).min(8) as u8;
            prop_assert_eq!(r.read_bits(width), Ok(u64::from(byte) & low_mask(width)));
        }
        prop_assert_eq!(r.finish(), Ok(()));
    }

    #[test]
    fn scalar_trait_encodings_round_trip(v in (any::<u64>(), any::<i64>(), any::<bool>(), any::<u32>())) {
        let mut bytes = [0; 21];
        let mut w = BitWriter::new(&mut bytes);
        let cx = WireCx::default();
        v.0.write(&mut w, &cx).unwrap();
        v.1.write(&mut w, &cx).unwrap();
        v.2.write(&mut w, &cx).unwrap();
        f32::from_bits(v.3).write(&mut w, &cx).unwrap();
        let mut r = BitReader::new(w.finish());
        prop_assert_eq!(u64::read(&mut r, &cx), Ok(v.0));
        prop_assert_eq!(i64::read(&mut r, &cx), Ok(v.1));
        prop_assert_eq!(bool::read(&mut r, &cx), Ok(v.2));
        prop_assert_eq!(f32::read(&mut r, &cx).map(f32::to_bits), Ok(v.3));
        prop_assert_eq!(r.finish(), Ok(()));
    }
}

fn xor_pair(base: u32, current: u32) {
    let base = f32::from_bits(base);
    let current = f32::from_bits(current);
    let mut bytes = [0xff; 5];
    let mut w = BitWriter::new(&mut bytes);
    w.write_f32_xor(current, base).unwrap();
    let leading = (base.to_bits() ^ current.to_bits()).leading_zeros() as u8;
    assert_eq!(w.bits(), usize::from(36 - leading));
    assert_eq!(w.as_bytes()[0] & 31, leading);
    let mut r = BitReader::new(w.finish());
    assert_eq!(r.read_f32_xor(base).unwrap().to_bits(), current.to_bits());
    assert_eq!(r.finish(), Ok(()));
}

#[test]
fn xor_preserves_signed_zero_and_subnormals_in_both_directions() {
    let cases = [
        (0, 0x8000_0000),
        (0, 1),
        (1, 0x807f_ffff),
        (0x007f_ffff, 0x0080_0000),
        (0x7fa0_0001, 0xffc0_0020),
    ];
    for (a, b) in cases {
        xor_pair(a, b);
        xor_pair(b, a);
    }
}

#[test]
fn rewind_clears_padding_and_failed_writes_are_atomic() {
    let mut bytes = [0xff; 2];
    let mut w = BitWriter::new(&mut bytes);
    w.write_bits(3, 2).unwrap();
    let mark = w.mark();
    w.write_bits(0x3fff, 14).unwrap();
    assert_eq!(w.write_bool(true), Err(Full));
    assert_eq!(w.as_bytes(), &[0xff, 0xff]);
    w.rewind(mark);
    assert_eq!(w.as_bytes(), &[3]);
    assert_eq!(w.write_bits(8, 3), Err(Full));
    assert_eq!(w.write_signed(-5, 3), Err(Full));
    assert_eq!(w.write_bits(0, 65), Err(Full));
    assert_eq!(w.write_stream(&[0], 9), Err(Full));
    assert_eq!(w.write_f32_xor(-0.0, -0.0), Err(Full));
    assert_eq!(w.bits(), mark);
    w.write_bits(0b11010, 5).unwrap();
    assert_eq!(w.finish(), &[0b1101011]);
}

#[test]
fn rejects_extra_data_padding_and_malformed_classes() {
    for (bytes, finish_result) in [
        (&[0b0000_0011][..], Ok(())),
        (&[0b0000_1011][..], Err(Bad)),
        (&[0b0000_0011, 0][..], Err(Bad)),
    ] {
        let mut r = BitReader::new(bytes);
        assert_eq!(r.read_bits(2), Ok(3));
        assert_eq!(r.finish(), finish_result);
    }
    let mut r = BitReader::new(&[0b0000_0001, 0]); // Class 1 for a zero payload.
    assert_eq!(r.read_var(4, 8, 12, 24), Err(Bad));
    let mut r = BitReader::new(&[0b0000_0100]); // Class 0, zigzag(-1), unsigned base zero.
    assert_eq!(r.read_var_delta(0, 4, 8, 12, 16, false), Err(Bad));
    let mut r = BitReader::new(&[0]);
    assert_eq!(r.read_bits(9), Err(Bad));
    assert_eq!(r.read_bits(65), Err(Bad));
    assert_eq!(r.bits(), 0);
}

#[test]
fn deterministic_fuzz_smoke() {
    assert_eq!(fuzz_codec(0x5eed, 4096), Ok(()));
}
