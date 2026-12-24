//! `api/cli-tools/omp-settings`: Oh My Pi, `~/.omp/agent/models.yml` and its
//! credentials in `agent.db`.

use super::files::{home, installed, join, make_dir, read, remove, write};
use super::{Reply, apply_telling, attempt_telling, ok, path_text, resolve_api_key, with_v1};
use jsval::{Js, Value, json};
use rusqlite::{Connection, params};
use std::path::PathBuf;

fn dir() -> PathBuf {
    join(home(), ".omp/agent")
}

fn models_path() -> PathBuf {
    join(dir(), "models.yml")
}

fn read_config() -> super::Result<Value> {
    let Some(text) = super::files::read_if_any(&models_path())?.filter(|text| !text.trim().is_empty()) else {return Ok(json!({}))};
    serde_yaml_ng::from_str::<Value>(&text).ok().filter(|v|v.is_object() && v.get("providers").is_none_or(Value::is_object))
        .ok_or_else(||super::config::unreadable(&models_path(), "is not valid YAML"))
}

fn save_config(config:&Value)->super::Result<()> {
    let text=serde_yaml_ng::to_string(config).map_err(|_|super::config::type_error("Cannot encode YAML"))?;
    write(&models_path(),&text)
}

/// Our provider with its key, which must not leave this computer's files.
pub fn current() -> Value {
    super::profile(read_config().unwrap_or_default().at("providers")).clone()
}

pub fn provider(url: &str, key: &str) -> Value {
    json!({"baseUrl":url,"apiKey":key,"api":"openai-completions","authHeader":true,
        "disableStrictTools":true,"discovery":{"type":"proxy"}})
}

pub fn status() -> Reply {
    attempt_telling(|| {
        if !installed("omp", &[&join(dir(), "agent.db"), &models_path()]) {
            return ok(json!({ "installed": false, "config": null, "message": "Oh My Pi is not installed" }));
        }
        let text = read(&models_path()).unwrap_or_default();
        ok(json!({
            "installed": true,
            "hasROrchestrator": text.contains("rorchestrator:") || text.contains("9router:") || text.contains("localhost:20128"),
            "configPath": path_text(&models_path()),
        }))
    })
}

pub fn apply(body: &[u8]) -> Reply {
    apply_telling(body, |body| {
        let key = resolve_api_key(body.at("apiKey"))?;
        make_dir(&dir())?;
        let mut config=read_config()?;
        config["providers"]["rorchestrator"]=provider(&with_v1(body.at("baseUrl"))?, &key);
        save_config(&config)?;
        // models.yml is what counts.
        let _ = save_credentials(&json!({ "apiKey": key, "baseUrl": body.at("baseUrl") }));
        ok(json!({
            "success": true,
            "message": "Oh My Pi settings applied! Run 'omp' and all ROrchestrator models appear under rorchestrator in /model.",
            "configPath": path_text(&models_path()),
        }))
    })
}

fn save_credentials(data: &Value) -> rusqlite::Result<()> {
    let db = Connection::open(join(dir(), "agent.db"))?;
    db.execute("DELETE FROM auth_credentials WHERE provider = ?", params!["rorchestrator"])?;
    // better-sqlite3 binds numbers as doubles.
    let now = jsval::env::now_secs() as f64;
    db.execute(
        "INSERT INTO auth_credentials (provider, credential_type, data, disabled_cause, identity_key, created_at, updated_at) VALUES (?, ?, ?, NULL, NULL, ?, ?)",
        params!["rorchestrator", "api_key", jsval::stringify(data), now, now],
    )?;
    Ok(())
}

pub fn reset() -> Reply {
    attempt_telling(|| {
        let mut config=read_config()?;
        let name = super::profile_key(config.at("providers"));
        if let Some(providers)=config.get_mut("providers").and_then(Value::as_object_mut)
            && providers.shift_remove(name).is_some(){
                if providers.is_empty() && config.as_object().is_some_and(|o|o.len()==1) {remove(&models_path())?}
                else{save_config(&config)?}
        }
        ok(json!({ "success": true, "message": "ROrchestrator removed from Oh My Pi" }))
    })
}
