//! `hermes-settings/hermesYaml.js`: edits Hermes' `config.yaml` and `.env` as
//! text, so that the rest of the file stays as it is.

use jsval::{Js, JsMut, Re, Value, json, re, trim};

const KEY_REF: &str = "${OPENAI_API_KEY}";

/// `model:` on a line of its own, with what is indented below it.
fn model_block() -> &'static Re {
    re!(r"^model:[ \t]*\r?\n((?:[ \t]+.*\r?\n?|[ \t]*\r?\n)*)", "m")
}

/// `model: ""`, as a fresh install has it.
fn model_scalar() -> &'static Re {
    re!(r"^model:[ \t]*[^\r\n]*\r?\n?", "m")
}

fn delegation_block() -> &'static Re {
    re!(r"^delegation:[ \t]*\r?\n((?:[ \t]+.*\r?\n?|[ \t]*\r?\n)*)", "m")
}

fn aux_block() -> &'static Re {
    re!(r"^auxiliary:[ \t]*\r?\n((?:(?:[ \t]+.*\r?\n?)|(?:[ \t]*\r?\n))*)", "m")
}

fn stt_block() -> &'static Re {
    re!(r"^stt:[ \t]*\r?\n((?:[ \t]+.*\r?\n?|[ \t]*\r?\n)*)", "m")
}

fn stt_openai() -> &'static Re {
    re!(r"^  openai:[ \t]*\r?\n((?:(?:[ \t]{4,}.*\r?\n?)|(?:[ \t]*\r?\n))*)", "m")
}

/// `role` has no special characters: see [`is_role`].
fn aux_role(role: &str) -> Re {
    Re::new(&format!(r"^  {role}:[ \t]*\r?\n(?:(?:[ \t]{{4,}}.*\r?\n?)|(?:[ \t]*\r?\n))*"), "m")
}

/// Names that mean themselves in a pattern. The JS puts any text from the
/// request into one.
pub fn is_role(role: &str) -> bool {
    re!(r"^[\w -]+$").test(role)
}

pub fn build_model(model: &str, url: &str) -> String {
    format!("model:\n  default: \"{model}\"\n  provider: \"custom\"\n  base_url: \"{url}\"\n  api_key: {KEY_REF}\n")
}

pub fn build_delegation(model: &str, url: &str) -> String {
    format!("delegation:\n  model: \"{model}\"\n  provider: \"custom\"\n  base_url: \"{url}\"\n  api_key: {KEY_REF}\n")
}

pub fn build_aux_role(role: &str, model: &str, url: &str) -> String {
    format!(
        "  {role}:\n    provider: \"custom\"\n    model: \"{model}\"\n    base_url: \"{url}\"\n    api_key: {KEY_REF}\n"
    )
}

/// The values of `keys` in an indented block.
fn fields(body: &str, keys: &[&str]) -> Value {
    let value = |key: &str| {
        let found = Re::new(&format!(r#"^[ \t]+{key}:[ \t]*["']?([^"'\r\n]+)["']?"#), "m").exec(body)?;
        Some(trim(found.s(1)).to_string())
    };
    keys.iter().map(|key| (key.to_string(), Value::from(value(key)))).collect()
}

/// `null` without such a block.
pub fn parse_model(yaml: &str) -> Value {
    let block = model_block().exec(yaml);
    block.map_or(Value::Null, |c| fields(c.s(1), &["default", "provider", "base_url", "api_key"]))
}

pub fn parse_delegation(yaml: &str) -> Value {
    delegation_block().exec(yaml).map_or(Value::Null, |c| fields(c.s(1), &["model", "provider", "base_url"]))
}

/// `{ role: { model, provider, base_url } }`
pub fn parse_aux_roles(yaml: &str) -> Value {
    let Some(block) = aux_block().exec(yaml) else { return json!({}) };
    let roles = re!(r"^  ([A-Za-z0-9_]+):[ \t]*\r?\n((?:(?:[ \t]{4,}.*\r?\n?)|(?:[ \t]*\r?\n))*)", "gm");
    let found = roles.all(block.s(1));
    found.iter().map(|c| (c.s(1).to_string(), fields(c.s(2), &["model", "provider", "base_url"]))).collect()
}

/// Puts `block` at the end, on a line of its own.
fn append(yaml: &str, block: &str) -> String {
    let end = if yaml.is_empty() || yaml.ends_with('\n') { "" } else { "\n" };
    format!("{yaml}{end}{block}")
}

fn without_first_blank_lines(yaml: &str) -> String {
    yaml.trim_start_matches('\n').to_string()
}

pub fn upsert_model(yaml: &str, block: &str) -> String {
    // A scalar left in place would be a second `model` key.
    match [model_block(), model_scalar()].iter().find(|re| re.test(yaml)) {
        Some(re) => re.sub(yaml, block),
        None if yaml.is_empty() => block.to_string(),
        None => format!("{block}\n{yaml}"),
    }
}

pub fn remove_model(yaml: &str) -> String {
    match [model_block(), model_scalar()].iter().find(|re| re.test(yaml)) {
        Some(re) => without_first_blank_lines(&re.sub(yaml, "")),
        None => yaml.to_string(),
    }
}

pub fn upsert_delegation(yaml: &str, block: &str) -> String {
    if delegation_block().test(yaml) { delegation_block().sub(yaml, block) } else { append(yaml, block) }
}

pub fn remove_delegation(yaml: &str) -> String {
    delegation_block().sub(yaml, "")
}

pub fn upsert_aux_role(yaml: &str, role: &str, block: &str) -> String {
    let Some(found) = aux_block().exec(yaml) else {
        return append(yaml, &format!("auxiliary:\n{block}"));
    };
    let (body, re) = (found.s(1), aux_role(role));
    let body = if re.test(body) { re.sub(body, block) } else { format!("{body}{block}") };
    aux_block().sub(yaml, &format!("auxiliary:\n{body}"))
}

pub fn remove_aux_role(yaml: &str, role: &str) -> String {
    let Some(found) = aux_block().exec(yaml) else { return yaml.to_string() };
    let body = aux_role(role).sub(found.s(1), "");
    let block = if trim(&body).is_empty() { String::new() } else { format!("auxiliary:\n{body}") };
    aux_block().sub(yaml, &block)
}

pub fn upsert_env(env: &str, key: &str, value: &str) -> String {
    let line = format!("{key}={value}");
    let re = Re::new(&format!("^{key}=.*$"), "m");
    if re.test(env) { re.sub(env, &line) } else { append(env, &format!("{line}\n")) }
}

/// Points at this machine.
pub fn has_rorchestrator(block: &Value) -> bool {
    is_custom(block) && re!(r"localhost|127\.0\.0\.1|0\.0\.0\.0").test(block.at("base_url").text())
}

/// Written by us, for any address.
pub fn is_custom(block: &Value) -> bool {
    block.at("provider").eq_str("custom")
}

/// The speech-to-text section; `null` without one.
pub fn parse_stt(yaml: &str) -> Value {
    let Some(block) = stt_block().exec(yaml) else { return Value::Null };
    let unquoted = |v: &str| trim(&re!(r#"^[ \t]*["']|["'][ \t]*$"#, "g").sub(v, "")).to_string();
    let (mut direct, mut openai) = (json!({}), json!({}));
    let mut in_openai = false;
    for line in re!(r"\r?\n").split(block.s(1)) {
        if re!(r"^  \S").test(&line) {
            let field = re!(r"^  ([A-Za-z0-9_]+):[ \t]*(.*)$").exec(&line);
            in_openai = field.as_ref().is_some_and(|c| c.s(1) == "openai" && c.s(2).is_empty());
            if let Some(c) = field.filter(|c| !c.s(2).is_empty()) {
                direct.set(c.s(1), unquoted(c.s(2)));
            }
        } else if in_openai && re!(r"^ {4,}\S").test(&line) {
            let field = re!(r"^ {4,}([A-Za-z0-9_]+):[ \t]*(.*)$").exec(&line);
            if let Some(c) = field.filter(|c| !c.s(2).is_empty()) {
                openai.set(c.s(1), unquoted(c.s(2)));
            }
        }
    }
    json!({
        "enabled": direct.at("enabled"),
        "provider": direct.at("provider"),
        "model": openai.at("model"),
        "base_url": openai.at("base_url"),
        "api_key": openai.at("api_key"),
    })
}

/// Ours have the reference to the key in `.env`; the user's own have a key.
pub fn is_rorchestrator_stt(stt: &Value) -> bool {
    stt.at("provider").eq_str("openai") && stt.at("base_url").truthy() && stt.at("api_key").eq_str(KEY_REF)
}

/// Sets `key` among the lines with this indentation.
fn upsert_line(body: &str, indent: &str, key: &str, value: &str) -> String {
    let re = Re::new(&format!(r"^{indent}{key}:[^\r\n]*"), "m");
    let line = format!("{indent}{key}: {value}");
    if re.test(body) { re.sub(body, &line) } else { append(body, &format!("{line}\n")) }
}

fn upsert_stt_openai(body: &str, key: &str, value: &str) -> String {
    match stt_openai().exec(body) {
        None => append(body, &format!("  openai:\n    {key}: {value}\n")),
        Some(found) => {
            let inner = upsert_line(found.s(1), "    ", key, value);
            stt_openai().sub(body, &format!("  openai:\n{inner}"))
        }
    }
}

pub fn upsert_stt(yaml: &str, model: &str, url: &str) -> String {
    let (model, url) = (format!("\"{model}\""), format!("\"{url}\""));
    let Some(found) = stt_block().exec(yaml) else {
        let block = format!(
            "stt:\n  enabled: true\n  provider: \"openai\"\n  openai:\n    model: {model}\n    base_url: {url}\n    api_key: {KEY_REF}\n"
        );
        return append(yaml, &block);
    };
    let mut body = upsert_line(found.s(1), "  ", "enabled", "true");
    body = upsert_line(&body, "  ", "provider", "\"openai\"");
    for (key, value) in [("model", model.as_str()), ("base_url", &url), ("api_key", KEY_REF)] {
        body = upsert_stt_openai(&body, key, value);
    }
    stt_block().sub(yaml, &format!("stt:\n{body}"))
}

/// Takes out only what [`upsert_stt`] writes.
pub fn remove_stt(yaml: &str) -> String {
    let Some(found) = stt_block().exec(yaml) else { return yaml.to_string() };
    let body = re!(r#"^  enabled:[ \t]*["']?true["']?[ \t]*\r?\n?"#, "m").sub(found.s(1), "");
    let mut body = re!(r#"^  provider:[ \t]*["']?openai["']?[ \t]*\r?\n?"#, "m").sub(&body, "");
    if let Some(found) = stt_openai().exec(&body) {
        let mut inner = found.s(1).to_string();
        for key in ["model", "base_url", "api_key"] {
            inner = Re::new(&format!(r"^ {{4}}{key}:[^\r\n]*\r?\n?"), "m").sub(&inner, "");
        }
        let block = if trim(&inner).is_empty() { String::new() } else { format!("  openai:\n{inner}") };
        body = stt_openai().sub(&body, &block);
    }
    if trim(&body).is_empty() {
        return without_first_blank_lines(&stt_block().sub(yaml, ""));
    }
    stt_block().sub(yaml, &format!("stt:\n{body}"))
}
