//! Configuration files as JS objects: `JSON.parse`, property writes and
//! `JSON.stringify` with the rules JS has for them.
//!
//! What JSON cannot hold is an object with one of the keys below: a property
//! set on an array or a date is not part of its text, and the TOML files have
//! dates and infinities.

use super::{Result, Thrown};
use jsval::{Js, JsMut, Map, Value, json, len16, re};
use std::path::Path;

pub const ARRAY: &str = "\0array";
pub const DATE: &str = "\0date";
pub const NUMBER: &str = "\0number";

/// Stands for `\u` before the four digits of a lone surrogate, which a JS string
/// can hold and a Rust one cannot.
const SURROGATE: char = '\u{10FFFF}';

pub fn type_error(message: &str) -> Thrown {
    Thrown { code: "", message: message.into() }
}

/// `JSON.parse(text)`
pub fn parse(text: &str) -> Result<Value> {
    parse_if_json(text)?.ok_or_else(|| type_error("invalid JSON"))
}

/// A missing file can be created. An unreadable file must never be reset.
pub fn load(path: &Path) -> Result<Option<Value>> {
    super::files::read_if_any(path)?.map(|text| parse(&text)).transpose()
}

pub fn load_lenient(path: &Path) -> Result<Value> {
    Ok(load(path)?.unwrap_or_default())
}

fn parse_if_json(text: &str) -> Result<Option<Value>> {
    // A pair, a lone surrogate, any other escape.
    let escapes = re!(
        r"\\(?:u[dD][89abAB][0-9a-fA-F]{2}\\u[dD][c-fC-F][0-9a-fA-F]{2}|u([dD][89a-fA-F][0-9a-fA-F]{2})|[\s\S])",
        "g"
    );
    let text = escapes.replace(text, |c| match c.get(1) {
        Some(unit) => format!("{SURROGATE}{}", unit.to_lowercase()),
        None => c.s(0).to_string(),
    });
    let found = jsval::parse(&text);
    if found.is_none() && jsval::is_json(&text) {
        // Taken for no JSON, the file would be written over.
        return Err(type_error("nested too deeply, or a number out of range"));
    }
    Ok(found.map(normal))
}

/// `JSON.stringify(v, null, 2)`
pub fn stringify(v: Value) -> String {
    restore(jsval::stringify_pretty(&normal(v), 2))
}

/// `JSON.stringify(v)`
pub fn stringify_compact(v: Value) -> String {
    restore(jsval::stringify(&normal(v)))
}

fn restore(text: String) -> String {
    if text.contains(SURROGATE) { text.replace(SURROGATE, "\\u") } else { text }
}

/// Keys such as `"12"` come first in a JS object, in order of their number.
fn rank(key: &str) -> (bool, u32) {
    match key.parse::<u32>() {
        Ok(n) if n != u32::MAX && n.to_string() == key => (false, n),
        _ => (true, 0),
    }
}

/// `Object.entries(m)`
pub fn entries(m: &Map<String, Value>) -> Vec<(&String, &Value)> {
    let mut all: Vec<_> = m.iter().collect();
    all.sort_by_key(|(k, _)| rank(k));
    all
}

/// Key order, the precision of numbers and the special objects as in JSON text.
fn normal(v: Value) -> Value {
    match v {
        Value::Object(mut m) => {
            if let Some(array) = m.get_mut(ARRAY) {
                return normal(array.take());
            }
            if let Some(date) = m.get_mut(DATE) {
                return date.take();
            }
            if m.contains_key(NUMBER) {
                return Value::Null;
            }
            let mut all: Vec<(String, Value)> = m.into_iter().collect();
            all.sort_by_key(|(k, _)| rank(k));
            Value::Object(all.into_iter().map(|(k, v)| (k, normal(v))).collect())
        }
        Value::Array(a) => Value::Array(a.into_iter().map(normal).collect()),
        Value::Number(n) => jsval::num(n.as_f64().unwrap_or(f64::NAN)),
        v => v,
    }
}

/// `v.key` on something that may be `null`.
pub fn get<'a>(v: &'a Value, key: &str) -> Result<&'a Value> {
    if v.is_null() {
        return Err(type_error(&format!("Cannot read properties of null (reading '{key}')")));
    }
    Ok(v.at(key))
}

/// `v[key] = x`
pub fn set(v: &mut Value, key: &str, x: impl Into<Value>) -> Result<()> {
    *member(v, key)? = x.into();
    Ok(())
}

/// The property `key` of `v`, ready to be written.
fn member<'a>(v: &'a mut Value, key: &str) -> Result<&'a mut Value> {
    match v {
        Value::Null => return Err(type_error(&format!("Cannot set properties of null (setting '{key}')"))),
        Value::Bool(_) | Value::Number(_) | Value::String(_) => {
            let (kind, text) = (jsval::type_of(v), jsval::js_string(v));
            return Err(type_error(&format!("Cannot create property '{key}' on {kind} '{text}'")));
        }
        Value::Array(a) => *v = json!({ ARRAY: std::mem::take(a) }),
        Value::Object(_) => {}
    }
    Ok(v.slot(key))
}

/// `v[key] ||= {}`
pub fn object<'a>(v: &'a mut Value, key: &str) -> Result<&'a mut Value> {
    if get(v, key)?.truthy() {
        return Ok(v.slot(key));
    }
    let slot = member(v, key)?;
    *slot = json!({});
    Ok(slot)
}

/// `Object.keys(v).length === 0`
pub fn is_empty(v: &Value) -> Result<bool> {
    match v {
        Value::Null => Err(type_error("Cannot convert undefined or null to object")),
        v => Ok(spread(v).as_object().is_none_or(Map::is_empty)),
    }
}

/// `{...v}`
pub fn spread(v: &Value) -> Value {
    match v {
        Value::Object(_) => v.clone(),
        Value::Array(a) => a.iter().enumerate().map(|(i, x)| (i.to_string(), x.clone())).collect(),
        Value::String(s) => (0..len16(s) as i64)
            .map(|i| (i.to_string(), Value::from(jsval::slice16(s, i, Some(i + 1)))))
            .collect(),
        _ => json!({}),
    }
}

/// `Object.values(v)`
pub fn values(v: &Value) -> Vec<Value> {
    spread(v).as_object().map(|m| entries(m).into_iter().map(|(_, x)| x.clone()).collect()).unwrap_or_default()
}

/// `delete v.key` of several keys.
pub fn delete(v: &mut Value, keys: &[&str]) -> Result<()> {
    if v.is_null() {
        return Err(type_error("Cannot convert undefined or null to object"));
    }
    for key in keys {
        v.del(key);
    }
    Ok(())
}

/// `v?.startsWith(prefix)`
pub fn starts_with(v: &Value, prefix: &str) -> Result<bool> {
    match v {
        Value::Null => Ok(false),
        v => Ok(super::files::string(v, "startsWith")?.starts_with(prefix)),
    }
}

/// `v[key] && v[key].includes(part)` with the source text of the call.
pub fn includes(v: &Value, key: &str, part: &str, name: &str) -> Result<bool> {
    match get(v, key)? {
        found if !found.truthy() => Ok(false),
        Value::Array(a) => Ok(a.iter().any(|x| x.eq_str(part))),
        found => Ok(super::files::string(found, &format!("{name}.{key}.includes"))?.contains(part)),
    }
}
