//! Local config adapters for the launcher (cli/src/cli/commands/connectTools.js).
//! These commands never need a running local dashboard or its database.
use super::{config, files, toml};
use jsval::{Js, JsMut, Value, json};
use std::path::{Path, PathBuf};

pub const TOOLS: &[(&str, &str, &str)] = &[
    ("claude", "Claude Code", ".claude/settings.json"),
    ("codex", "OpenAI Codex CLI", ".codex/config.toml"),
    ("opencode", "OpenCode", ".config/opencode/opencode.json"),
    ("droid", "Factory Droid", ".factory/settings.json"),
    ("crush", "Crush", ".config/crush/crush.json"),
    ("kilo", "Kilo Code CLI", ".local/share/kilo/auth.json"),
    ("cline", "Cline CLI", ".cline/data/globalState.json"),
    ("pi", "Pi", ".pi/agent/models.json"),
    ("omp", "Oh My Pi", ".omp/agent/models.yml"),
];
pub const TIERS: [&str; 4] = ["fable", "opus", "sonnet", "haiku"];

pub fn select(names: &[String]) -> Result<Vec<&'static str>, String> {
    let mut ids = Vec::new();
    for name in names.iter().flat_map(|s| s.split(',')) {
        let id = match name.trim().to_lowercase().as_str() {
            "" => continue,
            "all" => {
                ids.extend(TOOLS.iter().map(|t| t.0));
                continue;
            }
            "claude-code" | "claudecode" => "claude",
            "factory" => "droid",
            "kilocode" => "kilo",
            "pi-coding-agent" => "pi",
            "oh-my-pi" => "omp",
            v => {
                TOOLS
                    .iter()
                    .find(|t| t.0 == v)
                    .ok_or_else(|| format!("Unknown tool {name}"))?
                    .0
            }
        };
        ids.push(id);
    }
    Ok(TOOLS
        .iter()
        .map(|t| t.0)
        .filter(|id| ids.contains(id))
        .collect())
}

fn path(id: &str) -> PathBuf {
    let home = files::home();
    let default = home.join(TOOLS.iter().find(|t| t.0 == id).unwrap().2);
    match id {
        "crush" => files::xdg_config().join("crush/crush.json"),
        "pi" if !default.exists() && home.join(".pi/models.json").exists() => {
            home.join(".pi/models.json")
        }
        _ => default,
    }
}

fn load(file: &Path) -> Result<Value, String> {
    let Some(s) = files::read_if_any(file).map_err(|e| e.message)? else {
        return Ok(json!({}));
    };
    let data = match file.extension().and_then(|s| s.to_str()) {
        Some("yml") => serde_yaml_ng::from_str(&s).ok(),
        Some("toml") => toml::parse(&s).ok().flatten().map(|d| d.value),
        _ => config::parse(&s).ok(),
    };
    data.filter(Value::is_object)
        .ok_or_else(|| format!("Cannot parse {}. File left unchanged.", file.display()))
}

fn save(path: &Path, data: Value) -> Result<(), String> {
    let s = if path.extension().is_some_and(|e| e == "yml") {
        serde_yaml_ng::to_string(&data).map_err(|_| "Invalid YAML")?
    } else {
        config::stringify(data)
    };
    files::make_dir(path.parent().ok_or("No config directory")?).map_err(|e| e.message)?;
    files::write(path, &s).map_err(|e| e.message)
}

fn tier_key(t: &str) -> String {
    format!("ANTHROPIC_DEFAULT_{}_MODEL", t.to_uppercase())
}
fn ours(m: &&Value) -> bool {
    m.at("id").text().starts_with("custom:ROrchestrator")
}
fn mask(key: &str) -> String {
    let chars: Vec<_> = key.chars().collect();
    if chars.len() < 12 {
        return "****".into();
    }
    format!(
        "{}…{}",
        &chars[..6].iter().collect::<String>(),
        &chars[chars.len() - 4..].iter().collect::<String>()
    )
}

pub fn inspect(id: &str) -> Result<Value, String> {
    let file = path(id);
    let mut paths = vec![file.clone()];
    let c = load(&file)?;
    let p = super::profile(c.at("providers"));
    let mut models = json!({});
    let mut add = |key: &str, v: &Value| {
        if let Some(s) = v.non_empty() {
            models.set(key, s)
        }
    };
    let mut active = None;
    let secret;
    let (url, key) = match id {
        "claude" => {
            let e = c.at("env");
            add("main", e.at("ANTHROPIC_MODEL"));
            for t in TIERS {
                add(t, e.at(&tier_key(t)))
            }
            (e.at("ANTHROPIC_BASE_URL"), e.at("ANTHROPIC_AUTH_TOKEN"))
        }
        "codex" => {
            let p = super::profile(c.at("model_providers"));
            add("main", c.at("model"));
            add("subagent", c.at("agents").at("default_subagent_model"));
            active = Some(c.at("model_provider").eq_str(super::profile_key(c.at("model_providers"))));
            (p.at("base_url"), p.at("http_headers").at("Authorization"))
        }
        "opencode" => {
            let p = super::profile(c.at("provider"));
            let prefix = format!("{}/", super::profile_key(c.at("provider")));
            let main = c.at("model").text().strip_prefix(&prefix);
            active = Some(main.is_some());
            if let Some(m) = main {
                add("main", &json!(m))
            }
            if let Some(ms) = p.at("models").as_object().filter(|m| !m.is_empty()) {
                add(
                    "available",
                    &json!(ms.keys().cloned().collect::<Vec<_>>().join(", ")),
                );
            }
            (p.at("options").at("baseURL"), p.at("options").at("apiKey"))
        }
        "droid" => {
            let entries: Vec<_> = c.at("customModels").items().iter().filter(ours).collect();
            let first = entries.first().copied().unwrap_or(&Value::Null);
            add("main", first.at("model"));
            (first.at("baseUrl"), first.at("apiKey"))
        }
        "kilo" => {
            let a = c.at("openai-compatible");
            add("main", a.at("model"));
            (a.at("baseUrl"), a.at("apiKey"))
        }
        "cline" => {
            paths.push(file.with_file_name("secrets.json"));
            secret = load(&paths[1])?;
            add("act", c.at("openAiModelId"));
            add("plan", c.at("planModeOpenAiModelId"));
            active = Some(c.at("actModeApiProvider").eq_str("openai"));
            (c.at("openAiBaseUrl"), secret.at("openAiApiKey"))
        }
        "crush" => {
            add("main", p.at("models").nth(0).at("id"));
            (p.at("base_url"), p.at("api_key"))
        }
        _ => {
            let ids: Vec<_> = p
                .at("models")
                .items()
                .iter()
                .filter_map(|m| m.non_empty().or_else(|| m.at("id").non_empty()))
                .collect();
            if let Some(first) = ids.first() {
                add("main", &json!(first))
            }
            if ids.len() > 1 {
                add("available", &json!(ids.join(", ")))
            }
            if p.at("discovery").at("type").eq_str("proxy") {
                add("main", &json!("(all server models, via discovery)"))
            }
            (p.at("baseUrl"), p.at("apiKey"))
        }
    };
    let mut result = json!({"id":id,"name":TOOLS.iter().find(|t|t.0==id).unwrap().1,"files":paths,
        "configured":url.truthy() || key.truthy() || models != json!({}),"baseUrl":url.non_empty(),
        "apiKey":key.non_empty().map(|s|mask(s.strip_prefix("Bearer ").unwrap_or(s))),"models":models});
    if let Some(a) = active {
        result.set("active", a)
    }
    Ok(result)
}

pub fn configure(
    id: &str,
    base: &str,
    key: &str,
    model: &str,
    tiers: &Value,
    reset: bool,
) -> Result<(), String> {
    let file = path(id);
    if reset && !file.exists() {
        return Ok(());
    }
    let mut c = load(&file)?;
    let url = format!("{base}/v1");
    if !reset && (key.is_empty() || (model.is_empty() && !matches!(id, "claude" | "omp"))) {
        return Err(format!("{id} needs an API key and model"));
    }
    let body =
        jsval::stringify(&json!({"apiKey":key,"baseUrl":base,"model":model,"models":[model]}));
    if matches!(id, "codex" | "opencode" | "cline") {
        if id == "cline" {
            load(&file.with_file_name("secrets.json"))?;
        }
        let r = match (id, reset) {
            ("codex", false) => super::codex::apply(body.as_bytes()),
            ("codex", true) => super::codex::reset(),
            ("opencode", false) => super::opencode::apply(body.as_bytes()),
            ("opencode", true) => super::opencode::reset(&None),
            (_, false) => super::cline::apply(body.as_bytes()),
            (_, true) => super::cline::reset(),
        };
        return if r.0.is_success() {
            Ok(())
        } else {
            Err(format!("Cannot update {}", file.display()))
        };
    }
    let object = |c: &mut Value, k: &str| -> Result<(), String> {
        if c.get(k).is_none() {
            c.set(k, json!({}))
        }
        if c.at(k).is_object() {
            Ok(())
        } else {
            Err(format!("Expected {k} to be an object"))
        }
    };
    match id {
        "claude" => {
            object(&mut c, "env")?;
            if !reset {
                c.set("hasCompletedOnboarding", true);
            }
            let e = &mut c["env"];
            if reset {
                e.del("ANTHROPIC_BASE_URL");
                e.del("ANTHROPIC_AUTH_TOKEN");
            } else {
                e.set("ANTHROPIC_BASE_URL", url);
                e.set("ANTHROPIC_AUTH_TOKEN", key);
            }
            for tier in TIERS {
                let k = tier_key(tier);
                if !reset && let Some(v) = tiers.at(tier).non_empty() {
                    e.set(&k, v)
                } else {
                    e.del(&k);
                }
            }
        }
        "droid" => {
            if c.get("customModels").is_some_and(|v| !v.is_array()) {
                return Err("Invalid customModels".into());
            }
            let mut ms: Vec<_> = c
                .at("customModels")
                .items()
                .iter()
                .filter(|m| !ours(m))
                .cloned()
                .collect();
            if !reset {
                ms.insert(0,json!({"model":model,"id":"custom:ROrchestrator-0","baseUrl":url,"apiKey":key,"displayName":model,"maxOutputTokens":131072,"noImageSupport":false,"provider":"openai"}))
            }
            for (i, m) in ms.iter_mut().enumerate() {
                m.set("index", json!(i))
            }
            c.set("customModels", json!(ms));
        }
        "kilo" => {
            if reset {
                c.del("openai-compatible");
            } else {
                c.set(
                    "openai-compatible",
                    json!({"type":"api-key","apiKey":key,"baseUrl":url,"model":model}),
                )
            }
        }
        _ => {
            object(&mut c, "providers")?;
            let p = &mut c["providers"];
            if reset {
                p.del(super::profile_key(p));
            } else if id == "crush" {
                p.set("rorchestrator",json!({"type":"openai-compat","base_url":url,"api_key":key,"models":[{"id":model,"name":model,"context_window":128000}]}))
            } else if id == "omp" {
                p.set("rorchestrator",json!({"baseUrl":url,"apiKey":key,"api":"openai-completions","authHeader":true,"disableStrictTools":true,"discovery":{"type":"proxy"}}))
            } else {
                object(p, "rorchestrator")?;
                let pi = &mut p["rorchestrator"];
                pi.set("baseUrl", url);
                pi.set("apiKey", key);
                pi.set("api", "openai-completions");
                pi.set(
                    "models",
                    json!([{"id":model,"name":model,"contextWindow":128000,"maxTokens":16384}]),
                );
            }
        }
    }
    save(&file, c)
}
