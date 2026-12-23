//! The `TypeError` a malformed client body causes in the JS, as an error value.

use jsval::{Js, Value};
use std::borrow::Cow;

#[derive(Debug, Clone, PartialEq)]
pub struct Throw(pub String);

pub type Res<T> = Result<T, Throw>;

pub fn throw<T>(message: impl Into<String>) -> Res<T> {
    Err(Throw(message.into()))
}

/// `v.key`, which throws when `v` is `null` or missing.
pub fn read<'a>(v: &'a Value, key: &str) -> Res<&'a Value> {
    if v.is_null() {
        return throw(format!("Cannot read properties of null (reading '{key}')"));
    }
    Ok(v.at(key))
}

/// The values of `for (const x of v)`.
pub fn iterate(v: &Value) -> Res<Cow<'_, [Value]>> {
    match v {
        Value::Array(a) => Ok(Cow::Borrowed(a)),
        Value::String(s) => Ok(Cow::Owned(s.chars().map(|c| c.to_string().into()).collect())),
        _ => throw("value is not iterable"),
    }
}

/// `v` as the receiver of a string method: `None` for `v?.method()` on a
/// missing value, an error for any other type.
pub fn string_or_throw(v: &Value) -> Res<Option<&str>> {
    match v {
        Value::Null => Ok(None),
        Value::String(s) => Ok(Some(s)),
        _ => throw("value is not a string"),
    }
}

/// `const { [key]: _, ...rest } = v`
pub fn rest(v: &Value, key: &str) -> Res<Value> {
    let entry = |(i, x): (usize, Value)| (i.to_string(), x);
    Ok(Value::Object(match v {
        Value::Null => return throw("Cannot destructure a null value"),
        Value::Object(m) => m.iter().filter(|(k, _)| *k != key).map(|(k, x)| (k.clone(), x.clone())).collect(),
        Value::Array(a) => a.iter().cloned().enumerate().map(entry).collect(),
        Value::String(s) => s.chars().map(|c| c.to_string().into()).enumerate().map(entry).collect(),
        _ => Default::default(),
    }))
}
