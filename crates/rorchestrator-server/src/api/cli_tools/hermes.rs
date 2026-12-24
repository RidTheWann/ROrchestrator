//! `api/cli-tools/hermes-settings` with `hermesProfiles.js`, and
//! `hermes-profiles`: `config.yaml` and `.env` in `~/.hermes` and in
//! `~/.hermes/profiles/<name>`.

use super::config::{entries, type_error};
use super::files::{exists, home, installed, join, locale_compare, make_dir, read_if_any, write};
use super::hermes_yaml::*;
use super::{Reply, Result, attempt, bad, ok, param, parse_body, path_text, refuse, with_v1};
use http::StatusCode;
use jsval::{Js, JsMut, Value, js_string, json, re, trim};
use std::path::{Path, PathBuf};

/// The files that make a directory a profile.
const IDENTITY: [&str; 6] = ["config.yaml", ".env", "SOUL.md", "profile.yaml", "auth.json", "state.db"];

fn root() -> PathBuf {
    join(home(), ".hermes")
}

struct Home {
    name: String,
    dir: PathBuf,
    is_default: bool,
}

impl Home {
    fn config(&self) -> PathBuf {
        join(&self.dir, "config.yaml")
    }

    fn env(&self) -> PathBuf {
        join(&self.dir, ".env")
    }

    fn info(&self) -> Value {
        json!({ "name": self.name, "dir": path_text(&self.dir), "isDefault": self.is_default })
    }

    fn write_config(&self, yaml: &str) -> Result<()> {
        // Hermes itself makes the directories of the other profiles.
        if self.is_default {
            make_dir(&self.dir)?;
        }
        write(&self.config(), yaml)
    }

    /// Changes only the line with the key: the file has other secrets too.
    fn write_key(&self, key: &Value) -> Result<()> {
        if !key.truthy() {
            return Ok(());
        }
        if self.is_default {
            make_dir(&self.dir)?;
        }
        write(&self.env(), &upsert_env(&read(&self.env())?, "OPENAI_API_KEY", &js_string(key)))
    }
}

/// `""` for a file that is not there.
fn read(path: &Path) -> Result<String> {
    Ok(read_if_any(path)?.unwrap_or_default())
}

/// The name becomes the name of a directory.
fn is_valid_name(name: &str) -> bool {
    re!(r"^[A-Za-z0-9][A-Za-z0-9_-]{0,63}$").test(name) && !name.eq_ignore_ascii_case("default")
}

/// `resolveHermesHome(profile)`
fn resolve(profile: &str) -> Option<Home> {
    let name = trim(profile);
    if name.is_empty() || name == "default" {
        return Some(Home { name: "default".into(), dir: root(), is_default: true });
    }
    let named = || Home { name: name.into(), dir: join(root(), &format!("profiles/{name}")), is_default: false };
    is_valid_name(name).then(named)
}

/// The home asked for in the body or else in the query, or the refusal.
fn asked_home(body: &Value, query: &Option<String>) -> std::result::Result<Home, Result<Reply>> {
    let asked = match body.at("profile") {
        Value::Null => param(query, "profile").unwrap_or_default(),
        profile => profile.text().to_string(),
    };
    let Some(home) = resolve(&asked) else {
        return Err(bad("Invalid Hermes profile name (letters, digits, - and _ only, max 64 chars)"));
    };
    if !home.is_default && !home.dir.is_dir() {
        return Err(refuse(StatusCode::NOT_FOUND, &format!("Hermes profile \"{}\" not found", home.name)));
    }
    Ok(home)
}

/// `"true"`, `"1"` or `true`
fn is_on(v: &Value) -> bool {
    v == &Value::Bool(true) || v.eq_str("true") || v.eq_str("1")
}

fn any_rorchestrator(model: &Value, delegation: &Value, auxiliary: &Value) -> bool {
    let roles = auxiliary.as_object();
    has_rorchestrator(model) || has_rorchestrator(delegation) || roles.is_some_and(|m| m.values().any(has_rorchestrator))
}

fn profile_entry(home: &Home) -> Result<Value> {
    let yaml = read(&home.config())?;
    let model = parse_model(&yaml);
    let title = read(&join(&home.dir, "profile.yaml"))?;
    let title = re!(r#"^display_name:[ \t]*["']?([^"'\r\n]+)["']?"#, "m").exec(&title).map(|c| trim(c.s(1)).to_string());
    Ok(json!({
        "name": home.name,
        "dir": path_text(&home.dir),
        "isDefault": home.is_default,
        "displayName": title,
        "command": if home.is_default { "hermes".into() } else { format!("hermes -p {}", home.name) },
        "alias": if home.is_default { None } else { Some(&home.name) },
        "model": jsval::or(model.at("default"), &Value::Null),
        "baseUrl": jsval::or(model.at("base_url"), &Value::Null),
        "hasROrchestrator": any_rorchestrator(&model, &parse_delegation(&yaml), &parse_aux_roles(&yaml)),
    }))
}

/// The default home, and each directory that Hermes takes for a profile.
fn homes() -> Result<Vec<Home>> {
    let mut homes: Vec<Home> = resolve("").into_iter().collect();
    let files = match std::fs::read_dir(join(root(), "profiles")) {
        Ok(files) => files,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(homes),
        Err(_) => return Err(type_error("cannot list the directory")),
    };
    let dirs = files.flatten().filter(|f| f.file_type().is_ok_and(|t| t.is_dir()));
    let mut names: Vec<String> = dirs.map(|f| f.file_name().to_string_lossy().into_owned()).collect();
    names.retain(|name| is_valid_name(name));
    names.sort_by(|a, b| locale_compare(a, b));
    homes.extend(names.iter().filter_map(|n| resolve(n)).filter(|h| IDENTITY.iter().any(|f| exists(&join(&h.dir, f)))));
    Ok(homes)
}

pub fn profiles() -> Reply {
    attempt("Failed to list hermes profiles", || {
        let profiles = homes()?.iter().map(profile_entry).collect::<Result<Vec<_>>>()?;
        ok(json!({ "profiles": profiles }))
    })
}

/// The key of the profile. It must not leave this computer's files.
pub fn key(profile: &str) -> String {
    let env = resolve(profile).and_then(|home| read(&home.env()).ok()).unwrap_or_default();
    let line = re!(r#"^OPENAI_API_KEY=[ \t]*["']?([^"'\r\n]+)"#, "m").exec(&env);
    line.map(|c| trim(c.s(1)).to_string()).unwrap_or_default()
}

pub fn status(query: &Option<String>) -> Reply {
    attempt("Failed to check hermes settings", || {
        if !installed("hermes", &[&join(root(), "config.yaml")]) {
            return ok(json!({ "installed": false, "settings": null, "message": "Hermes Agent is not installed" }));
        }
        let home = match asked_home(&Value::Null, query) {
            Ok(home) => home,
            Err(refusal) => return refusal,
        };
        let yaml = read(&home.config())?;
        let (model, delegation) = (parse_model(&yaml), parse_delegation(&yaml));
        let (auxiliary, stt) = (parse_aux_roles(&yaml), parse_stt(&yaml));
        let ours = any_rorchestrator(&model, &delegation, &auxiliary);
        ok(json!({
            "installed": true,
            "profile": home.info(),
            "settings": { "model": model, "delegation": delegation, "auxiliary": auxiliary, "stt": stt },
            "hasROrchestrator": ours,
            "hasROrchestratorStt": is_rorchestrator_stt(&stt),
            "configPath": path_text(&home.config()),
        }))
    })
}

/// New address and key in the blocks each profile has from us; a profile
/// without a model gets this one, and one with another provider stays.
fn apply_to(home: &Home, url: &str, key: &Value, model: Option<&Value>) -> Result<Value> {
    let mut yaml = read(&home.config())?;
    let main = parse_model(&yaml);
    let used = match (main.at("default").non_empty(), model) {
        (Some(current), _) if is_custom(&main) => {
            yaml = upsert_model(&yaml, &build_model(current, url));
            let delegation = parse_delegation(&yaml);
            if let Some(model) = delegation.at("model").non_empty().filter(|_| is_custom(&delegation)) {
                yaml = upsert_delegation(&yaml, &build_delegation(model, url));
            }
            let roles = parse_aux_roles(&yaml);
            for (role, block) in roles.as_object().map(entries).unwrap_or_default() {
                if let Some(model) = block.at("model").non_empty().filter(|_| is_custom(block)) {
                    yaml = upsert_aux_role(&yaml, role, &build_aux_role(role, model, url));
                }
            }
            current.into()
        }
        (Some(_), _) => {
            let provider = main.at("provider").non_empty().unwrap_or("unknown");
            let reason = format!("main model uses provider \"{provider}\" — configure this profile individually");
            return Ok(json!({ "profile": home.name, "status": "skipped", "reason": reason }));
        }
        (None, Some(model)) => {
            yaml = upsert_model(&yaml, &build_model(&js_string(model), url));
            model.clone()
        }
        (None, None) => {
            return Ok(json!({ "profile": home.name, "status": "skipped", "reason": "no main model configured" }));
        }
    };
    home.write_config(&yaml)?;
    home.write_key(key)?;
    Ok(json!({ "profile": home.name, "status": "updated", "model": used }))
}

fn apply_to_all(url: &str, key: &Value, model: Option<&Value>) -> Result<Reply> {
    let homes = homes()?;
    // Listing them fails when one cannot be read, before anything is written.
    for home in &homes {
        profile_entry(home)?;
    }
    let one = |home: &Home| {
        let failed = |e: super::Thrown| json!({ "profile": home.name, "status": "failed", "reason": e.message });
        apply_to(home, url, key, model).unwrap_or_else(failed)
    };
    let results: Vec<Value> = homes.iter().map(one).collect();
    let updated = results.iter().filter(|r| r.at("status").eq_str("updated")).count();
    ok(json!({
        "success": updated > 0,
        "bulk": true,
        "results": results,
        "updated": updated,
        "skipped": results.len() - updated,
        "message": format!("Updated endpoint on {updated} profile(s)"),
    }))
}

pub fn apply(query: &Option<String>, body: &[u8]) -> Reply {
    attempt("Failed to update hermes settings", || {
        let body = parse_body(body)?;
        let (url, key, model, audio) = (body.at("baseUrl"), body.at("apiKey"), body.at("model"), body.at("audio"));
        // `{ role, model }` of each slot; older callers send only the model.
        let sent = body.at("selections").items().iter().filter(|s| s.at("role").truthy() && s.at("model").truthy());
        let mut selected: Vec<(String, &Value)> = sent.map(|s| (js_string(s.at("role")), s.at("model"))).collect();
        if selected.is_empty() && model.truthy() {
            selected.push(("default".into(), model));
        }
        let main = selected.iter().find(|(role, _)| role == "default").map(|(_, model)| *model);
        if !url.truthy() || (main.is_none() && !audio.truthy()) {
            return bad("baseUrl and model are required");
        }
        let audio_model = trim(audio.at("model").text());
        let audio_on = is_on(audio.at("enabled"));
        if audio_on && audio_model.is_empty() {
            return bad("audio.model is required when enabling audio transcription");
        }
        let url = with_v1(url)?;
        let to_all = match body.at("applyToAll") {
            Value::Null => param(query, "applyToAll").into(),
            v => v.clone(),
        };
        if is_on(&to_all) {
            return apply_to_all(&url, key, main);
        }
        let home = match asked_home(&body, query) {
            Ok(home) => home,
            Err(refusal) => return refusal,
        };

        let mut yaml = read(&home.config())?;
        for (role, model) in &selected {
            let model = js_string(model);
            yaml = match role.as_str() {
                "default" => upsert_model(&yaml, &build_model(&model, &url)),
                "delegation" => upsert_delegation(&yaml, &build_delegation(&model, &url)),
                role if is_role(role) => upsert_aux_role(&yaml, role, &build_aux_role(role, &model, &url)),
                _ => return Err(type_error("invalid role")),
            };
        }
        if audio_on {
            yaml = upsert_stt(&yaml, audio_model, &url);
        } else if audio.truthy() && is_rorchestrator_stt(&parse_stt(&yaml)) {
            yaml = remove_stt(&yaml);
        }
        home.write_config(&yaml)?;
        home.write_key(key)?;
        let message = match home.is_default {
            true => "Hermes settings applied successfully!".into(),
            false => format!("Hermes settings applied to profile \"{}\"!", home.name),
        };
        ok(json!({
            "success": true,
            "message": message,
            "profile": home.info(),
            "sttROrchestrator": is_rorchestrator_stt(&parse_stt(&yaml)),
            "configPath": path_text(&home.config()),
        }))
    })
}

pub fn reset(query: &Option<String>, body: &[u8]) -> Reply {
    attempt("Failed to reset hermes settings", || {
        let home = match asked_home(&jsval::parse_body(body).unwrap_or_default(), query) {
            Ok(home) => home,
            Err(refusal) => return refusal,
        };
        let Some(mut yaml) = read_if_any(&home.config())? else {
            return ok(json!({ "success": true, "profile": home.name, "message": "No config file to reset" }));
        };
        // Blocks of another provider are the user's own.
        let mut removed = json!({ "model": false, "delegation": false, "auxiliary": [], "stt": false });
        let mut kept = Vec::new();
        let main = parse_model(&yaml);
        if is_custom(&main) {
            yaml = remove_model(&yaml);
            removed.set("model", true);
        } else if main.truthy() {
            kept.push("model");
        }
        let delegation = parse_delegation(&yaml);
        if is_custom(&delegation) {
            yaml = remove_delegation(&yaml);
            removed.set("delegation", true);
        } else if delegation.truthy() {
            kept.push("delegation");
        }
        let roles = parse_aux_roles(&yaml);
        for (role, block) in roles.as_object().map(entries).unwrap_or_default() {
            if is_custom(block) {
                yaml = remove_aux_role(&yaml, role);
                removed.slot("auxiliary").push(role.as_str());
            }
        }
        if is_rorchestrator_stt(&parse_stt(&yaml)) {
            yaml = remove_stt(&yaml);
            removed.set("stt", true);
        }
        if parse_stt(&yaml).truthy() {
            kept.push("stt");
        }
        home.write_config(yaml.trim_start_matches('\n'))?;
        let scope = if home.is_default { String::new() } else { format!(" in profile \"{}\"", home.name) };
        ok(json!({
            "success": true,
            "profile": home.name,
            "removed": removed,
            "kept": kept,
            "message": format!("rorchestrator model blocks removed{scope}"),
        }))
    })
}
