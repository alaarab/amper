// Support for the types without a direct counterpart in amper_core.
use amper_core::wire::field::{DeltaField, List as Sequence, Plain, WireField};
use amper_core::wire::{Bad, BitReader, BitWriter, Delta, Full, Wire, WireCx};
use amper_koob::{Script, Value, koob, network::Network};

/// Preserve all double precision bits, including the sign of zero.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Number(pub f64);

impl Wire for Number {
    const SCHEMA: u64 = amper_core::wire::schema_fold(&[64, <u64 as Wire>::SCHEMA]);

    fn write(&self, w: &mut BitWriter<'_>, cx: &WireCx) -> Result<(), Full> {
        self.0.to_bits().write(w, cx)
    }

    fn read(r: &mut BitReader<'_>, cx: &WireCx) -> Result<Self, Bad> {
        Ok(Self(f64::from_bits(u64::read(r, cx)?)))
    }
}

impl Delta for Number {
    const SCHEMA: u64 = <Self as Wire>::SCHEMA;

    fn same(&self, base: &Self) -> bool {
        self.0.to_bits() == base.0.to_bits()
    }

    fn write_change(&self, _: &Self, w: &mut BitWriter<'_>, cx: &WireCx) -> Result<(), Full> {
        self.write(w, cx)
    }

    fn read_change(_: &Self, r: &mut BitReader<'_>, cx: &WireCx) -> Result<Self, Bad> {
        Self::read(r, cx)
    }
}

impl Network for Number {
    fn to_koob(&self, script: &Script) -> Result<Value, String> {
        self.0.to_koob(script)
    }

    fn from_koob(value: Value) -> Result<Self, String> {
        f64::from_koob(value).map(Self)
    }
}

#[derive(Clone, Debug, Default, PartialEq, amper_derive::Wire, amper_derive::Delta)]
pub struct Text(#[wire(str(256))] pub String);

impl Network for Text {
    fn to_koob(&self, _: &Script) -> Result<Value, String> {
        if self.0.len() > 256 {
            return Err("text exceeds 256 bytes".into());
        }
        Ok(Value::Text(self.0.clone()))
    }

    fn from_koob(value: Value) -> Result<Self, String> {
        match value {
            Value::Text(text) if text.len() <= 256 => Ok(Self(text)),
            _ => Err("expected text of at most 256 bytes".into()),
        }
    }
}

macro_rules! flat {
    ($name:ident, $inner:ty) => {
        // SAFETY: it has the parts and the memory of its only field.
        #[allow(unsafe_code)]
        unsafe impl koob::Flat for $name {
            fn parts(out: &mut Vec<koob::Part>) {
                <$inner>::parts(out);
            }
            fn take(from: &mut koob::Source<'_>) -> Self {
                Self(<$inner>::take(from))
            }
            fn give(&self, to: &mut koob::Sink<'_>) {
                self.0.give(to);
            }
            fn memory(at: usize, out: &mut Vec<(usize, Option<koob::Cell>)>) {
                <$inner>::memory(at + std::mem::offset_of!(Self, 0), out);
            }
        }
    };
}
flat!(Number, f64);
flat!(Text, String);

/// Lists carry a checked count before any elements are decoded.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct List<T>(pub Vec<T>);

type Items<T> = Sequence<T, Plain, 64>;

impl<T: Wire> Wire for List<T> {
    const SCHEMA: u64 = <Items<T> as WireField<Vec<T>>>::SCHEMA;

    fn write(&self, w: &mut BitWriter<'_>, cx: &WireCx) -> Result<(), Full> {
        <Items<T> as WireField<_>>::write(&self.0, w, cx)
    }

    fn read(r: &mut BitReader<'_>, cx: &WireCx) -> Result<Self, Bad> {
        <Items<T> as WireField<_>>::read(r, cx).map(Self)
    }
}

impl<T: Delta> Delta for List<T> {
    const SCHEMA: u64 = <Items<T> as DeltaField<Vec<T>>>::SCHEMA;

    fn same(&self, base: &Self) -> bool {
        <Items<T> as DeltaField<_>>::same(&self.0, &base.0)
    }

    fn write_change(&self, base: &Self, w: &mut BitWriter<'_>, cx: &WireCx) -> Result<(), Full> {
        <Items<T> as DeltaField<_>>::write(&self.0, &base.0, w, cx)
    }

    fn read_change(base: &Self, r: &mut BitReader<'_>, cx: &WireCx) -> Result<Self, Bad> {
        <Items<T> as DeltaField<_>>::read(&base.0, r, cx).map(Self)
    }
}

impl<T: Network> Network for List<T> {
    fn to_koob(&self, script: &Script) -> Result<Value, String> {
        if self.0.len() > 64 {
            return Err("list exceeds 64 items".into());
        }
        self.0
            .iter()
            .map(|x| x.to_koob(script))
            .collect::<Result<_, _>>()
            .map(Value::List)
    }

    fn from_koob(value: Value) -> Result<Self, String> {
        let items = match value {
            Value::Object(o) if o.type_name().ends_with("[]") && o.len() <= 64 => o.items(),
            Value::List(items) if items.len() <= 64 => items,
            _ => return Err("expected a list of at most 64 items".into()),
        };
        items
            .into_iter()
            .map(T::from_koob)
            .collect::<Result<_, _>>()
            .map(Self)
    }
}
