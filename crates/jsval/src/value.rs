//! Loose typing helpers for [`Value`].
//!
//! `undefined` does not exist here: a missing key reads as `null`. Where JS
//! tells the two apart, use `Value::get` and look at the `Option`.

use crate::num::{fmt_num, parse_number};
use serde_json::{Map, Value};

pub static NULL: Value = Value::Null;

/// Reads that never fail, like optional chaining.
pub trait Js {
    /// `!!v`
    fn truthy(&self) -> bool;
    /// `v?.key`
    fn at(&self, key: &str) -> &Value;
    /// `v?.[i]`
    fn nth(&self, i: usize) -> &Value;
    /// `v.at(-1)`
    fn last(&self) -> &Value;
    /// The string, or `""` for any other type.
    fn text(&self) -> &str;
    /// `Array.isArray(v) ? v : []`
    fn items(&self) -> &[Value];
    /// `v === "s"`
    fn eq_str(&self, s: &str) -> bool;
    /// `typeof v === "string" && v` — a non-empty string.
    fn non_empty(&self) -> Option<&str>;
    /// `"key" in v` / `v.key !== undefined`
    fn has(&self, key: &str) -> bool;
    /// The number, if this is one.
    fn number(&self) -> Option<f64>;
    /// `v == null`
    fn nullish(&self) -> bool;
}

impl Js for Value {
    fn truthy(&self) -> bool {
        match self {
            Value::Null => false,
            Value::Bool(b) => *b,
            Value::Number(n) => n.as_f64().is_some_and(|f| f != 0.0 && !f.is_nan()),
            Value::String(s) => !s.is_empty(),
            Value::Array(_) | Value::Object(_) => true,
        }
    }
    fn at(&self, key: &str) -> &Value {
        self.get(key).unwrap_or(&NULL)
    }
    fn nth(&self, i: usize) -> &Value {
        self.get(i).unwrap_or(&NULL)
    }
    fn last(&self) -> &Value {
        self.as_array().and_then(|a| a.last()).unwrap_or(&NULL)
    }
    fn text(&self) -> &str {
        self.as_str().unwrap_or("")
    }
    fn items(&self) -> &[Value] {
        self.as_array().map_or(&[], Vec::as_slice)
    }
    fn eq_str(&self, s: &str) -> bool {
        self.as_str() == Some(s)
    }
    fn non_empty(&self) -> Option<&str> {
        self.as_str().filter(|s| !s.is_empty())
    }
    fn has(&self, key: &str) -> bool {
        self.get(key).is_some()
    }
    fn number(&self) -> Option<f64> {
        self.as_f64()
    }
    fn nullish(&self) -> bool {
        self.is_null()
    }
}

/// Writes that keep key order.
pub trait JsMut {
    /// `v.key = x`; turns a non-object into an object first.
    fn set(&mut self, key: &str, x: impl Into<Value>);
    /// `v.key = x` when `x` is defined, `delete`-like no-op otherwise.
    fn set_opt(&mut self, key: &str, x: Option<Value>);
    /// `delete v.key`, returning the old value. Unlike `Map::remove` this keeps
    /// the order of the remaining keys.
    fn del(&mut self, key: &str) -> Option<Value>;
    /// Mutable `v[key]`, created as `null` if missing.
    fn slot(&mut self, key: &str) -> &mut Value;
    /// `v.push(x)`; turns a non-array into an array first.
    fn push(&mut self, x: impl Into<Value>);
}

fn as_obj(v: &mut Value) -> &mut Map<String, Value> {
    if !v.is_object() {
        *v = Value::Object(Map::new());
    }
    match v {
        Value::Object(m) => m,
        _ => unreachable!("just made it an object"),
    }
}

impl JsMut for Value {
    fn set(&mut self, key: &str, x: impl Into<Value>) {
        as_obj(self).insert(key.to_string(), x.into());
    }
    fn set_opt(&mut self, key: &str, x: Option<Value>) {
        if let Some(x) = x {
            self.set(key, x);
        }
    }
    fn del(&mut self, key: &str) -> Option<Value> {
        self.as_object_mut()?.shift_remove(key)
    }
    fn slot(&mut self, key: &str) -> &mut Value {
        as_obj(self).entry(key).or_insert(Value::Null)
    }
    fn push(&mut self, x: impl Into<Value>) {
        if !self.is_array() {
            *self = Value::Array(Vec::new());
        }
        if let Value::Array(a) = self {
            a.push(x.into());
        }
    }
}

impl JsMut for Map<String, Value> {
    fn set(&mut self, key: &str, x: impl Into<Value>) {
        self.insert(key.to_string(), x.into());
    }
    fn set_opt(&mut self, key: &str, x: Option<Value>) {
        if let Some(x) = x {
            self.insert(key.to_string(), x);
        }
    }
    fn del(&mut self, key: &str) -> Option<Value> {
        self.shift_remove(key)
    }
    fn slot(&mut self, key: &str) -> &mut Value {
        self.entry(key).or_insert(Value::Null)
    }
    /// Objects have no `push`; appends under the next integer key.
    fn push(&mut self, x: impl Into<Value>) {
        let k = self.len().to_string();
        self.insert(k, x.into());
    }
}

/// `typeof v` (with `null` reported as `"object"`).
pub fn type_of(v: &Value) -> &'static str {
    match v {
        Value::Null | Value::Array(_) | Value::Object(_) => "object",
        Value::Bool(_) => "boolean",
        Value::Number(_) => "number",
        Value::String(_) => "string",
    }
}

/// `String(v)`
pub fn js_string(v: &Value) -> String {
    match v {
        Value::Null => "null".into(),
        Value::Bool(b) => b.to_string(),
        Value::Number(n) => match (n.as_i64(), n.as_u64()) {
            (Some(i), _) => i.to_string(),
            (_, Some(u)) => u.to_string(),
            _ => fmt_num(n.as_f64().unwrap_or(f64::NAN)),
        },
        Value::String(s) => s.clone(),
        Value::Array(a) => a
            .iter()
            .map(|x| if x.is_null() { String::new() } else { js_string(x) })
            .collect::<Vec<_>>()
            .join(","),
        Value::Object(_) => "[object Object]".into(),
    }
}

/// `Number(v)`; a missing key (`undefined`) must be handled by the caller,
/// because `Number(null)` is `0` and `Number(undefined)` is `NaN`.
pub fn to_number(v: &Value) -> f64 {
    match v {
        Value::Null => 0.0,
        Value::Bool(b) => f64::from(u8::from(*b)),
        Value::Number(n) => n.as_f64().unwrap_or(f64::NAN),
        Value::String(s) => parse_number(s),
        Value::Array(_) => parse_number(&js_string(v)),
        Value::Object(_) => f64::NAN,
    }
}

/// `a || b`
pub fn or<'a>(a: &'a Value, b: &'a Value) -> &'a Value {
    if a.truthy() { a } else { b }
}

/// `a || f()` on owned values.
pub fn or_else(a: Value, f: impl FnOnce() -> Value) -> Value {
    if a.truthy() { a } else { f() }
}

/// Object literal from pairs, skipping `None` (an `undefined` member).
pub fn obj<const N: usize>(pairs: [(&str, Option<Value>); N]) -> Value {
    let mut m = Map::new();
    for (k, v) in pairs {
        if let Some(v) = v {
            m.insert(k.to_string(), v);
        }
    }
    Value::Object(m)
}
