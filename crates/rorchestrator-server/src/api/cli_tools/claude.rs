//! `api/cli-tools/claude-settings`: Claude Code, `~/.claude/settings.json` and
//! `~/.claude.json`.

use super::config::{self, get, is_empty, load_lenient, set, spread};
use super::files::{home, installed, join, make_dir, read_if_any, string, write};
use super::{Reply, Result, attempt, bad, ok, parse_body, path_text};
use jsval::{Js, JsMut, Value, js_string, json, len16, obj, re, trim};
use std::path::PathBuf;

const COMPACT_HEADER: &str = "x-rorchestrator-compact-model";
const LEGACY_COMPACT_HEADER: &str = "x-9router-compact-model";
const RESTORE: &str = "_rorchestratorCompactRestore";
const LEGACY_RESTORE: &str = "_9routerCompactRestore";
const HEADERS: &str = "ANTHROPIC_CUSTOM_HEADERS";
const HINTS: &str = "CLAUDE_CODE_GATEWAY_HINT_HEADERS";
const PRECOMPUTE: &str = "precomputeCompactionEnabled";
const WINDOW: &str = "CLAUDE_CODE_AUTO_COMPACT_WINDOW";

const RESET_ENV_KEYS: [&str; 7] = [
    "ANTHROPIC_BASE_URL",
    "ANTHROPIC_AUTH_TOKEN",
    "ANTHROPIC_DEFAULT_OPUS_MODEL",
    "ANTHROPIC_DEFAULT_SONNET_MODEL",
    "ANTHROPIC_DEFAULT_HAIKU_MODEL",
    "API_TIMEOUT_MS",
    WINDOW,
];

fn settings_path() -> PathBuf {
    join(home(), ".claude/settings.json")
}

fn claude_json_path() -> PathBuf {
    join(home(), ".claude.json")
}

/// `isValidClaudeCompactModel(model)`
fn is_valid_compact_model(model: &Value) -> bool {
    model.as_str().is_some_and(|m| {
        len16(m) <= 512
            && re!(r"^[\x20-\x7E]+$").test(m)
            && !m.contains(',')
            && !trim(&re!(r"\[1m\]$", "i").sub(trim(m), "")).is_empty()
    })
}

/// `readCompactHeaders(env)`: the model, and the lines about something else.
fn read_compact_headers(env: &Value) -> (String, String) {
    let mut model = String::new();
    let mut other = Vec::new();
    for line in env.at(HEADERS).as_str().map(|h| re!(r"\r?\n").split(h)).unwrap_or_default() {
        match line.split_once(':') {
            Some((name, value))
                if matches!(trim(name).to_lowercase().as_str(), COMPACT_HEADER | LEGACY_COMPACT_HEADER) =>
            {
                model = trim(value).to_string()
            }
            _ => other.push(line),
        }
    }
    (model, other.join("\n"))
}

fn set_compact_model(settings: &mut Value, model: &str) -> Result<()> {
    let (current, other) = read_compact_headers(settings.at("env"));
    let previous = if settings.at(RESTORE).truthy() {
        settings.at(RESTORE).clone()
    } else {
        settings.at(LEGACY_RESTORE).clone()
    };
    if !model.is_empty() {
        let env = settings.at("env");
        let (hints, precompute) = if previous.truthy() {
            (previous.get("hints").cloned(), previous.get("precompute").cloned())
        } else {
            (env.get(HINTS).cloned(), settings.get(PRECOMPUTE).cloned())
        };
        let ours = format!("{COMPACT_HEADER}: {model}");
        let env = settings.slot("env");
        set(env, HINTS, "1")?;
        set(env, HEADERS, if other.is_empty() { ours } else { format!("{other}\n{ours}") })?;
        settings.set(RESTORE, obj([("hints", hints), ("precompute", precompute)]));
        settings.del(LEGACY_RESTORE);
        settings.set(PRECOMPUTE, false);
        return Ok(());
    }
    if current.is_empty() && !previous.truthy() {
        return Ok(());
    }
    let env = settings.slot("env");
    if other.is_empty() {
        env.del(HEADERS);
    } else {
        set(env, HEADERS, other)?;
    }
    if !previous.truthy() {
        return Ok(());
    }
    if env.at(HINTS).eq_str("1") {
        match previous.at("hints") {
            Value::String(hints) => set(env, HINTS, hints.as_str())?,
            _ => _ = env.del(HINTS),
        }
    }
    if settings.at(PRECOMPUTE) == &Value::Bool(false) {
        match previous.at("precompute") {
            Value::Bool(precompute) => settings.set(PRECOMPUTE, *precompute),
            _ => _ = settings.del(PRECOMPUTE),
        }
    }
    settings.del(RESTORE);
    settings.del(LEGACY_RESTORE);
    Ok(())
}

/// Claude Code reads its MCP servers from `~/.claude.json`.
fn write_exa_mcp(enabled: bool) -> Result<()> {
    let path = claude_json_path();
    let mut data = parse_or_empty(read_if_any(&path)?)?;
    let servers = get(&data, "mcpServers")?;
    if enabled {
        let mut servers = spread(servers);
        servers.set("exa", json!({ "type": "http", "url": "https://mcp.exa.ai/mcp" }));
        set(&mut data, "mcpServers", servers)?;
    } else if servers.truthy() {
        let servers = data.slot("mcpServers");
        servers.del("exa");
        if is_empty(servers)? {
            data.del("mcpServers");
        }
    }
    write(&path, &config::stringify(data))
}

fn parse_or_empty(text: Option<String>) -> Result<Value> {
    match text {
        None => Ok(json!({})),
        Some(text) => config::parse(&text),
    }
}

pub fn status() -> Reply {
    attempt("Failed to check claude settings", || {
        let path = settings_path();
        if !installed("claude", &[&path]) {
            return ok(json!({ "installed": false, "settings": null, "message": "Claude CLI is not installed" }));
        }
        let settings = load_lenient(&path)?;
        let env = settings.at("env");
        ok(json!({
            "installed": true,
            "settings": settings,
            "compactModel": read_compact_headers(env).0,
            "hasROrchestrator": env.at("ANTHROPIC_BASE_URL").truthy(),
            "exaMcpEnabled": load_lenient(&claude_json_path())?.at("mcpServers").at("exa").truthy(),
            "settingsPath": path_text(&path),
        }))
    })
}

pub fn apply(body: &[u8]) -> Reply {
    attempt("Failed to update claude settings", || {
        let body = parse_body(body)?;
        let mut env = body.at("env").clone();
        if !env.is_object() {
            return bad("Invalid env object");
        }
        let compact = body.get("compactModel");
        if compact.is_some_and(|m| !m.eq_str("") && !is_valid_compact_model(m)) {
            return bad("Invalid compact model");
        }
        let path = settings_path();
        make_dir(&join(home(), ".claude"))?;
        let current = parse_or_empty(read_if_any(&path)?)?;

        if env.at("ANTHROPIC_BASE_URL").truthy() {
            let url = super::with_v1(env.at("ANTHROPIC_BASE_URL"))?;
            env.set("ANTHROPIC_BASE_URL", url);
        }
        let current_env = get(&current, "env")?;
        if current_env.at("ANTHROPIC_AUTH_TOKEN").truthy() {
            env.del("ANTHROPIC_AUTH_TOKEN");
        }
        let mut merged = spread(current_env);
        for (k, v) in env.as_object().into_iter().flatten() {
            merged.set(k, v.clone());
        }
        let window = body.at("autoCompactWindow");
        if window.truthy() {
            merged.set(WINDOW, js_string(window));
        } else {
            merged.del(WINDOW);
        }
        let mut settings = spread(&current);
        settings.set("hasCompletedOnboarding", true);
        settings.set("env", merged);
        if let Some(model) = compact {
            set_compact_model(&mut settings, trim(string(model, "compactModel.trim")?))?;
        }
        write(&path, &config::stringify(settings))?;
        write_exa_mcp(body.at("exaMcpEnabled").truthy())?;
        ok(json!({ "success": true, "message": "Settings updated successfully" }))
    })
}

pub fn reset() -> Reply {
    attempt("Failed to reset claude settings", || {
        let path = settings_path();
        let Some(text) = read_if_any(&path)? else {
            return ok(json!({ "success": true, "message": "No settings file to reset" }));
        };
        let mut settings = parse_or_empty(Some(text))?;
        if get(&settings, "env")?.truthy() {
            set_compact_model(&mut settings, "")?;
            let env = settings.slot("env");
            for key in RESET_ENV_KEYS {
                env.del(key);
            }
            if is_empty(env)? {
                settings.del("env");
            }
        }
        write_exa_mcp(false)?;
        write(&path, &config::stringify(settings))?;
        ok(json!({ "success": true, "message": "Settings reset successfully" }))
    })
}
