//! `api/cli-tools/grok-build-settings` and `src/lib/grokBuildConfig.js`:
//! `~/.grok/config.toml`, edited as text so that everything else stays.

use super::files::{home, installed, join, make_dir, read_if_any, replace_text, string, write};
use super::{Reply, Result, attempt, bad, ok, parse_body, path_text, resolve_api_key, with_v1};
use jsval::{Js, JsMut, Re, Value, js_string, json, num, re, to_number, trim};
use rorchestrator_providers::capabilities::capabilities_for;
use std::path::PathBuf;

const MAIN: &str = "rorchestrator";
pub const SUBAGENTS: [&str; 3] = ["general-purpose", "explore", "plan"];
const SUBAGENT_SECTION: &str = "subagents.models";
const UNSET: &str = "__rorchestrator_unset__";
/// The name that 9Router used in all of these places. What it wrote becomes ours.
const LEGACY: &str = "9router";

/// `JSON.stringify(String(value))`
fn quoted(value: &str) -> String {
    jsval::stringify(&value.into())
}

/// The names and keys here are our own: only dots need escaping.
fn section_re(section: &str) -> Re {
    let name = section.replace('.', r"\.");
    Re::new(&format!(r"^\[{name}\][ \t]*\r?\n((?:(?!\[)[^\r\n]*\r?\n?)*)"), "m")
}

fn slot_of(kind: &str) -> String {
    format!("{MAIN}-{kind}")
}

fn previous_default_re() -> &'static Re {
    re!(r#"^# rorchestrator-prev-default = "([^"]*)"[ \t]*\r?\n?"#, "m")
}

fn previous_subagent_re(kind: &str) -> Re {
    Re::new(&format!(r#"^# rorchestrator-prev-subagent-{kind} = "([^"]*)"[ \t]*\r?\n?"#), "m")
}

fn collapse_blank_lines(toml: &str) -> String {
    re!(r"\n{3,}", "g").sub(toml, "\n\n")
}

/// Appends on a line of its own.
fn end_line(toml: &str) -> String {
    if toml.is_empty() || toml.ends_with('\n') { toml.to_string() } else { format!("{toml}\n") }
}

fn field(toml: &str, section: &str, key: &str) -> Option<String> {
    let section = section_re(section).exec(toml)?;
    let field = Re::new(&format!(r#"^[ \t]*{key}[ \t]*=[ \t]*"([^"]*)""#), "m").exec(section.s(1))?;
    Some(field.s(1).to_string())
}

fn number_field(toml: &str, section: &str, key: &str) -> f64 {
    let field = Re::new(&format!(r"^[ \t]*{key}[ \t]*=[ \t]*([0-9]+(?:\.[0-9]+)?)"), "m");
    let found = section_re(section).exec(toml).and_then(|s| field.exec(s.s(1)).map(|f| to_number(&f.s(1).into())));
    found.unwrap_or(f64::NAN)
}

fn set_field(toml: &str, section: &str, key: &str, value: &str) -> String {
    let line = format!("{key} = {}", quoted(value));
    let Some(found) = section_re(section).exec(toml) else {
        return format!("{}\n[{section}]\n{line}\n", end_line(toml));
    };
    let body = found.s(1);
    let field = Re::new(&format!(r#"^[ \t]*{key}[ \t]*=[ \t]*"[^"]*""#), "m");
    let body = if field.test(body) { field.sub(body, &line) } else { format!("{line}\n{body}") };
    replace_text(toml, found.s(0), &format!("[{section}]\n{body}"))
}

fn delete_field(toml: &str, section: &str, key: &str) -> String {
    let Some(found) = section_re(section).exec(toml) else { return toml.to_string() };
    let body = Re::new(&format!(r"^[ \t]*{key}[ \t]*=[^\r\n]*\r?\n?"), "m").sub(found.s(1), "");
    if trim(&body).is_empty() {
        return collapse_blank_lines(&replace_text(toml, found.s(0), ""));
    }
    replace_text(toml, found.s(0), &format!("[{section}]\n{body}"))
}

fn parse_model(toml: &str, slot: &str) -> Value {
    let section = format!("model.{slot}");
    let Some(found) = section_re(&section).exec(toml) else { return Value::Null };
    let text = |key| field(toml, &section, key);
    let window = number_field(toml, &section, "context_window");
    json!({
        "model": text("model"),
        "base_url": text("base_url"),
        "name": text("name"),
        "api_key": text("api_key"),
        "api_backend": text("api_backend"),
        "context_window": if window > 0.0 { num(window) } else { Value::Null },
        "raw": found.s(1),
    })
}

struct Model<'a> {
    id: &'a str,
    url: &'a str,
    key: &'a str,
    window: f64,
}

fn upsert_model(toml: &str, slot: &str, name: &str, m: &Model) -> String {
    let mut section = format!(
        "[model.{slot}]\nmodel = {}\nbase_url = {}\nname = {}\ndescription = \"Routed via ROrchestrator gateway\"\napi_backend = \"chat_completions\"\n",
        quoted(m.id),
        quoted(m.url),
        quoted(name)
    );
    if !m.key.is_empty() {
        section += &format!("api_key = {}\n", quoted(m.key));
    }
    if m.window.is_finite() && m.window > 0.0 {
        section += &format!("context_window = {}\n", js_string(&num(m.window.floor())));
    }
    let found = section_re(&format!("model.{slot}"));
    if found.test(toml) { found.sub(toml, &section) } else { format!("{}\n{section}", end_line(toml)) }
}

fn remove_model(toml: &str, slot: &str) -> String {
    collapse_blank_lines(&section_re(&format!("model.{slot}")).sub(toml, ""))
}

/// A comment that remembers a value, above our section or at the end.
fn insert_marker(toml: &str, marker: &str) -> String {
    let main = section_re(&format!("model.{MAIN}"));
    if main.test(toml) { main.replace(toml, |c| format!("{marker}{}", c.s(0))) } else { format!("{}{marker}", end_line(toml)) }
}

fn remember_default(toml: &str) -> String {
    match field(toml, "models", "default") {
        Some(current) if !current.is_empty() && current != MAIN && !previous_default_re().test(toml) => {
            insert_marker(toml, &format!("# rorchestrator-prev-default = {}\n", quoted(&current)))
        }
        _ => toml.to_string(),
    }
}

fn restore_default(toml: &str) -> String {
    let found = previous_default_re().exec(toml);
    let previous = found.as_ref().map(|c| c.s(1)).filter(|p| !p.is_empty()).unwrap_or("grok-build");
    let next = previous_default_re().sub(toml, "");
    if field(&next, "models", "default").as_deref() == Some(MAIN) { set_field(&next, "models", "default", previous) } else { next }
}

fn remember_subagent(toml: &str, kind: &str) -> String {
    if previous_subagent_re(kind).test(toml) {
        return toml.to_string();
    }
    let previous = field(toml, SUBAGENT_SECTION, kind);
    let previous = quoted(previous.as_deref().unwrap_or(UNSET));
    insert_marker(toml, &format!("# rorchestrator-prev-subagent-{kind} = {previous}\n"))
}

fn restore_subagent(toml: &str, kind: &str) -> String {
    let marker = previous_subagent_re(kind);
    let found = marker.exec(toml);
    let previous = found.as_ref().map(|c| c.s(1)).filter(|p| !p.is_empty()).unwrap_or(UNSET);
    let next = marker.sub(toml, "");
    if field(&next, SUBAGENT_SECTION, kind) != Some(slot_of(kind)) {
        return next;
    }
    if previous == UNSET {
        return delete_field(&next, SUBAGENT_SECTION, kind);
    }
    set_field(&next, SUBAGENT_SECTION, kind, previous)
}

/// What was remembered in a comment by 9Router, unless ours knows it already. `slot` is the
/// name of its own model, which is gone and must not come back.
fn take_over_marker(toml: &str, name: &str, slot: &str) -> String {
    let marker = |by: &str| Re::new(&format!(r#"^# {by}-prev-{name} = "([^"]*)"[ \t]*\r?\n?"#), "m");
    let (theirs, ours) = (marker(LEGACY), marker(MAIN));
    let before = theirs.exec(toml).map(|c| c.s(1).replace("__9router_unset__", UNSET));
    let mut next = theirs.sub(toml, "");
    match ours.exec(&next).map(|c| c.s(1) == slot) {
        Some(false) => return next,
        Some(true) => next = ours.sub(&next, ""),
        None => {}
    }
    match before {
        Some(value) => insert_marker(&next, &format!("# {MAIN}-prev-{name} = {}\n", quoted(&value))),
        None => next,
    }
}

/// The same settings with our name where 9Router wrote its own.
fn take_over(toml: &str) -> String {
    let mut next = toml.to_string();
    if !next.contains(LEGACY) {
        return next;
    }
    let own_slots = SUBAGENTS.iter().map(|kind| (format!("{LEGACY}-{kind}"), slot_of(kind)));
    for (old, new) in std::iter::once((LEGACY.to_string(), MAIN.to_string())).chain(own_slots) {
        let known = section_re(&format!("model.{new}")).test(&next);
        next = if known {
            remove_model(&next, &old)
        } else {
            Re::new(&format!(r"^\[model\.{old}\]"), "m").sub(&next, &format!("[model.{new}]"))
        };
    }
    if field(&next, "models", "default").as_deref() == Some(LEGACY) {
        next = set_field(&next, "models", "default", MAIN);
    }
    next = take_over_marker(&next, "default", LEGACY);
    for kind in SUBAGENTS {
        let old = format!("{LEGACY}-{kind}");
        if field(&next, SUBAGENT_SECTION, kind).as_ref() == Some(&old) {
            next = set_field(&next, SUBAGENT_SECTION, kind, &slot_of(kind));
        }
        next = take_over_marker(&next, &format!("subagent-{kind}"), &old);
    }
    next
}

/// `parseGrokBuildConfig(toml)`
fn parse(toml: &str) -> Value {
    let mut models = json!({});
    let mut mappings = json!({});
    for kind in SUBAGENTS {
        let mapping = field(toml, SUBAGENT_SECTION, kind);
        let slot = slot_of(kind);
        models.set(kind, if mapping.as_deref() == Some(&slot) { parse_model(toml, &slot) } else { Value::Null });
        mappings.set(kind, mapping);
    }
    json!({
        "model": parse_model(toml, MAIN),
        "default": field(toml, "models", "default"),
        "subagentModels": models,
        "subagentMappings": mappings,
    })
}

/// `applyGrokBuildConfig(toml, ...)`. Without `subagents` those stay as they are.
fn apply_config(toml: &str, main: &Model, subagents: Option<&[Option<(String, f64)>]>) -> String {
    let mut next = upsert_model(&remember_default(toml), MAIN, "ROrchestrator", main);
    next = set_field(&next, "models", "default", MAIN);
    for (kind, selected) in SUBAGENTS.iter().zip(subagents.unwrap_or_default()) {
        let slot = slot_of(kind);
        next = match selected {
            Some((id, window)) => {
                let model = Model { id, window: *window, ..*main };
                let next = upsert_model(&remember_subagent(&next, kind), &slot, &format!("ROrchestrator {kind}"), &model);
                set_field(&next, SUBAGENT_SECTION, kind, &slot)
            }
            None => remove_model(&restore_subagent(&next, kind), &slot),
        };
    }
    next
}

/// The whole file for another computer. `subagents` are in the order of [`SUBAGENTS`].
pub fn text(url: &str, key: &str, model: &str, subagents: &[String]) -> String {
    let main = Model { id: model, url, key, window: context_window(None, model) };
    let own = |m: &String| (!m.is_empty()).then(|| (m.clone(), context_window(None, m)));
    let subagents: Vec<_> = subagents.iter().map(own).collect();
    let toml = apply_config("", &main, Some(&subagents));
    trim(&re!(r"^# rorchestrator-prev-.*\n", "gm").sub(&toml, "")).to_string()
}

/// `resetGrokBuildConfig(toml)`
fn reset_config(toml: &str) -> String {
    let mut next = toml.to_string();
    for kind in SUBAGENTS {
        next = remove_model(&restore_subagent(&next, kind), &slot_of(kind));
    }
    collapse_blank_lines(&restore_default(&remove_model(&next, MAIN)))
}

/// `normalizeContextWindow(value, model)`
fn context_window(value: Option<&Value>, model: &str) -> f64 {
    let explicit = value.map_or(f64::NAN, to_number);
    if explicit.is_finite() && explicit > 0.0 {
        return explicit.floor();
    }
    let (provider, id) = match model.split_once('/') {
        Some((provider, id)) if !provider.is_empty() => (Some(provider), id),
        _ => (None, model),
    };
    to_number(capabilities_for(provider, id).at("contextWindow"))
}

/// `normalizeSubagentModels(value)`, in the order of [`SUBAGENTS`].
fn subagent_models(value: &Value) -> Result<Vec<Option<(String, f64)>>> {
    let mut out = Vec::new();
    for kind in SUBAGENTS {
        let entry = value.at(kind);
        let model = match if entry.is_string() { entry } else { entry.at("model") } {
            Value::Null => "",
            model => trim(string(model, "entry.model.trim")?),
        };
        let window = context_window(entry.get("contextWindow"), model);
        out.push((!model.is_empty()).then(|| (model.to_string(), window)));
    }
    Ok(out)
}

fn dir() -> PathBuf {
    join(home(), ".grok")
}

pub fn status() -> Reply {
    attempt("Failed to check grok-build settings", || {
        let path = join(dir(), "config.toml");
        if !installed("grok", &[&join(dir(), "bin/grok"), &path]) {
            return ok(json!({ "installed": false, "settings": null, "message": "Grok Build is not installed" }));
        }
        let settings = parse(&take_over(&read_if_any(&path)?.unwrap_or_default()));
        ok(json!({
            "installed": true,
            "settings": settings,
            "hasROrchestrator": settings.at("model").at("base_url").truthy(),
            "configPath": path_text(&path),
        }))
    })
}

pub fn apply(body: &[u8]) -> Reply {
    attempt("Failed to update grok-build settings", || {
        let body = parse_body(body)?;
        let model = trim(body.at("model").text());
        if !body.at("baseUrl").truthy() || model.is_empty() {
            return bad("baseUrl and model are required");
        }
        make_dir(&dir())?;
        let url = with_v1(body.at("baseUrl"))?;
        let path = join(dir(), "config.toml");
        let toml = read_if_any(&path)?.unwrap_or_default();
        let key = resolve_api_key(body.at("apiKey"))?;
        let main = Model { id: model, url: &url, key: &key, window: context_window(body.get("contextWindow"), model) };
        let subagents = body.get("subagentModels").map(subagent_models).transpose()?;
        write(&path, &apply_config(&take_over(&toml), &main, subagents.as_deref()))?;
        ok(json!({
            "success": true,
            "message": "Grok Build settings applied successfully!",
            "configPath": path_text(&path),
            "modelSlot": MAIN,
        }))
    })
}

pub fn reset() -> Reply {
    attempt("Failed to reset grok-build settings", || {
        let path = join(dir(), "config.toml");
        let Some(toml) = read_if_any(&path)? else {
            return ok(json!({ "success": true, "message": "No config file to reset" }));
        };
        write(&path, &reset_config(&take_over(&toml)))?;
        ok(json!({ "success": true, "message": "rorchestrator model slots removed from Grok Build" }))
    })
}

#[test]
fn settings_of_9router_become_ours() {
    let main = Model { id: "cc/a", url: "http://localhost/v1", key: "k", window: 1000.0 };
    let subagents = [None, Some(("cc/b".to_string(), 2000.0)), None];
    let own = "[models]\ndefault = \"grok-4\"\n\n[ui]\ntheme = \"dark\"\n";
    let ours = apply_config(own, &main, Some(&subagents));
    let theirs = ours.replace("rorchestrator", "9router").replace("ROrchestrator", "9Router");
    assert!(theirs.contains("[model.9router-explore]") && theirs.contains("# 9router-prev-default = \"grok-4\""));

    let seen = parse(&take_over(&theirs));
    assert_eq!((seen.at("model").at("model").text(), seen.at("default").text()), ("cc/a", MAIN));
    assert_eq!(seen.at("subagentModels").at("explore").at("model").text(), "cc/b");
    let lines = |toml: &str| {
        let mut lines: Vec<String> = toml.lines().filter(|l| !l.is_empty()).map(str::to_owned).collect();
        lines.sort();
        lines
    };
    assert_eq!(lines(&apply_config(&take_over(&theirs), &main, Some(&subagents))), lines(&ours));
    // Removing everything brings back what was there before 9Router, also after both wrote to it.
    let reset = |toml: &str| reset_config(&take_over(toml));
    assert_eq!(lines(&reset(&theirs)), lines(&reset(&ours)));
    assert!(reset(&theirs).contains("default = \"grok-4\"") && !reset(&theirs).contains("9router"));
    let both = apply_config(&theirs, &main, Some(&subagents));
    assert!(both.contains("[model.9router]") && both.contains("[model.rorchestrator]"));
    // An empty section may stay behind.
    assert_eq!(lines(&reset(&both).replace("[subagents.models]\n", "")), lines(&reset(&ours)));
}
