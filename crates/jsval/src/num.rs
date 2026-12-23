//! JS number formatting and parsing.

use serde_json::{Number, Value};

const MAX_SAFE: f64 = 9_007_199_254_740_991.0;

/// `String(n)` for a JS number.
pub fn fmt_num(n: f64) -> String {
    ryu_js::Buffer::new().format(n).to_string()
}

/// A JS number as a JSON value. Integral values are stored as integers so they
/// print without a fraction everywhere; NaN and infinities become `null`, which
/// is what `JSON.stringify` writes for them.
pub fn num(n: f64) -> Value {
    if !n.is_finite() {
        return Value::Null;
    }
    if n.fract() == 0.0 && n.abs() <= MAX_SAFE {
        return Value::from(n as i64);
    }
    Number::from_f64(n).map_or(Value::Null, Value::Number)
}

/// `Number(text)`
pub fn parse_number(s: &str) -> f64 {
    let t = crate::text::trim(s);
    if t.is_empty() {
        return 0.0;
    }
    if t.len() > 2 && t.as_bytes()[0] == b'0' {
        let radix = match t.as_bytes()[1] {
            b'x' | b'X' => 16,
            b'o' | b'O' => 8,
            b'b' | b'B' => 2,
            _ => 0,
        };
        if radix != 0 {
            let mut acc = 0f64;
            for c in t[2..].chars() {
                match c.to_digit(radix) {
                    Some(d) => acc = acc * f64::from(radix) + f64::from(d),
                    None => return f64::NAN,
                }
            }
            return acc;
        }
    }
    match decimal_prefix(t) {
        Some(end) if end == t.len() => parse_decimal(t),
        _ => f64::NAN,
    }
}

/// `parseFloat(text)`
pub fn parse_float(s: &str) -> f64 {
    let t = crate::text::trim_start(s);
    match decimal_prefix(t) {
        Some(end) => parse_decimal(&t[..end]),
        None => f64::NAN,
    }
}

/// `parseInt(text, 10)`
pub fn parse_int(s: &str) -> f64 {
    parse_int_radix(s, 10)
}

pub fn parse_int_radix(s: &str, radix: u32) -> f64 {
    let t = crate::text::trim_start(s);
    let (neg, digits) = match t.as_bytes().first() {
        Some(b'-') => (true, &t[1..]),
        Some(b'+') => (false, &t[1..]),
        _ => (false, t),
    };
    let end = digits
        .find(|c: char| c.to_digit(radix).is_none())
        .unwrap_or(digits.len());
    if end == 0 {
        return f64::NAN;
    }
    let digits = &digits[..end];
    let v = if radix == 10 {
        digits.parse::<f64>().unwrap_or(f64::NAN)
    } else {
        digits.chars().fold(0f64, |a, c| {
            a * f64::from(radix) + f64::from(c.to_digit(radix).unwrap_or(0))
        })
    };
    if neg { -v } else { v }
}

fn parse_decimal(t: &str) -> f64 {
    let (sign, body) = match t.as_bytes().first() {
        Some(b'-') => (-1.0, &t[1..]),
        Some(b'+') => (1.0, &t[1..]),
        _ => (1.0, t),
    };
    if body == "Infinity" {
        return sign * f64::INFINITY;
    }
    // Rust accepts the same grammar once the sign and "Infinity" are gone,
    // including "5." and ".5".
    body.parse::<f64>().map_or(f64::NAN, |v| sign * v)
}

/// Length of the longest prefix that is a StrDecimalLiteral.
fn decimal_prefix(t: &str) -> Option<usize> {
    let b = t.as_bytes();
    let mut i = 0;
    if matches!(b.first(), Some(b'+' | b'-')) {
        i = 1;
    }
    if t[i..].starts_with("Infinity") {
        return Some(i + 8);
    }
    let int_start = i;
    while i < b.len() && b[i].is_ascii_digit() {
        i += 1;
    }
    let mut digits = i - int_start;
    if i < b.len() && b[i] == b'.' {
        let mut j = i + 1;
        while j < b.len() && b[j].is_ascii_digit() {
            j += 1;
        }
        let frac = j - i - 1;
        if digits > 0 || frac > 0 {
            digits += frac;
            i = j;
        }
    }
    if digits == 0 {
        return None;
    }
    if i < b.len() && (b[i] == b'e' || b[i] == b'E') {
        let mut j = i + 1;
        if j < b.len() && (b[j] == b'+' || b[j] == b'-') {
            j += 1;
        }
        let exp_start = j;
        while j < b.len() && b[j].is_ascii_digit() {
            j += 1;
        }
        if j > exp_start {
            i = j;
        }
    }
    Some(i)
}

/// `Math.round(n)` — halves round towards +Infinity.
pub fn round(n: f64) -> f64 {
    let f = n.floor();
    if n - f >= 0.5 { f + 1.0 } else { f }
}

/// `n.toFixed(digits)`
pub fn to_fixed(n: f64, digits: usize) -> String {
    if !n.is_finite() || n.abs() >= 1e21 {
        return fmt_num(n);
    }
    // JS rounds the exact binary value half up; Rust would round ties to even.
    let exact = format!("{:.1100}", n.abs());
    let cut = exact.len() - 1100 + digits;
    let up = exact.as_bytes()[cut] >= b'5';
    let mut out: Vec<u8> = exact.as_bytes()[..cut].to_vec();
    if up {
        let mut i = out.len();
        loop {
            if i == 0 {
                out.insert(0, b'1');
                break;
            }
            i -= 1;
            match out[i] {
                b'.' => {}
                b'9' => out[i] = b'0',
                _ => {
                    out[i] += 1;
                    break;
                }
            }
        }
    }
    if out.last() == Some(&b'.') {
        out.pop();
    }
    let s = String::from_utf8_lossy(&out);
    if n < 0.0 { format!("-{s}") } else { s.into_owned() }
}

/// `n.toString(radix)`, the algorithm V8 uses (`DoubleToRadixCString`).
pub fn to_radix(value: f64, radix: u32) -> String {
    const CHARS: &[u8; 36] = b"0123456789abcdefghijklmnopqrstuvwxyz";
    if value.is_nan() {
        return "NaN".into();
    }
    if value.is_infinite() {
        return if value > 0.0 { "Infinity" } else { "-Infinity" }.into();
    }
    let negative = value < 0.0;
    let value = value.abs();
    let r = f64::from(radix);
    let mut integer = value.floor();
    let mut fraction = value - integer;
    let mut delta = 0.5 * (value.next_up() - value);
    delta = delta.max(0f64.next_up());
    let mut frac: Vec<u8> = Vec::new();
    if fraction >= delta {
        loop {
            fraction *= r;
            delta *= r;
            let digit = fraction as usize;
            frac.push(CHARS[digit]);
            fraction -= digit as f64;
            if (fraction > 0.5 || (fraction == 0.5 && digit & 1 == 1)) && fraction + delta > 1.0 {
                loop {
                    match frac.pop() {
                        None => {
                            integer += 1.0;
                            break;
                        }
                        Some(c) => {
                            let d = (c as char).to_digit(36).unwrap_or(0);
                            if d + 1 < radix {
                                frac.push(CHARS[d as usize + 1]);
                                break;
                            }
                        }
                    }
                }
                break;
            }
            if fraction < delta {
                break;
            }
        }
    }
    let mut int: Vec<u8> = Vec::new();
    // Digits below the precision of the double are zero.
    while exponent(integer) > 0 {
        integer /= r;
        int.push(b'0');
    }
    loop {
        let rem = integer % r;
        int.push(CHARS[rem as usize]);
        integer = (integer - rem) / r;
        if integer <= 0.0 {
            break;
        }
    }
    int.reverse();
    let mut s = String::new();
    if negative {
        s.push('-');
    }
    s.push_str(std::str::from_utf8(&int).unwrap_or("0"));
    if !frac.is_empty() {
        s.push('.');
        s.push_str(std::str::from_utf8(&frac).unwrap_or(""));
    }
    s
}

/// Binary exponent of the double seen as `significand * 2^e` with a 53-bit
/// integer significand.
fn exponent(v: f64) -> i32 {
    let biased = ((v.to_bits() >> 52) & 0x7ff) as i32;
    if biased == 0 { -1074 } else { biased - 1075 }
}
