//! Tool schema constraints Codex rejects (`utils/codexToolSchema.js`).

use jsval::{Value, re};

/// `\p{...}` behind an even number of backslashes: an escaped backslash
/// followed by a literal "p" is fine.
fn has_unicode_property_escape(pattern: &str) -> bool {
    re!(r"(^|[^\\])(\\\\)*\\[pP]\{").test(pattern)
}

fn has_lookaround(pattern: &str) -> bool {
    let mut in_class = false;
    let mut chars = pattern.char_indices();
    while let Some((i, c)) = chars.next() {
        match c {
            '\\' => {
                chars.next();
            }
            ']' if in_class => in_class = false,
            _ if in_class => {}
            '[' => in_class = true,
            '(' if ["(?=", "(?!", "(?<=", "(?<!"].iter().any(|p| pattern[i..].starts_with(p)) => {
                return true;
            }
            _ => {}
        }
    }
    false
}

/// `stripCodexUnsupportedPatterns(schema, stats)`: returns how many
/// constraints were removed. Schema maps keep their keys and `default`/`enum`
/// data stays as it is.
pub fn strip_unsupported_patterns(schema: &mut Value) -> usize {
    match schema {
        Value::Array(items) => items.iter_mut().map(strip_unsupported_patterns).sum(),
        Value::Object(node) => {
            let before = node.len();
            node.retain(|k, v| {
                let bad_pattern = || {
                    v.as_str().is_some_and(|p| has_unicode_property_escape(p) || has_lookaround(p))
                };
                k != "uniqueItems" && !(k == "pattern" && bad_pattern())
            });
            let mut removed = before - node.len();
            for (k, v) in node.iter_mut() {
                removed += match (k.as_str(), v) {
                    ("properties" | "$defs" | "definitions", Value::Object(map)) => {
                        map.values_mut().map(strip_unsupported_patterns).sum()
                    }
                    ("default" | "enum", _) => 0,
                    (_, v) => strip_unsupported_patterns(v),
                };
            }
            removed
        }
        _ => 0,
    }
}
