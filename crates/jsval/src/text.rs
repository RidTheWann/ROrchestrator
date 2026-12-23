//! String operations with JS (UTF-16) semantics.

/// `s.length`
pub fn len16(s: &str) -> usize {
    if s.is_ascii() {
        return s.len();
    }
    s.chars().map(char::len_utf16).sum()
}

/// WhiteSpace and LineTerminator as `String.prototype.trim` and `\s` see them.
pub fn is_ws(c: char) -> bool {
    matches!(c,
        '\t' | '\n' | '\u{0B}' | '\u{0C}' | '\r' | ' ' | '\u{A0}' | '\u{1680}'
        | '\u{2000}'..='\u{200A}' | '\u{2028}' | '\u{2029}' | '\u{202F}'
        | '\u{205F}' | '\u{3000}' | '\u{FEFF}')
}

pub fn trim(s: &str) -> &str {
    s.trim_matches(is_ws)
}
pub fn trim_start(s: &str) -> &str {
    s.trim_start_matches(is_ws)
}
pub fn trim_end(s: &str) -> &str {
    s.trim_end_matches(is_ws)
}

fn clamp(i: i64, len: usize) -> usize {
    if i < 0 {
        (len as i64 + i).max(0) as usize
    } else {
        (i as usize).min(len)
    }
}

/// `s.slice(start, end)` in UTF-16 units. A cut through a surrogate pair yields
/// U+FFFD, since a Rust string cannot hold a lone surrogate.
pub fn slice16(s: &str, start: i64, end: Option<i64>) -> String {
    let len = len16(s);
    let a = clamp(start, len);
    let b = end.map_or(len, |e| clamp(e, len));
    range16(s, a, b)
}

/// `s.substring(start, end)`
pub fn substring16(s: &str, start: i64, end: Option<i64>) -> String {
    let len = len16(s);
    let a = start.clamp(0, len as i64) as usize;
    let b = end.map_or(len, |e| e.clamp(0, len as i64) as usize);
    range16(s, a.min(b), a.max(b))
}

fn range16(s: &str, a: usize, b: usize) -> String {
    if a >= b {
        return String::new();
    }
    if s.is_ascii() {
        return s[a..b].to_string();
    }
    let mut out = String::new();
    let mut pos = 0;
    for c in s.chars() {
        let n = c.len_utf16();
        if pos >= b {
            break;
        }
        if pos >= a && pos + n <= b {
            out.push(c);
        } else if pos + n > a {
            out.push('\u{FFFD}');
        }
        pos += n;
    }
    out
}

/// Byte offset of a UTF-16 index, when it falls on a character boundary.
pub fn byte_index(s: &str, idx16: usize) -> usize {
    if s.is_ascii() {
        return idx16.min(s.len());
    }
    let mut pos = 0;
    for (i, c) in s.char_indices() {
        if pos >= idx16 {
            return i;
        }
        pos += c.len_utf16();
    }
    s.len()
}

/// `s.padStart(width, fill)` for a single-character fill.
pub fn pad_start(s: &str, width: usize, fill: char) -> String {
    let n = len16(s);
    let mut out: String = std::iter::repeat_n(fill, width.saturating_sub(n)).collect();
    out.push_str(s);
    out
}

pub fn pad_end(s: &str, width: usize, fill: char) -> String {
    let n = len16(s);
    let mut out = s.to_string();
    out.extend(std::iter::repeat_n(fill, width.saturating_sub(n)));
    out
}

/// `encodeURIComponent(s)`
pub fn encode_uri_component(s: &str) -> String {
    encode_with(s, b"-_.!~*'()")
}

/// `encodeURI(s)`
pub fn encode_uri(s: &str) -> String {
    encode_with(s, b"-_.!~*'();/?:@&=+$,#")
}

fn encode_with(s: &str, keep: &[u8]) -> String {
    let mut out = String::with_capacity(s.len());
    for &b in s.as_bytes() {
        if b.is_ascii_alphanumeric() || keep.contains(&b) {
            out.push(b as char);
        } else {
            out.push_str(&format!("%{b:02X}"));
        }
    }
    out
}

/// `decodeURIComponent(s)`; `None` where JS throws `URIError`.
pub fn decode_uri_component(s: &str) -> Option<String> {
    let b = s.as_bytes();
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        if b[i] == b'%' {
            let hex = s.get(i + 1..i + 3)?;
            if !hex.bytes().all(|c| c.is_ascii_hexdigit()) {
                return None;
            }
            out.push(u8::from_str_radix(hex, 16).ok()?);
            i += 3;
        } else {
            out.push(b[i]);
            i += 1;
        }
    }
    String::from_utf8(out).ok()
}
