//! Claude thinking signature validation (`utils/claudeSignature.js`).
//!
//! E-form: base64 whose first byte is 0x12. R-form: the same, encoded twice.
//! C-form (newest models): base64 of a protobuf envelope, checked field by field.
//! A cache prefix ("...#") is dropped first.

use base64::Engine;
use base64::alphabet::STANDARD as ALPHABET;
use base64::engine::general_purpose::{GeneralPurpose, GeneralPurposeConfig, STANDARD};
use base64::engine::DecodePaddingMode;
use jsval::re;

const MAX_LEN: usize = 32 * 1024 * 1024;
const MARKER: u8 = 0x12;

fn strip_cache_prefix(raw: &str) -> &str {
    let sig = jsval::trim(raw);
    sig.split_once('#').map_or(sig, |(_, s)| jsval::trim(s))
}

/// `isValidClaudeSignature(sig)`
pub fn is_valid_claude_signature(raw: &str) -> bool {
    let sig = strip_cache_prefix(raw);
    if jsval::len16(sig) > MAX_LEN {
        return false;
    }
    match sig.as_bytes().first() {
        Some(b'E') => decode_loose(sig.as_bytes()).first() == Some(&MARKER),
        Some(b'R') => {
            let outer = decode_loose(sig.as_bytes());
            outer.first() == Some(&b'E') && decode_loose(&outer).first() == Some(&MARKER)
        }
        Some(b'C') => STANDARD.decode(sig).is_ok_and(|d| is_valid_envelope(&d).is_some()),
        _ => false,
    }
}

/// `Buffer.from(s, "base64")`: skips characters outside the alphabet, accepts
/// the URL-safe one, stops at the first `=`.
fn decode_loose(s: &[u8]) -> Vec<u8> {
    const LOOSE: GeneralPurpose = GeneralPurpose::new(
        &ALPHABET,
        GeneralPurposeConfig::new()
            .with_decode_padding_mode(DecodePaddingMode::Indifferent)
            .with_decode_allow_trailing_bits(true),
    );
    let mut clean: Vec<u8> = s
        .iter()
        .take_while(|b| **b != b'=')
        .filter_map(|b| match b {
            b'-' => Some(b'+'),
            b'_' => Some(b'/'),
            b if b.is_ascii_alphanumeric() || matches!(b, b'+' | b'/') => Some(*b),
            _ => None,
        })
        .collect();
    if clean.len() % 4 == 1 {
        clean.pop();
    }
    LOOSE.decode(clean).unwrap_or_default()
}

enum Field<'a> {
    Varint(u128),
    Bytes(&'a [u8]),
    Fixed,
}

fn varint(buf: &[u8], pos: &mut usize) -> Option<u128> {
    let mut value = 0u128;
    for shift in 0..10 {
        let b = *buf.get(*pos)?;
        *pos += 1;
        value |= u128::from(b & 0x7f) << (7 * shift);
        if b < 0x80 {
            return Some(value);
        }
    }
    None
}

fn take<'a>(buf: &'a [u8], pos: &mut usize, n: usize) -> Option<&'a [u8]> {
    let part = buf.get(*pos..pos.checked_add(n)?)?;
    *pos += n;
    Some(part)
}

/// The top-level fields; `None` on any malformed tag or length.
fn fields(buf: &[u8]) -> Option<Vec<(u128, Field<'_>)>> {
    let mut out = Vec::new();
    let mut pos = 0;
    while pos < buf.len() {
        let tag = varint(buf, &mut pos)?;
        if tag >> 3 == 0 {
            return None;
        }
        let value = match tag & 7 {
            0 => Field::Varint(varint(buf, &mut pos)?),
            1 => take(buf, &mut pos, 8).map(|_| Field::Fixed)?,
            2 => {
                let n = usize::try_from(varint(buf, &mut pos)?).ok()?;
                Field::Bytes(take(buf, &mut pos, n)?)
            }
            5 => take(buf, &mut pos, 4).map(|_| Field::Fixed)?,
            _ => return None,
        };
        out.push((tag >> 3, value));
    }
    Some(out)
}

/// `inspectClaudeCaisPayload`: envelope, container, channel block.
fn is_valid_envelope(decoded: &[u8]) -> Option<()> {
    if decoded.first() != Some(&0x08) {
        return None;
    }
    let (mut version, mut container) = (0, None);
    for f in fields(decoded)? {
        match f {
            (1, Field::Varint(v)) => version = v,
            (2, Field::Bytes(b)) => container = Some(b),
            (3, Field::Varint(_)) => {}
            (1..=3, _) => return None,
            _ => {}
        }
    }
    let (mut channel, mut container_signed) = (None, false);
    for f in fields(container?)? {
        match f {
            (1, Field::Bytes(b)) => channel = Some(b),
            (5, Field::Bytes(b)) => container_signed = !b.is_empty(),
            (1 | 5, _) => return None,
            _ => {}
        }
    }
    let (mut id, mut signed, mut model, mut kind) = (false, false, false, "");
    let mut texts: Vec<(u128, &str)> = Vec::new();
    for f in fields(channel?)? {
        match f {
            (1, Field::Varint(_)) => id = true,
            (2 | 3 | 7, Field::Varint(_)) => {}
            (5, Field::Bytes(b)) if !b.is_empty() => signed = true,
            (n @ (6 | 8 | 11), Field::Bytes(b)) => texts.push((n, std::str::from_utf8(b).ok()?)),
            (1 | 2 | 3 | 5 | 6 | 7 | 8 | 11, _) => return None,
            _ => {}
        }
    }
    for (n, text) in texts {
        // TextDecoder drops a leading BOM.
        let text = text.strip_prefix('\u{FEFF}').unwrap_or(text);
        match n {
            6 if text.starts_with("claude-") => model = true,
            8 => kind = text,
            11 if re!("^[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}$", "i").test(text) => {}
            _ => return None,
        }
    }
    let newer = version >= 4;
    let ok = id
        && (signed || (newer && container_signed))
        && if newer { matches!(kind, "thinking" | "narration") } else { model };
    ok.then_some(())
}
