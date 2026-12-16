//! Field codecs for optional values, grouped fields and bounded sequences.
use super::{DeltaField, Plain, WireField, delta_impl, wire_impl};
use crate::wire::{Bad, BitReader, BitWriter, Delta, Full, Wire, WireCx, schema_fold};
use core::marker::PhantomData;

/// Encodes an optional value with a presence bit and element codec `E`.
pub struct Maybe<E>(PhantomData<E>);
/// Encodes fixed-length arrays with codec `E` and masks changed elements for deltas.
pub struct Array<E>(PhantomData<E>);
/// Encodes a two-element tuple with separate field codecs and a two-bit change mask for updates.
pub struct Pair<A, B>(PhantomData<(A, B)>);
/// Encodes a length and up to `N` values of type `T` using element codec `E`.
pub struct List<T, E, const N: usize>(PhantomData<(T, E)>);
/// Encodes UTF-8 text with a length prefix and a limit of `N` bytes.
pub struct Text<const N: usize>;

fn count_bits(capacity: usize) -> u8 {
    (usize::BITS - capacity.leading_zeros()) as u8
}

fn read_count(r: &mut BitReader<'_>, capacity: usize) -> Result<usize, Bad> {
    let count = r.read_bits(count_bits(capacity))? as usize;
    (count <= capacity).then_some(count).ok_or(Bad)
}

fn write_mask(w: &mut BitWriter<'_>, changes: &[bool]) -> Result<(), Full> {
    for chunk in changes.chunks(64) {
        let mut mask = 0;
        for (i, &changed) in chunk.iter().enumerate() {
            mask |= u64::from(changed) << i;
        }
        w.write_bits(mask, chunk.len() as u8)?;
    }
    Ok(())
}

fn read_mask(r: &mut BitReader<'_>, changes: &mut [bool]) -> Result<(), Bad> {
    for chunk in changes.chunks_mut(64) {
        let mask = r.read_bits(chunk.len() as u8)?;
        for (i, changed) in chunk.iter_mut().enumerate() {
            *changed = (mask >> i) & 1 != 0;
        }
    }
    Ok(())
}

fn read_array<T, const N: usize>(
    mut read: impl FnMut(usize) -> Result<T, Bad>,
) -> Result<[T; N], Bad> {
    let mut array = [const { None }; N];
    for (i, value) in array.iter_mut().enumerate() {
        *value = Some(read(i)?);
    }
    Ok(array.map(|value| value.expect("all array elements decoded")))
}

impl<T, E: WireField<T>> WireField<Option<T>> for Maybe<E> {
    const SCHEMA: u64 = schema_fold(&[10, E::SCHEMA]);

    fn write(value: &Option<T>, w: &mut BitWriter<'_>, cx: &WireCx) -> Result<(), Full> {
        w.write_bool(value.is_some())?;
        if let Some(value) = value {
            E::write(value, w, cx)?;
        }
        Ok(())
    }

    fn read(r: &mut BitReader<'_>, cx: &WireCx) -> Result<Option<T>, Bad> {
        if r.read_bool()? {
            Ok(Some(E::read(r, cx)?))
        } else {
            Ok(None)
        }
    }
}

impl<T, E: DeltaField<T>> DeltaField<Option<T>> for Maybe<E> {
    const SCHEMA: u64 = schema_fold(&[10, E::SCHEMA]);

    fn same(value: &Option<T>, base: &Option<T>) -> bool {
        match (value, base) {
            (Some(value), Some(base)) => E::same(value, base),
            (None, None) => true,
            _ => false,
        }
    }

    fn write(
        value: &Option<T>,
        base: &Option<T>,
        w: &mut BitWriter<'_>,
        cx: &WireCx,
    ) -> Result<(), Full> {
        w.write_bool(value.is_some())?;
        if let Some(value) = value {
            if let Some(base) = base {
                E::write(value, base, w, cx)?;
            } else {
                E::write_new(value, w, cx)?;
            }
        }
        Ok(())
    }

    fn read(base: &Option<T>, r: &mut BitReader<'_>, cx: &WireCx) -> Result<Option<T>, Bad> {
        if !r.read_bool()? {
            return Ok(None);
        }
        let value = if let Some(base) = base {
            E::read(base, r, cx)?
        } else {
            E::read_new(r, cx)?
        };
        Ok(Some(value))
    }

    fn write_new(value: &Option<T>, w: &mut BitWriter<'_>, cx: &WireCx) -> Result<(), Full> {
        Self::write(value, &None, w, cx)
    }

    fn read_new(r: &mut BitReader<'_>, cx: &WireCx) -> Result<Option<T>, Bad> {
        Self::read(&None, r, cx)
    }
}

wire_impl!([T: Wire] Option<T> => Maybe<Plain>);
delta_impl!([T: Delta] Option<T> => Maybe<Plain>);

impl<T, E: WireField<T>, const N: usize> WireField<[T; N]> for Array<E> {
    const SCHEMA: u64 = schema_fold(&[11, N as u64, E::SCHEMA]);

    fn write(value: &[T; N], w: &mut BitWriter<'_>, cx: &WireCx) -> Result<(), Full> {
        for item in value {
            E::write(item, w, cx)?;
        }
        Ok(())
    }

    fn read(r: &mut BitReader<'_>, cx: &WireCx) -> Result<[T; N], Bad> {
        read_array(|_| E::read(r, cx))
    }
}

impl<T: Clone + Default, E: DeltaField<T>, const N: usize> DeltaField<[T; N]> for Array<E> {
    const SCHEMA: u64 = schema_fold(&[11, N as u64, E::SCHEMA]);

    fn same(value: &[T; N], base: &[T; N]) -> bool {
        value
            .iter()
            .zip(base)
            .all(|(value, base)| E::same(value, base))
    }

    fn write(
        value: &[T; N],
        base: &[T; N],
        w: &mut BitWriter<'_>,
        cx: &WireCx,
    ) -> Result<(), Full> {
        let changes: [bool; N] = core::array::from_fn(|i| !E::same(&value[i], &base[i]));
        write_mask(w, &changes)?;
        for (i, changed) in changes.into_iter().enumerate() {
            if changed {
                E::write(&value[i], &base[i], w, cx)?;
            }
        }
        Ok(())
    }

    fn read(base: &[T; N], r: &mut BitReader<'_>, cx: &WireCx) -> Result<[T; N], Bad> {
        let mut value = base.clone();
        let mut changes = [false; N];
        read_mask(r, &mut changes)?;
        for (i, changed) in changes.into_iter().enumerate() {
            if changed {
                value[i] = E::read(&base[i], r, cx)?;
            }
        }
        Ok(value)
    }

    fn write_new(value: &[T; N], w: &mut BitWriter<'_>, cx: &WireCx) -> Result<(), Full> {
        Self::write(value, &core::array::from_fn(|_| T::default()), w, cx)
    }

    fn read_new(r: &mut BitReader<'_>, cx: &WireCx) -> Result<[T; N], Bad> {
        Self::read(&core::array::from_fn(|_| T::default()), r, cx)
    }
}

wire_impl!([T: Wire, const N: usize] [T; N] => Array<Plain>);
delta_impl!([T: Delta, const N: usize] [T; N] => Array<Plain>);

impl<T, U, A: WireField<T>, B: WireField<U>> WireField<(T, U)> for Pair<A, B> {
    const SCHEMA: u64 = schema_fold(&[12, A::SCHEMA, B::SCHEMA]);

    #[inline]
    fn write(value: &(T, U), w: &mut BitWriter<'_>, cx: &WireCx) -> Result<(), Full> {
        A::write(&value.0, w, cx)?;
        B::write(&value.1, w, cx)
    }

    #[inline]
    fn read(r: &mut BitReader<'_>, cx: &WireCx) -> Result<(T, U), Bad> {
        Ok((A::read(r, cx)?, B::read(r, cx)?))
    }
}

impl<T: Clone, U: Clone, A: DeltaField<T>, B: DeltaField<U>> DeltaField<(T, U)> for Pair<A, B> {
    const SCHEMA: u64 = schema_fold(&[12, A::SCHEMA, B::SCHEMA]);

    #[inline]
    fn same(value: &(T, U), base: &(T, U)) -> bool {
        A::same(&value.0, &base.0) && B::same(&value.1, &base.1)
    }

    #[inline]
    fn write(
        value: &(T, U),
        base: &(T, U),
        w: &mut BitWriter<'_>,
        cx: &WireCx,
    ) -> Result<(), Full> {
        let first = !A::same(&value.0, &base.0);
        let second = !B::same(&value.1, &base.1);
        w.write_bits(u64::from(first) | (u64::from(second) << 1), 2)?;
        if first {
            A::write(&value.0, &base.0, w, cx)?;
        }
        if second {
            B::write(&value.1, &base.1, w, cx)?;
        }
        Ok(())
    }

    #[inline]
    fn read(base: &(T, U), r: &mut BitReader<'_>, cx: &WireCx) -> Result<(T, U), Bad> {
        let mask = r.read_bits(2)?;
        let first = if mask & 1 != 0 {
            A::read(&base.0, r, cx)?
        } else {
            base.0.clone()
        };
        let second = if mask & 2 != 0 {
            B::read(&base.1, r, cx)?
        } else {
            base.1.clone()
        };
        Ok((first, second))
    }

    fn write_new(value: &(T, U), w: &mut BitWriter<'_>, cx: &WireCx) -> Result<(), Full> {
        A::write_new(&value.0, w, cx)?;
        B::write_new(&value.1, w, cx)
    }

    fn read_new(r: &mut BitReader<'_>, cx: &WireCx) -> Result<(T, U), Bad> {
        Ok((A::read_new(r, cx)?, B::read_new(r, cx)?))
    }
}

wire_impl!([T: Wire, U: Wire] (T, U) => Pair<Plain, Plain>);
delta_impl!([T: Delta, U: Delta] (T, U) => Pair<Plain, Plain>);

impl<T, E: WireField<T>, L: AsRef<[T]> + FromIterator<T>, const N: usize> WireField<L>
    for List<T, E, N>
{
    const SCHEMA: u64 = schema_fold(&[13, N as u64, E::SCHEMA]);

    fn write(value: &L, w: &mut BitWriter<'_>, cx: &WireCx) -> Result<(), Full> {
        let value = value.as_ref();
        if value.len() > N {
            return Err(Full);
        }
        w.write_bits(value.len() as u64, count_bits(N))?;
        for item in value {
            E::write(item, w, cx)?;
        }
        Ok(())
    }

    fn read(r: &mut BitReader<'_>, cx: &WireCx) -> Result<L, Bad> {
        (0..read_count(r, N)?).map(|_| E::read(r, cx)).collect()
    }
}

impl<T: Clone, E: DeltaField<T>, L: AsRef<[T]> + FromIterator<T> + Default, const N: usize>
    DeltaField<L> for List<T, E, N>
{
    const SCHEMA: u64 = schema_fold(&[13, N as u64, E::SCHEMA]);

    fn same(value: &L, base: &L) -> bool {
        let (value, base) = (value.as_ref(), base.as_ref());
        value.len() == base.len()
            && value
                .iter()
                .zip(base)
                .all(|(value, base)| E::same(value, base))
    }

    fn write(value: &L, base: &L, w: &mut BitWriter<'_>, cx: &WireCx) -> Result<(), Full> {
        let (value, base) = (value.as_ref(), base.as_ref());
        if value.len() > N {
            return Err(Full);
        }
        w.write_bits(value.len() as u64, count_bits(N))?;
        let common = value.len().min(base.len());
        let mut changes = [false; N];
        for i in 0..common {
            changes[i] = !E::same(&value[i], &base[i]);
        }
        write_mask(w, &changes[..common])?;
        for i in 0..common {
            if changes[i] {
                E::write(&value[i], &base[i], w, cx)?;
            }
        }
        for item in &value[common..] {
            E::write_new(item, w, cx)?;
        }
        Ok(())
    }

    fn read(base: &L, r: &mut BitReader<'_>, cx: &WireCx) -> Result<L, Bad> {
        let base = base.as_ref();
        let count = read_count(r, N)?;
        let common = count.min(base.len());
        let mut changes = [false; N];
        read_mask(r, &mut changes[..common])?;
        (0..count)
            .map(|i| {
                if i >= common {
                    E::read_new(r, cx)
                } else if changes[i] {
                    E::read(&base[i], r, cx)
                } else {
                    Ok(base[i].clone())
                }
            })
            .collect()
    }

    fn write_new(value: &L, w: &mut BitWriter<'_>, cx: &WireCx) -> Result<(), Full> {
        Self::write(value, &L::default(), w, cx)
    }

    fn read_new(r: &mut BitReader<'_>, cx: &WireCx) -> Result<L, Bad> {
        Self::read(&L::default(), r, cx)
    }
}

impl<T: AsRef<str> + for<'a> TryFrom<&'a str>, const N: usize> WireField<T> for Text<N> {
    const SCHEMA: u64 = schema_fold(&[14, N as u64]);

    fn write(value: &T, w: &mut BitWriter<'_>, _: &WireCx) -> Result<(), Full> {
        let bytes = value.as_ref().as_bytes();
        if bytes.len() > N {
            return Err(Full);
        }
        w.write_bits(bytes.len() as u64, count_bits(N))?;
        w.write_stream(bytes, bytes.len().checked_mul(8).ok_or(Full)?)
    }

    fn read(r: &mut BitReader<'_>, _: &WireCx) -> Result<T, Bad> {
        let count = read_count(r, N)?;
        if count > r.remaining_bits() / 8 {
            return Err(Bad);
        }
        let mut bytes = [0; N];
        for byte in &mut bytes[..count] {
            *byte = r.read_bits(8)? as u8;
        }
        let text = core::str::from_utf8(&bytes[..count]).map_err(|_| Bad)?;
        T::try_from(text).map_err(|_| Bad)
    }
}

impl<T: AsRef<str> + for<'a> TryFrom<&'a str>, const N: usize> DeltaField<T> for Text<N> {
    const SCHEMA: u64 = <Self as WireField<T>>::SCHEMA;

    fn same(value: &T, base: &T) -> bool {
        value.as_ref() == base.as_ref()
    }

    fn write(value: &T, _: &T, w: &mut BitWriter<'_>, cx: &WireCx) -> Result<(), Full> {
        Self::write_new(value, w, cx)
    }

    fn read(_: &T, r: &mut BitReader<'_>, cx: &WireCx) -> Result<T, Bad> {
        Self::read_new(r, cx)
    }

    fn write_new(value: &T, w: &mut BitWriter<'_>, cx: &WireCx) -> Result<(), Full> {
        <Self as WireField<T>>::write(value, w, cx)
    }

    fn read_new(r: &mut BitReader<'_>, cx: &WireCx) -> Result<T, Bad> {
        <Self as WireField<T>>::read(r, cx)
    }
}
