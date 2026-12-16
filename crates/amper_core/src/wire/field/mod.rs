//! Field encodings used by the derives.

mod collections;
mod scalar;

use super::{Bad, BitReader, BitWriter, Delta, Full, Wire, WireCx};

pub use collections::{Array, List, Maybe, Pair, Text};
pub use scalar::{Bits, DefId, IdRepr, NetId, Pos, PosPair, Tick, Var, Xor};

/// Codec chosen for one field in a standalone record.
pub trait WireField<T> {
    /// Layout fingerprint incorporated into the enclosing record’s schema.
    const SCHEMA: u64;
    /// Packs one complete field with the supplied match widths.
    ///
    /// # Errors
    /// Fails on insufficient space or an unrepresentable value.
    fn write(value: &T, w: &mut BitWriter<'_>, cx: &WireCx) -> Result<(), Full>;
    /// Decodes one complete field at the current bit position.
    ///
    /// # Errors
    /// Rejects truncated or invalid field data.
    fn read(r: &mut BitReader<'_>, cx: &WireCx) -> Result<T, Bad>;
}

/// Codec for comparing, updating and inserting fields in baseline-encoded records.
pub trait DeltaField<T> {
    /// Fingerprint of this field’s contribution to the change layout.
    const SCHEMA: u64;
    /// Checks whether the enclosing change mask can omit this field.
    fn same(value: &T, base: &T) -> bool;
    /// Encodes the field after its parent marks it changed.
    ///
    /// # Errors
    /// Fails on insufficient space or a change the codec cannot represent.
    fn write(value: &T, base: &T, w: &mut BitWriter<'_>, cx: &WireCx) -> Result<(), Full>;
    /// Applies a marked field change to the supplied baseline.
    ///
    /// # Errors
    /// Rejects truncated or invalid changes.
    fn read(base: &T, r: &mut BitReader<'_>, cx: &WireCx) -> Result<T, Bad>;
    /// Encodes an inserted value without a previous entry.
    ///
    /// # Errors
    /// Fails on insufficient space or an unrepresentable value.
    fn write_new(value: &T, w: &mut BitWriter<'_>, cx: &WireCx) -> Result<(), Full>;
    /// Decodes an inserted value without consulting a previous entry.
    ///
    /// # Errors
    /// Rejects truncated or invalid entry data.
    fn read_new(r: &mut BitReader<'_>, cx: &WireCx) -> Result<T, Bad>;
}

/// Delegates field encoding to the value’s own wire or delta implementation.
pub struct Plain;

impl<T: Wire> WireField<T> for Plain {
    const SCHEMA: u64 = T::SCHEMA;

    #[inline]
    fn write(value: &T, w: &mut BitWriter<'_>, cx: &WireCx) -> Result<(), Full> {
        value.write(w, cx)
    }

    #[inline]
    fn read(r: &mut BitReader<'_>, cx: &WireCx) -> Result<T, Bad> {
        T::read(r, cx)
    }
}

impl<T: Delta> DeltaField<T> for Plain {
    const SCHEMA: u64 = T::SCHEMA;

    #[inline]
    fn same(value: &T, base: &T) -> bool {
        value.same(base)
    }

    #[inline]
    fn write(value: &T, base: &T, w: &mut BitWriter<'_>, cx: &WireCx) -> Result<(), Full> {
        value.write_change(base, w, cx)
    }

    #[inline]
    fn read(base: &T, r: &mut BitReader<'_>, cx: &WireCx) -> Result<T, Bad> {
        T::read_change(base, r, cx)
    }

    #[inline]
    fn write_new(value: &T, w: &mut BitWriter<'_>, cx: &WireCx) -> Result<(), Full> {
        value.write_new(w, cx)
    }

    #[inline]
    fn read_new(r: &mut BitReader<'_>, cx: &WireCx) -> Result<T, Bad> {
        T::read_new(r, cx)
    }
}

macro_rules! wire_impl {
    ([$($generics:tt)*] $ty:ty => $codec:ty) => {
        impl<$($generics)*> Wire for $ty
        where
            $codec: WireField<Self>,
        {
            const SCHEMA: u64 = <$codec as WireField<Self>>::SCHEMA;

            #[inline]
            fn write(&self, w: &mut BitWriter<'_>, cx: &WireCx) -> Result<(), Full> {
                <$codec as WireField<Self>>::write(self, w, cx)
            }

            #[inline]
            fn read(r: &mut BitReader<'_>, cx: &WireCx) -> Result<Self, Bad> {
                <$codec as WireField<Self>>::read(r, cx)
            }
        }
    };
}
use wire_impl;

macro_rules! delta_impl {
    ([$($generics:tt)*] $ty:ty => $codec:ty) => {
        impl<$($generics)*> Delta for $ty
        where
            $codec: DeltaField<Self>,
            Self: Clone + Default,
        {
            const SCHEMA: u64 = <$codec as DeltaField<Self>>::SCHEMA;

            #[inline]
            fn same(&self, base: &Self) -> bool {
                <$codec as DeltaField<Self>>::same(self, base)
            }

            #[inline]
            fn write_change(&self, base: &Self, w: &mut BitWriter<'_>, cx: &WireCx) -> Result<(), Full> {
                <$codec as DeltaField<Self>>::write(self, base, w, cx)
            }

            #[inline]
            fn read_change(base: &Self, r: &mut BitReader<'_>, cx: &WireCx) -> Result<Self, Bad> {
                <$codec as DeltaField<Self>>::read(base, r, cx)
            }

            #[inline]
            fn write_new(&self, w: &mut BitWriter<'_>, cx: &WireCx) -> Result<(), Full> {
                <$codec as DeltaField<Self>>::write_new(self, w, cx)
            }

            #[inline]
            fn read_new(r: &mut BitReader<'_>, cx: &WireCx) -> Result<Self, Bad> {
                <$codec as DeltaField<Self>>::read_new(r, cx)
            }
        }
    };
}
use delta_impl;
