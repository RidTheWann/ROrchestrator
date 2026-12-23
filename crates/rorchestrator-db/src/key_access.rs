//! What an API key may call (`shared/utils/keyAccess.js`,
//! `shared/constants/keyAccess.js`). An access object is
//! `{restricted: bool, allow: [string]}`.

use jsval::{Js, Value, json, len16, trim};
use std::collections::HashSet;

pub const MAX_ENTRIES: usize = 200;
pub const MAX_ENTRY_LENGTH: usize = 256;

/// `KEY_ACCESS_UNRESTRICTED`
pub fn unrestricted() -> Value {
    json!({"restricted": false, "allow": []})
}

/// Client-facing 403 text. Names only what the client itself sent.
pub fn denied_message(requested: &str) -> String {
    format!("This API key is not allowed to use model \"{requested}\"")
}

/// `normalizeAllowList(list)`: trimmed, without blanks and case-insensitive
/// duplicates.
pub fn normalize_allow_list(list: &Value) -> Vec<String> {
    let mut seen = HashSet::new();
    list.items()
        .iter()
        .filter_map(Value::as_str)
        .map(trim)
        .filter(|e| !e.is_empty() && seen.insert(e.to_lowercase()))
        .map(String::from)
        .collect()
}

/// `keyAccessFromColumns(...)`. Fails closed: an unreadable allow list leaves a
/// restricted key with nothing, never unrestricted.
pub fn from_columns(restricted: &Value, allow: &Value) -> Value {
    if restricted.as_f64() != Some(1.0) && restricted != &Value::Bool(true) {
        return unrestricted();
    }
    let list = jsval::parse(allow.text()).unwrap_or_default();
    json!({"restricted": true, "allow": normalize_allow_list(&list)})
}

/// `keyAccessToColumns(access)`: `(accessRestricted, accessAllow)`.
pub fn to_columns(access: &Value) -> (i64, String) {
    let restricted = access.at("restricted").truthy();
    let allow = if restricted { normalize_allow_list(access.at("allow")) } else { vec![] };
    (i64::from(restricted), jsval::stringify(&json!(allow)))
}

/// `validateKeyAccessInput(input)`: rejects rather than repairs.
pub fn validate_input(input: &Value) -> Result<Value, String> {
    let Some(m) = input.as_object() else {
        return Err("access must be an object { restricted, allow }".into());
    };
    let extra: Vec<&str> = m.keys().map(String::as_str).filter(|k| !matches!(*k, "restricted" | "allow")).collect();
    if !extra.is_empty() {
        return Err(format!("access: unexpected field(s) {}", extra.join(", ")));
    }
    let Some(restricted) = input.at("restricted").as_bool() else {
        return Err("access.restricted must be a boolean".into());
    };
    let empty = json!([]);
    let allow = input.get("allow").unwrap_or(&empty);
    if !allow.is_array() || allow.items().iter().any(|e| !e.is_string()) {
        return Err("access.allow must be an array of strings".into());
    }
    if allow.items().len() > MAX_ENTRIES {
        return Err(format!("access.allow has more than {MAX_ENTRIES} entries"));
    }
    if allow.items().iter().any(|e| len16(trim(e.text())) > MAX_ENTRY_LENGTH) {
        return Err(format!("access.allow entries must be at most {MAX_ENTRY_LENGTH} characters"));
    }
    Ok(json!({"restricted": restricted, "allow": normalize_allow_list(allow)}))
}
