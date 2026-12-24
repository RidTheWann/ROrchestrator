//! `JSON.stringify` / `JSON.parse`.

use serde::Serialize;
use serde_json::Value;
use serde_json::ser::{CompactFormatter, Formatter, PrettyFormatter, Serializer};
use std::io;

struct JsFmt<F>(F);

macro_rules! delegate {
    ($($name:ident($($arg:ident: $ty:ty),*)),* $(,)?) => {
        $(fn $name<W: ?Sized + io::Write>(&mut self, w: &mut W $(, $arg: $ty)*) -> io::Result<()> {
            self.0.$name(w $(, $arg)*)
        })*
    };
}

impl<F: Formatter> Formatter for JsFmt<F> {
    fn write_f64<W: ?Sized + io::Write>(&mut self, w: &mut W, v: f64) -> io::Result<()> {
        w.write_all(ryu_js::Buffer::new().format(v).as_bytes())
    }
    delegate! {
        begin_array(), end_array(), begin_array_value(first: bool), end_array_value(),
        begin_object(), end_object(), begin_object_key(first: bool), end_object_key(),
        begin_object_value(), end_object_value(),
    }
}

/// `JSON.stringify(v)`
pub fn stringify(v: &Value) -> String {
    String::from_utf8(to_bytes(v)).unwrap_or_default()
}

/// `JSON.stringify(v)` as UTF-8 bytes.
pub fn to_bytes(v: &Value) -> Vec<u8> {
    let mut out = Vec::with_capacity(256);
    // Writing a Value into a Vec cannot fail.
    let _ = v.serialize(&mut Serializer::with_formatter(
        &mut out,
        JsFmt(CompactFormatter),
    ));
    out
}

/// `JSON.stringify(v, null, indent)`
pub fn stringify_pretty(v: &Value, indent: usize) -> String {
    let pad = " ".repeat(indent);
    let mut out = Vec::with_capacity(256);
    let _ = v.serialize(&mut Serializer::with_formatter(
        &mut out,
        JsFmt(PrettyFormatter::with_indent(pad.as_bytes())),
    ));
    String::from_utf8(out).unwrap_or_default()
}

/// `JSON.parse(s)`; `None` where JS throws.
pub fn parse(s: &str) -> Option<Value> {
    match serde_json::from_str(s) {
        Ok(v) => Some(v),
        // JS strings may hold lone surrogates, so JSON.parse accepts escapes
        // such as "\ud83d" that a client cut in half. Replace them and retry.
        Err(_) if has_surrogate_escape(s) => serde_json::from_str(&fix_lone_surrogates(s)).ok(),
        Err(_) => None,
    }
}

/// Whether `JSON.parse(s)` accepts it, also where [`parse`] gives up: deep
/// nesting and numbers out of range.
pub fn is_json(s: &str) -> bool {
    serde_json::from_str::<serde::de::IgnoredAny>(s).is_ok()
}

/// The line where it stops being JSON, counted from 1.
pub fn error_line(s: &str) -> Option<usize> {
    serde_json::from_str::<serde::de::IgnoredAny>(s).err().map(|e| e.line())
}

/// `await request.json()`: UTF-8 with replacement, optional BOM, then parse.
pub fn parse_body(bytes: &[u8]) -> Option<Value> {
    let text = String::from_utf8_lossy(bytes);
    parse(text.strip_prefix('\u{FEFF}').unwrap_or(&text))
}

fn has_surrogate_escape(s: &str) -> bool {
    s.contains("\\ud") || s.contains("\\uD")
}

/// Rewrites `\uD800`-`\uDFFF` escapes that are not part of a pair to `\uFFFD`.
fn fix_lone_surrogates(s: &str) -> String {
    let b = s.as_bytes();
    let unit = |i: usize| -> Option<u16> {
        if b.get(i) == Some(&b'\\') && b.get(i + 1) == Some(&b'u') {
            u16::from_str_radix(s.get(i + 2..i + 6)?, 16).ok()
        } else {
            None
        }
    };
    let mut out = String::with_capacity(s.len());
    let mut i = 0;
    while i < b.len() {
        if b[i] != b'\\' {
            let next = s[i..].find('\\').map_or(b.len(), |n| i + n);
            out.push_str(&s[i..next]);
            i = next;
            continue;
        }
        match unit(i) {
            Some(hi @ 0xD800..=0xDBFF) => match unit(i + 6) {
                Some(0xDC00..=0xDFFF) => {
                    out.push_str(&s[i..i + 12]);
                    i += 12;
                }
                _ => {
                    let _ = hi;
                    out.push_str("\\uFFFD");
                    i += 6;
                }
            },
            Some(0xDC00..=0xDFFF) => {
                out.push_str("\\uFFFD");
                i += 6;
            }
            Some(_) => {
                out.push_str(&s[i..i + 6]);
                i += 6;
            }
            None => {
                // Any other escape: copy the backslash with the next character.
                out.push('\\');
                i += 1;
                if let Some(c) = s[i..].chars().next() {
                    out.push(c);
                    i += c.len_utf8();
                }
            }
        }
    }
    out
}
