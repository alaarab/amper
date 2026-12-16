use super::{Bad, BitReader, BitWriter, Delta, Full, WireCx};
use crate::{Rng, Vec2};

type Sample = (Option<(u32, Vec2)>, [i16; 4]);
const CX: WireCx = WireCx {
    id_bits: 12,
    pos_bits: [16, 14],
};

fn random_sample(rng: &mut Rng) -> Sample {
    let key = rng.next_u32();
    let point = Vec2::new(
        f32::from_bits(rng.next_u32()),
        f32::from_bits(rng.next_u32()),
    );
    (
        (!key.is_multiple_of(4)).then_some((key, point)),
        core::array::from_fn(|_| rng.next_u32() as i16),
    )
}

fn encode(
    base: &Sample,
    value: &Sample,
    ticks: (u32, u32),
    net_id: u32,
    w: &mut BitWriter<'_>,
) -> Result<(), Full> {
    value.write_change(base, w, &CX)?;
    w.write_tick(ticks.1, ticks.0)?;
    w.write_var(net_id, 12, 16, 24, 32)
}

fn decode(base: &Sample, base_tick: u32, bytes: &[u8]) -> Result<(Sample, u32, u32), Bad> {
    let mut r = BitReader::new(bytes);
    let value = Sample::read_change(base, &mut r, &CX)?;
    let tick = r.read_tick(base_tick)?;
    let net_id = r.read_var(12, 16, 24, 32)?;
    r.finish()?;
    Ok((value, tick, net_id))
}

/// Runs deterministic baseline round trips and exercises the same decoder on
/// arbitrary bytes, bit flips and strict truncations. Errors carry the seed and case.
pub fn fuzz_codec(seed: u64, iterations: usize) -> Result<(), String> {
    let mut rng = Rng::new(seed, 1);
    let mut baselines = core::array::from_fn::<_, 32, _>(|_| random_sample(&mut rng));
    let mut packet = [0; 128];
    let mut garbage = [0; 128];
    for case in 0..iterations {
        let slot = rng.below(baselines.len() as u32) as usize;
        let base = &baselines[slot];
        let value = if case.is_multiple_of(4) {
            *base
        } else {
            random_sample(&mut rng)
        };
        let base_tick = rng.next_u32() & 0xff_ffff;
        let tick = if case.is_multiple_of(2) {
            base_tick.wrapping_add_signed(i32::from(rng.next_u32() as i8))
        } else {
            rng.next_u32() & 0xff_ffff
        };
        let net_id = rng.next_u32() >> ((case % 4) * 8);
        let fail = |reason: &str| format!("codec seed {seed}, case {case}: {reason}");
        let mut w = BitWriter::new(&mut packet);
        encode(base, &value, (base_tick, tick), net_id, &mut w)
            .map_err(|_| fail("encode failed"))?;
        let bytes = w.finish();

        let (out, out_tick, out_id) =
            decode(base, base_tick, bytes).map_err(|_| fail("valid packet rejected"))?;
        if !out.same(&value) || out_tick != tick || out_id != net_id {
            return Err(fail("round trip changed the value"));
        }

        let truncated = rng.below(bytes.len() as u32) as usize;
        if decode(base, base_tick, &bytes[..truncated]).is_ok() {
            return Err(fail("accepted a truncated packet"));
        }
        garbage[..bytes.len()].copy_from_slice(bytes);
        let flip = rng.below((bytes.len() * 8) as u32) as usize;
        garbage[flip / 8] ^= 1 << (flip % 8);
        // The changed bit may encode another valid value.
        let _ = decode(base, base_tick, &garbage[..bytes.len()]);
        let len = rng.below(garbage.len() as u32 + 1) as usize;
        for chunk in garbage[..len].chunks_mut(4) {
            let word = rng.next_u32().to_le_bytes();
            chunk.copy_from_slice(&word[..chunk.len()]);
        }
        let _ = decode(base, base_tick, &garbage[..len]);
        baselines[case % baselines.len()] = out;
    }
    Ok(())
}
