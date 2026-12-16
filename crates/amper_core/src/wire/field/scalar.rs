//! Numeric field encodings and typed identifier conversions.
use super::{DeltaField, WireField, delta_impl, wire_impl};
use crate::Vec2;
use crate::wire::bits::mask;
use crate::wire::{Bad, BitReader, BitWriter, Delta, Full, Wire, WireCx, schema_fold};
use core::marker::PhantomData;

/// Packs an integer in exactly `N` bits using the integer type’s signedness.
pub struct Bits<const N: u8>;
/// Uses ordered bit widths `A`, `B`, `C` for compact payloads and `ABS` bits for the absolute fallback.
pub struct Var<const A: u8, const B: u8, const C: u8, const ABS: u8>;
/// Encodes a u16 coordinate at the negotiated width for axis zero or one. Deltas use variable-width
/// differences and fall back to that absolute width.
pub struct Pos<const AXIS: usize>;
/// Encodes two u16 coordinates at their respective axis widths. Deltas mark which coordinates
/// changed and use `Pos` deltas for those coordinates only.
pub struct PosPair;
/// Encodes a full 32-bit simulation tick or a wrapping difference for updates.
pub struct Tick;
/// Preserves raw f32 bits and compresses changes by XOR with the baseline.
pub struct Xor;
/// Packs a network identifier using a 12, 16, 24 or 32 bit payload.
pub struct NetId;
/// Packs a typed definition identifier via `R` using the negotiated ID width.
pub struct DefId<R>(PhantomData<R>);

/// Converts a game’s definition identifiers to and from their unsigned 16-bit representation.
pub trait IdRepr<T> {
    /// Extracts the numeric ID to be packed into the negotiated field.
    fn raw(value: &T) -> u16;
    /// Rebuilds the typed identifier from its decoded numeric ID.
    fn from_raw(value: u16) -> T;
}

impl IdRepr<u16> for () {
    fn raw(value: &u16) -> u16 {
        *value
    }

    fn from_raw(value: u16) -> u16 {
        value
    }
}

trait Int: Copy + Default + Eq {
    const WIDTH: u8;
    const SIGNED: bool;

    fn from_number(value: i128) -> Result<Self, Bad>;
    fn number(self) -> i128;
}

macro_rules! integer {
    ($ty:ty, $signed:expr) => {
        impl Int for $ty {
            const WIDTH: u8 = <$ty>::BITS as u8;
            const SIGNED: bool = $signed;

            #[inline]
            fn from_number(value: i128) -> Result<Self, Bad> {
                Self::try_from(value).map_err(|_| Bad)
            }

            #[inline]
            fn number(self) -> i128 {
                i128::from(self)
            }
        }

        wire_impl!([] $ty => Bits<{ <$ty>::BITS as u8 }>);
        delta_impl!([] $ty => Bits<{ <$ty>::BITS as u8 }>);
    };
}

integer!(u8, false);
integer!(u16, false);
integer!(u32, false);
integer!(u64, false);
integer!(i8, true);
integer!(i16, true);
integer!(i32, true);
integer!(i64, true);

#[inline]
fn write_int<T: Int>(value: T, width: u8, w: &mut BitWriter<'_>) -> Result<(), Full> {
    if width > T::WIDTH {
        return Err(Full);
    }
    if T::SIGNED {
        w.write_signed(value.number() as i64, width)
    } else {
        w.write_bits(value.number() as u64, width)
    }
}

#[inline]
fn read_int<T: Int>(width: u8, r: &mut BitReader<'_>) -> Result<T, Bad> {
    if width > T::WIDTH {
        return Err(Bad);
    }
    let value = if T::SIGNED {
        i128::from(r.read_signed(width)?)
    } else {
        i128::from(r.read_bits(width)?)
    };
    T::from_number(value)
}

macro_rules! absolute_delta {
    ([$($generics:tt)*] $codec:ty, $ty:ty) => {
        impl<$($generics)*> DeltaField<$ty> for $codec {
            const SCHEMA: u64 = <$codec as WireField<$ty>>::SCHEMA;

            #[inline]
            fn same(value: &$ty, base: &$ty) -> bool { value == base }

            #[inline]
            fn write(value: &$ty, _: &$ty, w: &mut BitWriter<'_>, cx: &WireCx) -> Result<(), Full> {
                Self::write_new(value, w, cx)
            }

            #[inline]
            fn read(_: &$ty, r: &mut BitReader<'_>, cx: &WireCx) -> Result<$ty, Bad> {
                Self::read_new(r, cx)
            }

            #[inline]
            fn write_new(value: &$ty, w: &mut BitWriter<'_>, cx: &WireCx) -> Result<(), Full> {
                <Self as WireField<$ty>>::write(value, w, cx)
            }

            #[inline]
            fn read_new(r: &mut BitReader<'_>, cx: &WireCx) -> Result<$ty, Bad> {
                <Self as WireField<$ty>>::read(r, cx)
            }
        }
    };
}

impl<T: Int, const N: u8> WireField<T> for Bits<N> {
    const SCHEMA: u64 = schema_fold(&[1, T::WIDTH as u64, T::SIGNED as u64, N as u64]);

    #[inline]
    fn write(value: &T, w: &mut BitWriter<'_>, _: &WireCx) -> Result<(), Full> {
        write_int(*value, N, w)
    }

    #[inline]
    fn read(r: &mut BitReader<'_>, _: &WireCx) -> Result<T, Bad> {
        read_int(N, r)
    }
}
absolute_delta!([T: Int, const N: u8] Bits<N>, T);

struct Bool;

impl WireField<bool> for Bool {
    const SCHEMA: u64 = schema_fold(&[2]);

    #[inline]
    fn write(value: &bool, w: &mut BitWriter<'_>, _: &WireCx) -> Result<(), Full> {
        w.write_bool(*value)
    }

    #[inline]
    fn read(r: &mut BitReader<'_>, _: &WireCx) -> Result<bool, Bad> {
        r.read_bool()
    }
}

impl DeltaField<bool> for Bool {
    const SCHEMA: u64 = schema_fold(&[2, 1]);

    #[inline]
    fn same(value: &bool, base: &bool) -> bool {
        value == base
    }

    #[inline]
    fn write(_: &bool, _: &bool, _: &mut BitWriter<'_>, _: &WireCx) -> Result<(), Full> {
        Ok(())
    }

    #[inline]
    fn read(base: &bool, _: &mut BitReader<'_>, _: &WireCx) -> Result<bool, Bad> {
        Ok(!base)
    }

    #[inline]
    fn write_new(value: &bool, w: &mut BitWriter<'_>, cx: &WireCx) -> Result<(), Full> {
        <Self as WireField<bool>>::write(value, w, cx)
    }

    #[inline]
    fn read_new(r: &mut BitReader<'_>, cx: &WireCx) -> Result<bool, Bad> {
        <Self as WireField<bool>>::read(r, cx)
    }
}

wire_impl!([] bool => Bool);
delta_impl!([] bool => Bool);

impl<T: Int, const A: u8, const B: u8, const C: u8, const ABS: u8> WireField<T>
    for Var<A, B, C, ABS>
{
    const SCHEMA: u64 = schema_fold(&[
        3,
        0,
        T::WIDTH as u64,
        T::SIGNED as u64,
        A as u64,
        B as u64,
        C as u64,
        ABS as u64,
    ]);

    #[inline]
    fn write(value: &T, w: &mut BitWriter<'_>, _: &WireCx) -> Result<(), Full> {
        if ABS > T::WIDTH {
            return Err(Full);
        }
        if T::SIGNED {
            w.write_var_delta(value.number() as i64, 0, A, B, C, ABS, true)
        } else {
            let value = u32::try_from(value.number()).map_err(|_| Full)?;
            if u64::from(value) > mask(ABS) {
                return Err(Full);
            }
            w.write_var(value, A, B, C, ABS)
        }
    }

    #[inline]
    fn read(r: &mut BitReader<'_>, _: &WireCx) -> Result<T, Bad> {
        if ABS > T::WIDTH {
            return Err(Bad);
        }
        let value = if T::SIGNED {
            i128::from(r.read_var_delta(0, A, B, C, ABS, true)?)
        } else {
            let value = r.read_var(A, B, C, ABS)?;
            if u64::from(value) > mask(ABS) {
                return Err(Bad);
            }
            i128::from(value)
        };
        T::from_number(value)
    }
}

impl<T: Int, const A: u8, const B: u8, const C: u8, const ABS: u8> DeltaField<T>
    for Var<A, B, C, ABS>
{
    const SCHEMA: u64 = schema_fold(&[
        3,
        1,
        T::WIDTH as u64,
        T::SIGNED as u64,
        A as u64,
        B as u64,
        C as u64,
        ABS as u64,
    ]);

    #[inline]
    fn same(value: &T, base: &T) -> bool {
        value == base
    }

    #[inline]
    fn write(value: &T, base: &T, w: &mut BitWriter<'_>, _: &WireCx) -> Result<(), Full> {
        if ABS > T::WIDTH {
            return Err(Full);
        }
        let value = i64::try_from(value.number()).map_err(|_| Full)?;
        // A baseline from local state can be wider than an incoming value's absolute field.
        // In that case there is no representable relative class.
        let base = i64::try_from(base.number()).unwrap_or(i64::MAX);
        w.write_var_delta(value, base, A, B, C, ABS, T::SIGNED)
    }

    #[inline]
    fn read(base: &T, r: &mut BitReader<'_>, _: &WireCx) -> Result<T, Bad> {
        if ABS > T::WIDTH {
            return Err(Bad);
        }
        let base = i64::try_from(base.number()).unwrap_or(i64::MAX);
        T::from_number(i128::from(r.read_var_delta(
            base,
            A,
            B,
            C,
            ABS,
            T::SIGNED,
        )?))
    }

    #[inline]
    fn write_new(value: &T, w: &mut BitWriter<'_>, cx: &WireCx) -> Result<(), Full> {
        <Self as DeltaField<T>>::write(value, &T::default(), w, cx)
    }

    #[inline]
    fn read_new(r: &mut BitReader<'_>, cx: &WireCx) -> Result<T, Bad> {
        <Self as DeltaField<T>>::read(&T::default(), r, cx)
    }
}

impl<const AXIS: usize> WireField<u16> for Pos<AXIS> {
    const SCHEMA: u64 = schema_fold(&[4, AXIS as u64]);

    #[inline]
    fn write(value: &u16, w: &mut BitWriter<'_>, cx: &WireCx) -> Result<(), Full> {
        write_int(*value, *cx.pos_bits.get(AXIS).ok_or(Full)?, w)
    }

    #[inline]
    fn read(r: &mut BitReader<'_>, cx: &WireCx) -> Result<u16, Bad> {
        read_int(*cx.pos_bits.get(AXIS).ok_or(Bad)?, r)
    }
}

impl<const AXIS: usize> DeltaField<u16> for Pos<AXIS> {
    const SCHEMA: u64 = <Self as WireField<u16>>::SCHEMA;

    #[inline]
    fn same(value: &u16, base: &u16) -> bool {
        value == base
    }

    #[inline]
    fn write(value: &u16, base: &u16, w: &mut BitWriter<'_>, cx: &WireCx) -> Result<(), Full> {
        let width = *cx.pos_bits.get(AXIS).ok_or(Full)?;
        if width > 16 {
            return Err(Full);
        }
        w.write_var_delta(i64::from(*value), i64::from(*base), 6, 10, 13, width, false)
    }

    #[inline]
    fn read(base: &u16, r: &mut BitReader<'_>, cx: &WireCx) -> Result<u16, Bad> {
        let width = *cx.pos_bits.get(AXIS).ok_or(Bad)?;
        if width > 16 {
            return Err(Bad);
        }
        Ok(r.read_var_delta(i64::from(*base), 6, 10, 13, width, false)? as u16)
    }

    fn write_new(value: &u16, w: &mut BitWriter<'_>, cx: &WireCx) -> Result<(), Full> {
        <Self as DeltaField<u16>>::write(value, &0, w, cx)
    }

    fn read_new(r: &mut BitReader<'_>, cx: &WireCx) -> Result<u16, Bad> {
        <Self as DeltaField<u16>>::read(&0, r, cx)
    }
}

impl WireField<u32> for Tick {
    const SCHEMA: u64 = schema_fold(&[5, 32]);

    #[inline]
    fn write(value: &u32, w: &mut BitWriter<'_>, _: &WireCx) -> Result<(), Full> {
        w.write_bits(u64::from(*value), 32)
    }

    #[inline]
    fn read(r: &mut BitReader<'_>, _: &WireCx) -> Result<u32, Bad> {
        Ok(r.read_bits(32)? as u32)
    }
}

impl DeltaField<u32> for Tick {
    const SCHEMA: u64 = schema_fold(&[5, 4, 8, 12, 32]);

    #[inline]
    fn same(value: &u32, base: &u32) -> bool {
        value == base
    }

    #[inline]
    fn write(value: &u32, base: &u32, w: &mut BitWriter<'_>, _: &WireCx) -> Result<(), Full> {
        w.write_tick(*value, *base)
    }

    #[inline]
    fn read(base: &u32, r: &mut BitReader<'_>, _: &WireCx) -> Result<u32, Bad> {
        r.read_tick(*base)
    }

    #[inline]
    fn write_new(value: &u32, w: &mut BitWriter<'_>, _: &WireCx) -> Result<(), Full> {
        w.write_tick(*value, 0)
    }

    #[inline]
    fn read_new(r: &mut BitReader<'_>, _: &WireCx) -> Result<u32, Bad> {
        r.read_tick(0)
    }
}

impl WireField<u32> for NetId {
    const SCHEMA: u64 = schema_fold(&[6, 12, 16, 24, 32]);

    #[inline]
    fn write(value: &u32, w: &mut BitWriter<'_>, _: &WireCx) -> Result<(), Full> {
        w.write_var(*value, 12, 16, 24, 32)
    }

    #[inline]
    fn read(r: &mut BitReader<'_>, _: &WireCx) -> Result<u32, Bad> {
        r.read_var(12, 16, 24, 32)
    }
}
absolute_delta!([] NetId, u32);

impl<T, R: IdRepr<T>> WireField<T> for DefId<R> {
    const SCHEMA: u64 = schema_fold(&[7]);

    #[inline]
    fn write(value: &T, w: &mut BitWriter<'_>, cx: &WireCx) -> Result<(), Full> {
        write_int(R::raw(value), cx.id_bits, w)
    }

    #[inline]
    fn read(r: &mut BitReader<'_>, cx: &WireCx) -> Result<T, Bad> {
        Ok(R::from_raw(read_int(cx.id_bits, r)?))
    }
}
absolute_delta!([T: PartialEq, R: IdRepr<T>] DefId<R>, T);

impl WireField<f32> for Xor {
    const SCHEMA: u64 = schema_fold(&[8, 32]);

    #[inline]
    fn write(value: &f32, w: &mut BitWriter<'_>, _: &WireCx) -> Result<(), Full> {
        w.write_bits(u64::from(value.to_bits()), 32)
    }

    #[inline]
    fn read(r: &mut BitReader<'_>, _: &WireCx) -> Result<f32, Bad> {
        Ok(f32::from_bits(r.read_bits(32)? as u32))
    }
}

impl DeltaField<f32> for Xor {
    const SCHEMA: u64 = schema_fold(&[8, 5, 31]);

    #[inline]
    fn same(value: &f32, base: &f32) -> bool {
        value.to_bits() == base.to_bits()
    }

    #[inline]
    fn write(value: &f32, base: &f32, w: &mut BitWriter<'_>, _: &WireCx) -> Result<(), Full> {
        w.write_f32_xor(*value, *base)
    }

    #[inline]
    fn read(base: &f32, r: &mut BitReader<'_>, _: &WireCx) -> Result<f32, Bad> {
        r.read_f32_xor(*base)
    }

    #[inline]
    fn write_new(value: &f32, w: &mut BitWriter<'_>, _: &WireCx) -> Result<(), Full> {
        let changed = value.to_bits() != 0;
        w.write_bool(changed)?;
        if changed {
            w.write_f32_xor(*value, 0.0)?;
        }
        Ok(())
    }

    #[inline]
    fn read_new(r: &mut BitReader<'_>, _: &WireCx) -> Result<f32, Bad> {
        if r.read_bool()? {
            r.read_f32_xor(0.0)
        } else {
            Ok(0.0)
        }
    }
}

wire_impl!([] f32 => Xor);
delta_impl!([] f32 => Xor);

impl WireField<Vec2> for Xor {
    const SCHEMA: u64 = schema_fold(&[9, <Xor as WireField<f32>>::SCHEMA]);

    #[inline]
    fn write(value: &Vec2, w: &mut BitWriter<'_>, cx: &WireCx) -> Result<(), Full> {
        <Xor as WireField<f32>>::write(&value.x, w, cx)?;
        <Xor as WireField<f32>>::write(&value.y, w, cx)
    }

    #[inline]
    fn read(r: &mut BitReader<'_>, cx: &WireCx) -> Result<Vec2, Bad> {
        Ok(Vec2::new(
            <Xor as WireField<f32>>::read(r, cx)?,
            <Xor as WireField<f32>>::read(r, cx)?,
        ))
    }
}

impl DeltaField<Vec2> for Xor {
    const SCHEMA: u64 = schema_fold(&[9, <Xor as DeltaField<f32>>::SCHEMA]);

    #[inline]
    fn same(value: &Vec2, base: &Vec2) -> bool {
        <Xor as DeltaField<f32>>::same(&value.x, &base.x)
            && <Xor as DeltaField<f32>>::same(&value.y, &base.y)
    }

    #[inline]
    fn write(value: &Vec2, base: &Vec2, w: &mut BitWriter<'_>, cx: &WireCx) -> Result<(), Full> {
        <super::Pair<Xor, Xor> as DeltaField<_>>::write(
            &(value.x, value.y),
            &(base.x, base.y),
            w,
            cx,
        )
    }

    #[inline]
    fn read(base: &Vec2, r: &mut BitReader<'_>, cx: &WireCx) -> Result<Vec2, Bad> {
        let (x, y) = <super::Pair<Xor, Xor> as DeltaField<_>>::read(&(base.x, base.y), r, cx)?;
        Ok(Vec2::new(x, y))
    }

    #[inline]
    fn write_new(value: &Vec2, w: &mut BitWriter<'_>, cx: &WireCx) -> Result<(), Full> {
        <Self as DeltaField<Vec2>>::write(value, &Vec2::ZERO, w, cx)
    }

    #[inline]
    fn read_new(r: &mut BitReader<'_>, cx: &WireCx) -> Result<Vec2, Bad> {
        <Self as DeltaField<Vec2>>::read(&Vec2::ZERO, r, cx)
    }
}

wire_impl!([] Vec2 => Xor);
delta_impl!([] Vec2 => Xor);

type Axes = super::Pair<Pos<0>, Pos<1>>;

impl WireField<[u16; 2]> for PosPair {
    const SCHEMA: u64 = <Axes as WireField<(u16, u16)>>::SCHEMA;

    fn write(value: &[u16; 2], w: &mut BitWriter<'_>, cx: &WireCx) -> Result<(), Full> {
        <Axes as WireField<_>>::write(&(value[0], value[1]), w, cx)
    }

    fn read(r: &mut BitReader<'_>, cx: &WireCx) -> Result<[u16; 2], Bad> {
        let (x, y) = <Axes as WireField<_>>::read(r, cx)?;
        Ok([x, y])
    }
}

impl DeltaField<[u16; 2]> for PosPair {
    const SCHEMA: u64 = <Axes as DeltaField<(u16, u16)>>::SCHEMA;

    fn same(value: &[u16; 2], base: &[u16; 2]) -> bool {
        value == base
    }

    fn write(
        value: &[u16; 2],
        base: &[u16; 2],
        w: &mut BitWriter<'_>,
        cx: &WireCx,
    ) -> Result<(), Full> {
        <Axes as DeltaField<_>>::write(&(value[0], value[1]), &(base[0], base[1]), w, cx)
    }

    fn read(base: &[u16; 2], r: &mut BitReader<'_>, cx: &WireCx) -> Result<[u16; 2], Bad> {
        let (x, y) = <Axes as DeltaField<_>>::read(&(base[0], base[1]), r, cx)?;
        Ok([x, y])
    }

    fn write_new(value: &[u16; 2], w: &mut BitWriter<'_>, cx: &WireCx) -> Result<(), Full> {
        <Self as DeltaField<_>>::write(value, &[0; 2], w, cx)
    }

    fn read_new(r: &mut BitReader<'_>, cx: &WireCx) -> Result<[u16; 2], Bad> {
        <Self as DeltaField<_>>::read(&[0; 2], r, cx)
    }
}

#[test]
fn tick_fields_keep_the_full_world_clock() {
    let cx = WireCx::default();
    let mut bytes = [0; 16];
    let mut w = BitWriter::new(&mut bytes);
    let tick = (1u32 << 24) + 1;
    <Tick as WireField<u32>>::write(&tick, &mut w, &cx).unwrap();
    <Tick as DeltaField<u32>>::write_new(&tick, &mut w, &cx).unwrap();
    let mut r = BitReader::new(w.finish());
    assert_eq!(<Tick as WireField<u32>>::read(&mut r, &cx), Ok(tick));
    assert_eq!(<Tick as DeltaField<u32>>::read_new(&mut r, &cx), Ok(tick));
}
