//! Conversion between a network record and a value in a particular copy of the rules.
use koob::{Object, Script, Value};

/// Implemented by the types from `amper_koob_build::network`.
pub trait Network: Sized {
    /// Make an argument for `Script::call` or `Value::set`.
    ///
    /// # Errors
    /// The rules no longer have the expected layout.
    fn to_koob(&self, script: &Script) -> Result<Value, String>;

    /// Read a result of `Script::call` or `Value::get`.
    ///
    /// # Errors
    /// The value has the wrong type or exceeds its wire limit.
    fn from_koob(value: Value) -> Result<Self, String>;
}

macro_rules! scalar {
    ($ty:ty, $case:ident) => {
        impl Network for $ty {
            fn to_koob(&self, _: &Script) -> Result<Value, String> {
                Ok((*self).into())
            }

            fn from_koob(value: Value) -> Result<Self, String> {
                match value {
                    Value::$case(x) => Ok(x as Self),
                    _ => Err(concat!("expected ", stringify!($case)).into()),
                }
            }
        }
    };
}
scalar!(i64, Int);
scalar!(bool, Bool);
scalar!(f32, Float);
scalar!(f64, Float);

/// Check the type before reading its fields or the payload of a case.
#[doc(hidden)]
pub fn object(value: Value, name: &str) -> Result<Object, String> {
    match value {
        Value::Object(o) if o.type_name() == name => Ok(o),
        _ => Err(format!("expected {name}")),
    }
}

/// Reject a different build before a seat is assigned or any records are decoded.
pub fn check_join(expected: u64, body: &[u8]) -> Result<(), String> {
    if body == expected.to_le_bytes() {
        Ok(())
    } else {
        Err("different rules or network types".into())
    }
}

/// Read the active case's fields, including the argument form before a call.
#[doc(hidden)]
pub fn case(
    value: Value,
    name: &str,
    cases: &[(&str, usize)],
) -> Result<(String, Vec<Value>), String> {
    let count = |tag: &str| cases.iter().find(|c| c.0 == tag).map(|c| c.1);
    if let Value::Case(tag, items) = value {
        if count(&tag) == Some(items.len()) {
            return Ok((tag, items));
        }
        return Err(format!("invalid {name} case {tag}"));
    }
    let object = object(value, name)?;
    let tag = object.case();
    let len = count(tag).ok_or_else(|| format!("invalid {name} case {tag}"))?;
    let fields = (0..len)
        .map(|i| object.get(&i.to_string()))
        .collect::<Result<_, _>>()?;
    Ok((tag.into(), fields))
}
