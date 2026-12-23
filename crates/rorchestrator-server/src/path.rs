//! Canonicalize request paths once before applying authorization and routing.

#[derive(Debug, PartialEq)]
pub enum Resolved {
    /// `client` is the path as the client meant it, `route` the one after rewrites.
    Path { client: String, route: String },
    /// 308 to the cleaned path, like Next does for `//`, `\` and a trailing slash.
    Redirect(String),
    /// Dot segments or a broken percent escape. Real clients never send these.
    Bad,
}

pub fn resolve(raw: &str) -> Resolved {
    if !raw.starts_with('/') {
        return Resolved::Bad;
    }
    if raw.contains('\\') || raw.contains("//") {
        return Resolved::Redirect(collapse_slashes(raw));
    }
    let Some(path) = canonical(raw) else {
        return Resolved::Bad;
    };
    if path.split('/').any(|s| s == "." || s == "..") {
        return Resolved::Bad;
    }
    if path.len() > 1 && path.ends_with('/') {
        return Resolved::Redirect(path.trim_end_matches('/').to_string());
    }
    let (client, route) = rewrite(&path);
    Resolved::Path { client, route }
}

fn collapse_slashes(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    for c in raw.chars() {
        let c = if c == '\\' { '/' } else { c };
        if c != '/' || !out.ends_with('/') {
            out.push(c);
        }
    }
    out
}

/// Decodes escapes of characters that never need one (`%61` is `a`) and
/// normalises the rest; `%2F` stays escaped, so it can never split a segment.
fn canonical(raw: &str) -> Option<String> {
    let mut out = String::with_capacity(raw.len());
    let mut bytes = raw.bytes();
    while let Some(b) = bytes.next() {
        if b == b'%' {
            let hi = char::from(bytes.next()?).to_digit(16)?;
            let lo = char::from(bytes.next()?).to_digit(16)?;
            let c = char::from_u32(hi * 16 + lo)?;
            if c.is_ascii_alphanumeric() || matches!(c, '-' | '.' | '_' | '~') {
                out.push(c);
            } else {
                out.push_str(&format!("%{hi:X}{lo:X}"));
            }
        } else if b.is_ascii() {
            out.push(char::from(b));
        } else {
            out.push_str(&format!("%{b:02X}"));
        }
    }
    Some(out)
}

/// Next matches rewrite sources without regard to case (`/V1/models` works), so
/// the source prefix is lowercased here before anything judges it.
fn rewrite(path: &str) -> (String, String) {
    let rest_after = |prefix: &str| -> Option<&str> {
        let (head, rest) = path.split_at_checked(prefix.len())?;
        (head.eq_ignore_ascii_case(prefix) && (rest.is_empty() || rest.starts_with('/'))).then_some(rest)
    };
    for (source, destination) in [("/v1/v1", "/api/v1"), ("/v1beta", "/api/v1beta"), ("/v1", "/api/v1")] {
        if let Some(rest) = rest_after(source) {
            return (format!("{source}{rest}"), format!("{destination}{rest}"));
        }
    }
    if let Some(rest) = rest_after("/codex") {
        return (format!("/codex{rest}"), "/api/v1/responses".into());
    }
    for (source, destination) in [("/responses", "/api/v1/responses"), ("/systemone", "/api/v1/systemone")] {
        if rest_after(source) == Some("") {
            return (source.into(), destination.into());
        }
    }
    (path.into(), path.into())
}
