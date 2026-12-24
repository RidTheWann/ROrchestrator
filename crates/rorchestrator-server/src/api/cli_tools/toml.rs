//! TOML as the JS reads and writes it: `confbox` 0.2.4, which is smol-toml plus
//! the white space around the document. Comments do not survive, as in the JS.
//!
//! smol-toml: Copyright (c) Squirrel Chat et al., All rights reserved.
//! SPDX-License-Identifier: BSD-3-Clause
//!
//! Redistribution and use in source and binary forms, with or without
//! modification, are permitted provided that the following conditions are met:
//!
//! 1. Redistributions of source code must retain the above copyright notice, this
//!    list of conditions and the following disclaimer.
//! 2. Redistributions in binary form must reproduce the above copyright notice,
//!    this list of conditions and the following disclaimer in the
//!    documentation and/or other materials provided with the distribution.
//! 3. Neither the name of the copyright holder nor the names of its contributors
//!    may be used to endorse or promote products derived from this software without
//!    specific prior written permission.
//!
//! THIS SOFTWARE IS PROVIDED BY THE COPYRIGHT HOLDERS AND CONTRIBUTORS "AS IS" AND
//! ANY EXPRESS OR IMPLIED WARRANTIES, INCLUDING, BUT NOT LIMITED TO, THE IMPLIED
//! WARRANTIES OF MERCHANTABILITY AND FITNESS FOR A PARTICULAR PURPOSE ARE
//! DISCLAIMED. IN NO EVENT SHALL THE COPYRIGHT HOLDER OR CONTRIBUTORS BE LIABLE
//! FOR ANY DIRECT, INDIRECT, INCIDENTAL, SPECIAL, EXEMPLARY, OR CONSEQUENTIAL
//! DAMAGES (INCLUDING, BUT NOT LIMITED TO, PROCUREMENT OF SUBSTITUTE GOODS OR
//! SERVICES; LOSS OF USE, DATA, OR PROFITS; OR BUSINESS INTERRUPTION) HOWEVER
//! CAUSED AND ON ANY THEORY OF LIABILITY, WHETHER IN CONTRACT, STRICT LIABILITY,
//! OR TORT (INCLUDING NEGLIGENCE OR OTHERWISE) ARISING IN ANY WAY OUT OF THE USE
//! OF THIS SOFTWARE, EVEN IF ADVISED OF THE POSSIBILITY OF SUCH DAMAGE.

use super::Result;
use super::config::{ARRAY, DATE, NUMBER, entries, type_error, unreadable};
use super::files::read_if_any;
use jsval::{Js, Map, Value, date, json, num, re, text};
use std::cell::Cell;
use std::collections::HashSet;
use std::path::Path;

/// Levels of nesting before a document is refused, as for JSON. The JS takes
/// 1000, which is more than the stack here has room for.
const MAX_DEPTH: usize = 128;

/// A parsed file. The white space around the text is written back.
pub struct Document {
    pub value: Value,
    start: String,
    end: String,
}

impl Default for Document {
    fn default() -> Self {
        Document { value: json!({}), start: String::new(), end: String::new() }
    }
}

// ---- reading ----

#[derive(Clone, Copy, PartialEq)]
enum Kind {
    /// `a` in `a.b = 1`, or a value.
    Dotted,
    /// `[a]`
    Explicit,
    /// `[[a]]`
    Array,
    /// `a` in `[[a.b]]`
    ArrayDotted,
}

struct Node {
    kind: Kind,
    defined: bool,
    value: Option<Value>,
    children: Map<String, Value>,
    nodes: Vec<Node>,
}

impl Node {
    fn new(kind: Kind) -> Self {
        Node { kind, defined: false, value: None, children: Map::new(), nodes: Vec::new() }
    }

    /// The node under `key`, made if missing, and whether it was there.
    fn child(&mut self, key: &str, kind: Kind) -> Option<(&mut Node, bool)> {
        let known = self.children.get(key).and_then(Value::as_u64);
        let index = known.unwrap_or(self.nodes.len() as u64);
        if known.is_none() {
            self.children.insert(key.to_string(), index.into());
            self.nodes.push(Node::new(kind));
        }
        Some((self.nodes.get_mut(index as usize)?, known.is_some()))
    }

    fn into_value(self) -> Value {
        if let Some(v) = self.value {
            return v;
        }
        let values = self.nodes.into_iter().map(Node::into_value);
        if self.kind == Kind::Array {
            return values.collect();
        }
        self.children.into_iter().map(|(k, _)| k).zip(values).collect()
    }
}

/// `peekTable`: the node a table header or a key names, or `None` where it
/// redefines something.
fn enter<'a>(table: &'a mut Node, key: &[String], kind: Kind) -> Option<&'a mut Node> {
    let mut node = table;
    let mut known = false;
    for (i, k) in key.iter().enumerate() {
        if i > 0 {
            if kind == Kind::Dotted && matches!(node.kind, Kind::Explicit | Kind::Array) {
                return None;
            }
            if node.kind == Kind::Array {
                node = node.nodes.last_mut()?;
            }
        }
        let inner = i + 1 < key.len() && kind == Kind::Array;
        (node, known) = node.child(k, if inner { Kind::ArrayDotted } else { kind })?;
        if known && node.kind == Kind::Dotted && node.defined {
            return None;
        }
    }
    if node.kind != kind && !(kind == Kind::Explicit && node.kind == Kind::ArrayDotted) {
        return None;
    }
    if kind == Kind::Array {
        node.defined = true;
        node.nodes.push(Node { defined: true, ..Node::new(Kind::Explicit) });
        return node.nodes.last_mut();
    }
    if node.defined {
        return None;
    }
    node.defined = true;
    if kind == Kind::Dotted && known { None } else { Some(node) }
}

/// The table the last header opened.
fn current<'a>(root: &'a mut Node, path: &[String]) -> Option<&'a mut Node> {
    let mut node = root;
    for k in path {
        node = node.child(k, Kind::Explicit)?.0;
        if node.kind == Kind::Array {
            node = node.nodes.last_mut()?;
        }
    }
    Some(node)
}

/// The TOML in a file; `None` when it cannot be read or is no TOML.
pub fn load(path: &Path) -> Result<Option<Document>> {
    let Some(text) = read_if_any(path)? else { return Ok(None) };
    let parsed = parse(&text).map_err(|e| unreadable(path, &e.message))?;
    parsed.map(Some).ok_or_else(|| unreadable(path, "is not valid TOML"))
}

/// `parseTOML(text)`; `None` where the JS throws.
pub fn parse(source: &str) -> Result<Option<Document>> {
    let p = Parser { s: source, b: source.as_bytes(), too_deep: Cell::new(false) };
    match document(source, &p) {
        // Taken for no TOML, the file would be written over.
        None if p.too_deep.get() => Err(type_error("is nested too deeply")),
        found => Ok(found),
    }
}

fn document(source: &str, p: &Parser) -> Option<Document> {
    let mut root = Node::new(Kind::Explicit);
    let mut path = Vec::new();
    let mut at = p.skip_void(0, false, false)?;
    while at < source.len() {
        if p.is(at, b'[') {
            at += 1;
            let array = p.is(at, b'[');
            let (key, mut end) = p.key(at + usize::from(array), "]")?;
            if array {
                if !p.is(end.checked_sub(1)?, b']') {
                    return None;
                }
                end += 1;
            }
            p.below(MAX_DEPTH, key.len())?;
            enter(&mut root, &key, if array { Kind::Array } else { Kind::Explicit })?;
            path = key;
            at = end;
        } else {
            let (key, start) = p.key(at, "=")?;
            let depth = p.below(MAX_DEPTH, path.len() + key.len())?;
            let node = enter(current(&mut root, &path)?, &key, Kind::Dotted)?;
            let (value, end) = p.value(start, None, depth)?;
            node.value = Some(value);
            at = end;
        }
        at = p.skip_void(at, true, false)?;
        if p.b.get(at).is_some_and(|c| !matches!(c, b'\n' | b'\r')) {
            return None;
        }
        at = p.skip_void(at, false, false)?;
    }
    let space = |s: &str| re!(r"^\s+").exec(s).map(|c| c.s(0).to_string()).unwrap_or_default();
    Some(Document { value: root.into_value(), start: space(source), end: source[text::trim_end(source).len()..].into() })
}

/// `None` is an error everywhere. Positions are byte offsets: everything that
/// is looked for is ASCII.
struct Parser<'a> {
    s: &'a str,
    b: &'a [u8],
    too_deep: Cell<bool>,
}

impl Parser<'_> {
    fn is(&self, at: usize, c: u8) -> bool {
        self.b.get(at) == Some(&c)
    }

    /// What is left of `depth` this many levels down.
    fn below(&self, depth: usize, levels: usize) -> Option<usize> {
        let left = depth.checked_sub(levels);
        self.too_deep.set(left.is_none());
        left
    }

    fn is_newline(&self, at: usize) -> bool {
        self.is(at, b'\n') || (self.is(at, b'\r') && self.is(at + 1, b'\n'))
    }

    fn find(&self, what: &str, from: usize) -> Option<usize> {
        Some(self.s.get(from..)?.find(what)? + from)
    }

    /// To the end of the line. Control characters are refused.
    fn skip_comment(&self, from: usize) -> Option<usize> {
        for (at, c) in self.b.iter().enumerate().skip(from) {
            match c {
                b'\n' => return Some(at),
                b'\r' if self.is(at + 1, b'\n') => return Some(at + 1),
                0..=8 | 11..=31 | 127 => return None,
                _ => {}
            }
        }
        Some(self.b.len())
    }

    /// White space, and unless told otherwise newlines and comments.
    fn skip_void(&self, mut at: usize, ban_newlines: bool, ban_comments: bool) -> Option<usize> {
        loop {
            while self.is(at, b' ') || self.is(at, b'\t') || (!ban_newlines && self.is_newline(at)) {
                at += 1;
            }
            if ban_comments || !self.is(at, b'#') {
                return Some(at);
            }
            at = self.skip_comment(at)?;
        }
    }

    /// The end of a plain value: after a comma, or at the bracket `end`.
    fn value_end(&self, from: usize, end: Option<u8>) -> Option<usize> {
        let Some(end) = end else {
            let line = self.find("\n", from).unwrap_or(self.b.len());
            return Some(if line > from && line < self.b.len() && self.is(line - 1, b'\r') { line - 1 } else { line });
        };
        let mut at = from;
        while let Some(&c) = self.b.get(at) {
            match c {
                // The JS never comes back from a comment without a newline.
                b'#' => at = self.find("\n", at)?,
                b',' => return Some(at + 1),
                _ if c == end => return Some(at),
                _ => {}
            }
            at += 1;
        }
        None
    }

    /// The end of the string that starts at `from`.
    fn string_end(&self, from: usize) -> Option<usize> {
        let quote = *self.b.get(from)?;
        let triple = self.is(from + 1, quote) && self.is(from + 2, quote);
        let width = if triple { 3 } else { 1 };
        let mark = self.s.get(from..from + width)?;
        let mut at = from + width - 1;
        loop {
            at = self.find(mark, at + 1)?;
            let slashes = self.b.get(..at)?.iter().rev().take_while(|c| **c == b'\\').count();
            if quote == b'\'' || slashes % 2 == 0 {
                break;
            }
        }
        at += width;
        if triple {
            at += usize::from(self.is(at, quote));
            at += usize::from(self.is(at, quote));
        }
        Some(at)
    }

    /// `parseString` of the quoted text from `at` to `end`.
    fn string(&self, mut at: usize, mut end: usize) -> Option<String> {
        let literal = self.is(at, b'\'');
        let quote = *self.b.get(at)?;
        at += 1;
        let multiline = self.is(at, quote) && self.is(at + 1, quote);
        if multiline {
            end = end.checked_sub(2)?;
            at += 2;
            at += usize::from(self.is(at, b'\r'));
            at += usize::from(self.is(at, b'\n'));
        }
        let stop = end.checked_sub(1)?;
        let mut out = String::new();
        let mut copied = at;
        while at < stop {
            let c = *self.b.get(at)?;
            if self.is_newline(at) {
                if !multiline {
                    return None;
                }
            } else if matches!(c, 0..=8 | 10..=31 | 127) {
                return None;
            }
            if literal || c != b'\\' {
                at += 1;
                continue;
            }
            out.push_str(self.s.get(copied..at)?);
            let c = *self.b.get(at + 1).filter(|_| at + 1 < stop)?;
            at += 2;
            match c {
                b'x' | b'u' | b'U' => {
                    let width = match c {
                        b'x' => 2,
                        b'u' => 4,
                        _ => 8,
                    };
                    let digits = self.s.get(at..at + width).filter(|d| d.bytes().all(|c| c.is_ascii_hexdigit()))?;
                    let code = u32::from_str_radix(digits, 16).ok().filter(|c| *c <= 0x10FFFF)?;
                    out.push(char::from_u32(code).unwrap_or('\u{FFFD}'));
                    at += width;
                }
                b'\n' | b' ' | b'\t' | b'\r' if multiline => {
                    let line_end = self.skip_void(at - 1, true, false)?;
                    if !self.is(line_end, b'\n') && !self.is(line_end, b'\r') {
                        return None;
                    }
                    at = self.skip_void(line_end, false, false)?;
                }
                b'b' => out.push('\u{8}'),
                b't' => out.push('\t'),
                b'n' => out.push('\n'),
                b'f' => out.push('\u{C}'),
                b'r' => out.push('\r'),
                b'e' => out.push('\u{1B}'),
                b'"' => out.push('"'),
                b'\\' => out.push('\\'),
                _ => return None,
            }
            copied = at;
        }
        out.push_str(self.s.get(copied..stop.max(copied))?);
        Some(out)
    }

    /// A dotted key up to `end`, and where the text after it starts.
    fn key(&self, mut at: usize, end: &str) -> Option<(Vec<String>, usize)> {
        let mut keys = Vec::new();
        let mut stop = self.find(end, at)?;
        loop {
            let c = self.b.get(at).copied();
            let mut dot = Some(at);
            if let Some(quote @ (b'"' | b'\'')) = c {
                if self.is(at + 1, quote) && self.is(at + 2, quote) {
                    return None;
                }
                let after = self.string_end(at)?;
                dot = self.find(".", after);
                let rest = self.s.get(after..dot.filter(|d| *d <= stop).unwrap_or(stop)).unwrap_or("");
                if rest.contains('\n') || !text::trim_start(rest).is_empty() {
                    return None;
                }
                if stop < after {
                    stop = self.find(end, after)?;
                }
                keys.push(self.string(at, after)?);
            } else if !matches!(c, Some(b' ' | b'\t')) {
                dot = self.find(".", at);
                let part = self.s.get(at..dot.filter(|d| *d <= stop).unwrap_or(stop))?;
                if !re!(r"^[a-zA-Z0-9-_]+[ \t]*$").test(part) {
                    return None;
                }
                keys.push(text::trim_end(part).to_string());
            }
            match dot {
                Some(dot) if dot < stop => at = dot + 1,
                _ => return Some((keys, self.skip_void(stop + 1, true, true)?)),
            }
        }
    }

    /// A value and where it ends; inside brackets that is after its comma.
    fn value(&self, at: usize, end: Option<u8>, depth: usize) -> Option<(Value, usize)> {
        let comma = |at: usize| at + usize::from(self.is(at, b','));
        match self.b.get(at) {
            Some(b'[' | b'{') => {
                let (v, mut after) = if self.is(at, b'[') { self.array(at, depth)? } else { self.inline_table(at, depth)? };
                if let Some(end) = end {
                    after = self.skip_void(after, false, false)?;
                    if !self.is(after, b',') && !self.is(after, end) {
                        return None;
                    }
                    after = comma(after);
                }
                Some((v, after))
            }
            Some(b'"' | b'\'') => {
                let mut after = self.string_end(at)?;
                let v = self.string(at, after)?;
                if let Some(end) = end {
                    after = self.skip_void(after, false, false)?;
                    if self.b.get(after).is_some_and(|c| *c != end && !matches!(c, b',' | b'\n' | b'\r')) {
                        return None;
                    }
                    after = comma(after);
                }
                Some((v.into(), after))
            }
            _ => {
                let mut after = self.value_end(at, end)?;
                let mut part = self.s.get(at..after - usize::from(after > 0 && self.is(after - 1, b',')))?;
                let comment = part.find('#');
                if let Some(i) = comment {
                    // The JS checks the document at the offset within the value, not the comment.
                    self.skip_comment(i)?;
                    part = part.get(..i)?;
                }
                let part = text::trim_end(part);
                if part.is_empty() {
                    return None;
                }
                if let (Some(_), Some(i)) = (end, comment) {
                    after = comma(self.skip_void(at + i, false, false)?);
                }
                Some((scalar(part)?, after))
            }
        }
    }

    fn array(&self, mut at: usize, depth: usize) -> Option<(Value, usize)> {
        let mut out = Vec::new();
        loop {
            at += 1;
            match self.b.get(at)? {
                b']' => return Some((out.into(), at + 1)),
                b',' => return None,
                b'#' => at = self.skip_comment(at)? - 1,
                b' ' | b'\t' | b'\n' | b'\r' => {}
                _ => {
                    let (v, after) = self.value(at, Some(b']'), self.below(depth, 1)?)?;
                    out.push(v);
                    at = after - 1;
                }
            }
        }
    }

    fn inline_table(&self, mut at: usize, depth: usize) -> Option<(Value, usize)> {
        let mut out = json!({});
        // Where a value stands; the tables above it come from dotted keys.
        let mut taken: HashSet<Vec<String>> = HashSet::new();
        loop {
            at += 1;
            match self.b.get(at)? {
                b'}' => return Some((out, at + 1)),
                b',' => return None,
                b'#' => at = self.skip_comment(at)? - 1,
                b' ' | b'\t' | b'\n' | b'\r' => {}
                _ => {
                    let (key, start) = self.key(at, "=")?;
                    let mut slot = &mut out;
                    for (i, k) in key.iter().enumerate() {
                        if taken.contains(key.get(..=i)?) || (i + 1 == key.len() && slot.has(k)) {
                            return None;
                        }
                        slot = slot.as_object_mut()?.entry(k.as_str()).or_insert_with(|| json!({}));
                    }
                    let (v, after) = self.value(start, Some(b'}'), self.below(depth, key.len())?)?;
                    *slot = v;
                    taken.insert(key);
                    at = after - 1;
                }
            }
        }
    }
}

/// `parseValue` of a number, a boolean or a date.
fn scalar(s: &str) -> Option<Value> {
    match s {
        "true" => return Some(true.into()),
        "false" => return Some(false.into()),
        "-inf" => return Some(json!({ NUMBER: "-inf" })),
        "inf" | "+inf" => return Some(json!({ NUMBER: "inf" })),
        "nan" | "+nan" | "-nan" => return Some(json!({ NUMBER: "nan" })),
        "-0" => return Some(0.into()),
        _ => {}
    }
    let integer = re!(r"^((0x[0-9a-fA-F](_?[0-9a-fA-F])*)|(([+-]|0[ob])?\d(_?\d)*))$").test(s);
    if integer || re!(r"^[+-]?\d(_?\d)*(\.\d(_?\d)*)?([eE][+-]?\d(_?\d)*)?$").test(s) {
        if re!(r"^[+-]?0[0-9_]").test(s) {
            return None;
        }
        let n = num::parse_number(&s.replace('_', ""));
        if n.is_nan() || (integer && n.abs() > 9_007_199_254_740_991.0) {
            return None;
        }
        return Some(match n {
            f64::INFINITY => json!({ NUMBER: "inf" }),
            f64::NEG_INFINITY => json!({ NUMBER: "-inf" }),
            n => jsval::num(n),
        });
    }
    Some(json!({ DATE: toml_date(s)? }))
}

/// `new TomlDate(s).toISOString()`
fn toml_date(s: &str) -> Option<String> {
    let c = re!(r"^(\d{4}-\d{2}-\d{2})?[T ]?(?:(\d{2}):\d{2}(?::\d{2}(?:\.\d+)?)?)?(Z|[-+]\d{2}:\d{2})?$", "i").exec(s)?;
    let (has_date, has_time, offset) = (c.get(1).is_some(), c.get(2).is_some(), c.get(3));
    if !has_date && !has_time {
        return None;
    }
    let mut full = if has_date { s.to_string() } else { format!("0000-01-01T{s}") }.to_uppercase();
    if has_time {
        if full.get(10..11) == Some(" ") {
            full.replace_range(10..11, "T");
        }
        if c.s(2) > "23" {
            return None;
        }
        if offset.is_none() {
            full.push('Z');
        }
    }
    let ms = date::parse(&full)?;
    let iso = date::iso(ms);
    let part = |from: usize, to: usize| iso.get(from..to.min(iso.len())).map(str::to_string);
    match offset {
        _ if !has_time => part(0, 10),
        _ if !has_date => part(11, 23),
        None => part(0, iso.len() - 1),
        Some("Z") => Some(iso),
        Some(offset) => {
            let n = |from: usize, to: usize| offset.get(from..to).and_then(|s| s.parse::<i64>().ok()).unwrap_or(0);
            let minutes = n(1, 3) * 60 + n(4, 6);
            let local = ms + if offset.starts_with('-') { -minutes } else { minutes } * 60_000;
            Some(format!("{}{offset}", date::iso(local).trim_end_matches('Z')))
        }
    }
}

// ---- writing ----

/// `stringifyTOML(document)`
pub fn stringify(doc: &Document) -> Result<String> {
    let mut text = match &doc.value {
        Value::Object(m) => table(m, None, "")?,
        _ => return Err(type_error("stringify can only be called with an object")),
    };
    if !text.ends_with('\n') {
        text.push('\n');
    }
    // The text has its own end of line: without this the file would grow with every save.
    let end = doc.end.strip_prefix("\r\n").or_else(|| doc.end.strip_prefix('\n')).unwrap_or(&doc.end);
    Ok(format!("{}{text}{end}", doc.start))
}

fn bare_or_quoted(key: &str) -> String {
    let bare = !key.is_empty() && key.bytes().all(|c| c.is_ascii_alphanumeric() || c == b'-' || c == b'_');
    if bare { key.to_string() } else { quoted(key) }
}

fn quoted(s: &str) -> String {
    jsval::stringify(&s.into()).replace('\u{7f}', "\\u007f")
}

/// The items when `v` is an array, also one that properties were set on.
fn as_items(v: &Value) -> Option<&[Value]> {
    v.as_array().or_else(|| v.at(ARRAY).as_array()).map(Vec::as_slice)
}

/// The members when `v` is a table and not one of the special objects.
fn as_table(v: &Value) -> Option<&Map<String, Value>> {
    v.as_object().filter(|m| ![ARRAY, DATE, NUMBER].iter().any(|k| m.contains_key(*k)))
}

fn table(m: &Map<String, Value>, header: Option<&str>, prefix: &str) -> Result<String> {
    let mut own = String::new();
    let mut tables = String::new();
    for (key, v) in entries(m) {
        if v.is_null() {
            continue;
        }
        let key = bare_or_quoted(key);
        let path = if prefix.is_empty() { key.clone() } else { format!("{prefix}.{key}") };
        let children = as_items(v).filter(|a| !a.is_empty() && a.iter().all(|x| as_table(x).is_some()));
        if children.is_none() && as_table(v).is_none() {
            own += &format!("{key} = {}\n", inline(v)?);
            continue;
        }
        if !tables.is_empty() {
            tables.push('\n');
        }
        if let Some(m) = as_table(v) {
            tables += &table(m, Some(&path), &path)?;
        }
        for (i, m) in children.unwrap_or_default().iter().filter_map(as_table).enumerate() {
            tables += &format!("{}[[{path}]]\n{}", if i > 0 { "\n" } else { "" }, table(m, None, &path)?);
        }
    }
    if let Some(header) = header {
        if !own.is_empty() {
            own = format!("[{header}]\n{own}");
        } else if tables.is_empty() {
            own = format!("[{header}]");
        }
    }
    let gap = if own.is_empty() || tables.is_empty() { "" } else { "\n" };
    Ok(format!("{own}{gap}{tables}"))
}

fn inline(v: &Value) -> Result<String> {
    if let Some(items) = as_items(v) {
        if items.iter().any(Value::is_null) {
            return Err(type_error("arrays cannot contain null or undefined values"));
        }
        let items: Vec<String> = items.iter().map(inline).collect::<Result<_>>()?;
        return Ok(if items.is_empty() { "[]".into() } else { format!("[ {} ]", items.join(", ")) });
    }
    Ok(match v {
        Value::Null => return Err(type_error("Cannot convert undefined or null to object")),
        Value::String(s) => quoted(s),
        Value::Object(m) => {
            if let Some(special) = m.get(DATE).or_else(|| m.get(NUMBER)) {
                return Ok(special.text().to_string());
            }
            let pairs = entries(m).into_iter().map(|(k, x)| Ok(format!("{} = {}", bare_or_quoted(k), inline(x)?)));
            let pairs: Vec<String> = pairs.collect::<Result<_>>()?;
            if pairs.is_empty() { "{}".into() } else { format!("{{ {} }}", pairs.join(", ")) }
        }
        v => jsval::js_string(v),
    })
}
