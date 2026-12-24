//! `api/cli-tools/cowork-settings`: Claude Desktop (Cowork). Its gateway
//! profile is in `Claude-3p/configLibrary`, its own settings are in `Claude`.

use super::config::{self, entries, get, is_empty, load, load_lenient, set, spread, tuned};
use super::files::{exists, home, join, make_dir, read, write};
use super::{Reply, Result, attempt, bad, ok, parse_body, path_text};
use crate::machine_id::cli_token;
use jsval::{Js, JsMut, Value, js_string, json, obj, or_else, re, trim};
use std::path::PathBuf;
use std::sync::LazyLock;

const LOCAL_MCP: &str = "http://localhost:20128/api/mcp/";

static DEFAULT_PLUGINS: LazyLock<Value> = LazyLock::new(|| {
    json!([
        {
            "name": "exa",
            "title": "Exa",
            "description": "Real-time web search and code documentation",
            "url": "https://mcp.exa.ai/mcp",
            "transport": "http",
            "oauth": false,
            "toolNames": ["web_search_exa", "web_fetch_exa"],
        },
        {
            "name": "tavily",
            "title": "Tavily",
            "description": "Real-time web search optimized for LLM agents",
            "url": "https://mcp.tavily.com/mcp",
            "transport": "http",
            "oauth": true,
            "toolNames": ["tavily_search", "tavily_extract", "tavily_crawl", "tavily_map"],
        },
    ])
});

/// Programs of this machine, offered to Cowork through `/api/mcp`.
static LOCAL_PLUGINS: LazyLock<Value> = LazyLock::new(|| {
    json!([
        {
            "name": "browsermcp",
            "title": "Browser MCP",
            "description": "Control your running Chrome (requires Chrome extension)",
            "extensionUrl": "https://chromewebstore.google.com/detail/browser-mcp-automate-your/bjfgambnhccakkhmkepdoekmckoijdlc",
            "command": "browsermcp",
            "args": [],
            "toolNames": [
                "browser_navigate",
                "browser_snapshot",
                "browser_click",
                "browser_type",
                "browser_screenshot",
                "browser_get_console_logs",
                "browser_wait",
                "browser_press_key",
                "browser_go_back",
                "browser_go_forward",
            ],
        },
    ])
});

/// An environment variable of Windows, or its usual place in the home.
fn windows_dir(name: &str, fallback: &str) -> PathBuf {
    let dir = std::env::var_os(name).filter(|v| !v.is_empty());
    dir.map_or_else(|| join(home(), fallback), PathBuf::from)
}

fn local_app_data() -> PathBuf {
    windows_dir("LOCALAPPDATA", "AppData/Local")
}

fn app_data() -> PathBuf {
    windows_dir("APPDATA", "AppData/Roaming")
}

fn mac_app_support() -> PathBuf {
    join(home(), "Library/Application Support")
}

/// Where Claude may keep its data; the first is the one we write to.
fn roots() -> Vec<PathBuf> {
    let bases = if cfg!(windows) {
        vec![local_app_data(), app_data()]
    } else if cfg!(target_os = "macos") {
        vec![mac_app_support()]
    } else {
        vec![join(home(), ".config")]
    };
    ["Claude-3p", "Claude"].iter().flat_map(|name| bases.iter().map(|base| join(base, name))).collect()
}

fn app_paths() -> Vec<PathBuf> {
    if cfg!(windows) {
        let programs = windows_dir("ProgramFiles", "");
        return vec![
            join(local_app_data(), "AnthropicClaude"),
            join(&programs, "Claude"),
            join(&programs, "AnthropicClaude"),
        ];
    }
    if cfg!(target_os = "macos") {
        return vec!["/Applications/Claude.app".into(), join(home(), "Applications/Claude.app")];
    }
    Vec::new()
}

fn write_root() -> PathBuf {
    roots().into_iter().next().unwrap_or_default()
}

fn write_config_dir() -> PathBuf {
    join(write_root(), "configLibrary")
}

/// The first `configLibrary` there is.
fn config_dir() -> PathBuf {
    let found = roots().iter().map(|root| join(root, "configLibrary")).find(|dir| exists(dir));
    found.unwrap_or_else(write_config_dir)
}

fn own_dir() -> PathBuf {
    let base = if cfg!(windows) {
        app_data()
    } else if cfg!(target_os = "macos") {
        mac_app_support()
    } else {
        join(home(), ".config")
    };
    join(base, "Claude")
}

fn read_own_config() -> Result<Value> {
    Ok(load(&join(own_dir(), "claude_desktop_config.json"))?.filter(Js::truthy).unwrap_or_else(|| json!({})))
}

fn write_own_config(config: Value) -> Result<()> {
    make_dir(&own_dir())?;
    write(&join(own_dir(), "claude_desktop_config.json"), &config::stringify(config))
}

/// Tells Claude Desktop to use the gateway. `false` when it does already.
fn set_deployment_mode() -> Result<bool> {
    let mut config = read_own_config()?;
    if config.at("deploymentMode").eq_str("3p") {
        return Ok(false);
    }
    set(&mut config, "deploymentMode", "3p")?;
    write_own_config(config)?;
    Ok(true)
}

/// Entries that earlier versions wrote into Claude's own settings.
fn remove_legacy_servers() -> Result<()> {
    let mut config = read_own_config()?;
    if !matches!(config.at("mcpServers"), Value::Object(_) | Value::Array(_)) {
        return Ok(());
    }
    let servers = config.slot("mcpServers");
    for plugin in LOCAL_PLUGINS.items() {
        servers.del(plugin.at("name").text());
    }
    if is_empty(servers)? {
        config.del("mcpServers");
    }
    write_own_config(config)
}

/// The id of the active profile, `None` without one.
fn applied_id(meta: &Value) -> Option<String> {
    let id = meta.at("appliedId");
    id.truthy().then(|| js_string(id))
}

/// `ensureMeta()`: the active profile, made if there is none.
fn ensure_applied_id() -> Result<String> {
    let path = join(write_config_dir(), "_meta.json");
    if let Some(id) = applied_id(&load(&path)?.unwrap_or_default()) {
        return Ok(id);
    }
    let found = load(&join(config_dir(), "_meta.json"))?.unwrap_or_default();
    let (id, meta) = match applied_id(&found) {
        Some(id) => (id, found),
        None => {
            let id = jsval::env::uuid();
            let meta = json!({ "appliedId": id, "entries": [{ "id": id, "name": "Default" }] });
            (id, meta)
        }
    };
    make_dir(&write_config_dir())?;
    write(&path, &config::stringify(meta))?;
    Ok(id)
}

/// No questions before each tool of these servers.
fn write_skip_approvals(servers: &[Value]) -> Result<Value> {
    let path = join(write_root(), "config.json");
    let mut config = match read(&path) {
        Ok(text) => match config::parse(&text) {
            Ok(config) => or_else(config, || json!({})),
            // Such a file stays; the JS answers with the code of the error, which it has not.
            Err(_) => return Ok(json!({})),
        },
        Err(e) if e.code == "ENOENT" => json!({}),
        Err(e) => return Ok(json!({ "error": e.code })),
    };
    let names = servers.iter().map(|s| s.at("name")).filter(|n| n.truthy());
    let skip: Value = names.map(|n| (js_string(n), true)).collect();
    let written = skip.as_object().map_or(0, |m| m.len());
    set(&mut config, "operonSkipMcpApprovals", skip)?;
    make_dir(&write_root())?;
    write(&path, &config::stringify(config))?;
    Ok(json!({ "written": written }))
}

/// `t` without its `{name}-` prefixes: applying again must not add more.
fn bare_name<'a>(mut tool: &'a str, prefix: &str) -> &'a str {
    while let Some(rest) = tool.strip_prefix(prefix) {
        tool = rest;
    }
    tool
}

fn unique(names: impl Iterator<Item = String>) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for name in names {
        if !out.contains(&name) {
            out.push(name);
        }
    }
    out
}

/// Allows each tool by its own name and with the prefix Claude gives it.
fn tool_policy(prefix: &str, tools: &[String]) -> Value {
    let names = tools.iter().flat_map(|t| [t.clone(), format!("{prefix}{t}")]);
    names.map(|name| (name, Value::from("allow"))).collect()
}

/// `buildManagedMcpServers(plugins)`
fn managed_servers(plugins: &Value) -> Vec<Value> {
    let mut seen: Vec<&Value> = Vec::new();
    let mut out = Vec::new();
    for p in plugins.items() {
        let (name, url) = (p.at("name"), p.at("url"));
        if !name.truthy() || !url.truthy() || seen.contains(&name) {
            continue;
        }
        seen.push(name);
        let guess = if re!(r"\/sse(\b|\/)", "i").test(&js_string(url)) { "sse" } else { "http" };
        let transport = if p.at("transport").truthy() { p.at("transport").clone() } else { guess.into() };
        let mut entry = json!({ "name": name, "url": url, "transport": transport });
        if p.at("oauth").truthy() {
            entry.set("oauth", true);
        }
        if !p.at("toolNames").items().is_empty() {
            let prefix = format!("{}-", js_string(name));
            let tools = p.at("toolNames").items().iter().filter_map(Js::non_empty);
            let tools = unique(tools.map(|t| bare_name(t, &prefix).to_string()));
            entry.set("toolPolicy", tool_policy(&prefix, &tools));
        }
        out.push(entry);
    }
    out
}

/// The programs of this machine that were chosen, through our `/api/mcp`.
fn bridge_servers(names: &Value) -> Vec<Value> {
    let find = |name: &Value| LOCAL_PLUGINS.items().iter().find(|p| p.at("name") == name);
    let entry = |p: &Value| {
        let name = p.at("name").text();
        let tools: Vec<String> = p.at("toolNames").items().iter().map(js_string).collect();
        json!({
            "name": name,
            "url": format!("{LOCAL_MCP}{name}/sse"),
            "transport": "sse",
            "toolPolicy": tool_policy(&format!("{name}-"), &tools),
        })
    };
    names.items().iter().filter_map(find).map(entry).collect()
}

/// Servers by address only: a command would run on this machine.
fn custom_servers(plugins: &Value) -> Vec<Value> {
    let valid = plugins.items().iter().filter(|p| p.at("name").truthy() && p.at("url").truthy());
    let entry = |p: &Value| {
        let transport = if p.at("transport").truthy() { p.at("transport").clone() } else { "sse".into() };
        json!({ "name": p.at("name"), "url": p.at("url"), "transport": transport, "custom": true })
    };
    valid.map(entry).collect()
}

/// Our own `/api/mcp` asks for the CLI token.
fn add_token(entry: &mut Value) {
    if entry.at("url").text().starts_with(LOCAL_MCP) {
        entry.set("headers", json!({ "x-9r-cli-token": cli_token() }));
    }
}

/// Entries that the sender did not change stay as they are in the file, with what the user
/// wrote by hand: which tools ask first, and headers.
fn untouched(servers: &mut [Value], sent: &Value, old: &Value, shown: fn(&Value) -> Value) {
    for server in servers {
        let same = |m: &&Value| m.at("name") == server.at("name") && m.at("url") == server.at("url");
        let (Some(old), Some(sent)) = (old.items().iter().find(same), sent.items().iter().find(same)) else { continue };
        if shown(old) == *sent {
            *server = old.clone();
        }
    }
}

/// `{ key: m.key }` of several keys, without those that are not there.
fn pick<const N: usize>(m: &Value, keys: [&'static str; N]) -> Value {
    obj(keys.map(|key| (key, m.get(key).cloned())))
}

fn is_bridge(m: &Value) -> bool {
    m.at("url").text().contains("/api/mcp/")
}

/// A server of the active profile as the page shows it.
fn plugin_of(m: &Value) -> Value {
    let prefix = format!("{}-", m.get("name").map_or("undefined".into(), js_string));
    let policy = spread(m.at("toolPolicy"));
    let tools = policy.as_object().map(entries).unwrap_or_default();
    let tools = unique(tools.iter().map(|(t, _)| bare_name(t, &prefix).to_string()));
    let known = DEFAULT_PLUGINS.items().iter().find(|p| Some(p.at("name")) == m.get("name"));
    let mut plugin = pick(m, ["name", "url", "transport"]);
    plugin.set("oauth", m.at("oauth").truthy());
    plugin.set("toolNames", known.map_or_else(|| json!(tools), |p| p.at("toolNames").clone()));
    plugin
}

/// A server the user added, as the page shows it.
fn custom_of(m: &Value) -> Value {
    let mut entry = pick(m, ["name", "url", "transport"]);
    entry.set("custom", true);
    entry
}

pub fn status() -> Reply {
    attempt("Failed to read cowork settings", || {
        if !roots().iter().chain(&app_paths()).any(|dir| exists(dir)) {
            let message = "Claude Desktop (Cowork mode) not detected";
            return ok(json!({ "installed": false, "config": null, "message": message }));
        }
        let meta = load_lenient(&join(config_dir(), "_meta.json"))?;
        let path = applied_id(&meta).map(|id| join(config_dir(), &format!("{id}.json")));
        let config = path.as_deref().map(load_lenient).transpose()?.unwrap_or_default();

        let url = jsval::or(config.at("inferenceGatewayBaseUrl"), &Value::Null);
        let models = config.at("inferenceModels").items().iter();
        let models = models.map(|m| if m.is_string() { m } else { m.at("name") }).filter(|m| m.truthy());

        let is_local = |m: &Value| LOCAL_PLUGINS.items().iter().any(|p| Some(p.at("name")) == m.get("name"));
        let (mut plugins, mut local, mut custom) = (Vec::new(), Vec::new(), Vec::new());
        for m in config.at("managedMcpServers").items() {
            get(m, "name")?;
            if is_bridge(m) && is_local(m) {
                local.push(m.at("name").clone());
            } else if !m.at("custom").truthy() {
                plugins.push(plugin_of(m));
            }
            if m.at("custom").truthy() || (is_bridge(m) && !is_local(m)) {
                custom.push(custom_of(m));
            }
        }
        ok(json!({
            "installed": true,
            "config": config,
            "hasROrchestrator": config.at("inferenceProvider").eq_str("gateway") && url.truthy(),
            "configPath": path.as_deref().map(path_text),
            "cowork": {
                "appliedId": jsval::or(meta.at("appliedId"), &Value::Null),
                "baseUrl": url,
                "models": models.cloned().collect::<Value>(),
                "provider": jsval::or(config.at("inferenceProvider"), &Value::Null),
                "plugins": plugins,
                "localPlugins": local,
                "customPlugins": custom,
            },
            "defaultPlugins": *DEFAULT_PLUGINS,
            "localStdioPlugins": *LOCAL_PLUGINS,
        }))
    })
}

pub fn apply(body: &[u8]) -> Reply {
    attempt("Failed to apply cowork settings", || {
        let body = parse_body(body)?;
        let (url, key) = (body.at("baseUrl"), body.at("apiKey"));
        if !url.truthy() || !key.truthy() {
            return bad("baseUrl and apiKey are required");
        }
        let models = body.at("models").items().iter().filter(|m| !trim(m.text()).is_empty());
        let models: Vec<Value> = models.map(|name| json!({ "name": name })).collect();
        if models.is_empty() {
            return bad("At least one model is required");
        }
        let path = join(write_config_dir(), &format!("{}.json", ensure_applied_id()?));
        let current = load(&path)?.unwrap_or_default();
        let known = current.at("managedMcpServers");
        // An empty list is a choice; no list means the usual ones.
        let plugins = if body.at("plugins").is_array() { body.at("plugins") } else { &*DEFAULT_PLUGINS };
        let mut servers = managed_servers(plugins);
        untouched(&mut servers, plugins, known, plugin_of);
        let mut custom = custom_servers(body.at("customPlugins"));
        untouched(&mut custom, body.at("customPlugins"), known, custom_of);
        let mut ours = bridge_servers(body.at("localPlugins"));
        ours.extend(custom);
        ours.iter_mut().for_each(add_token);
        servers.extend(ours);

        let changed = set_deployment_mode()?;
        let config = json!({
            "coworkEgressAllowedHosts": ["*"],
            "disabledBuiltinTools": [],
            "isLocalDevMcpEnabled": true,
            "isDesktopExtensionEnabled": true,
            "isDesktopExtensionDirectoryEnabled": true,
            "isDesktopExtensionSignatureRequired": false,
            "isClaudeCodeForDesktopEnabled": true,
            "disableEssentialTelemetry": true,
            "disableNonessentialTelemetry": true,
            "disableNonessentialServices": true,
            "inferenceProvider": "gateway",
            "inferenceGatewayBaseUrl": url,
            "inferenceGatewayApiKey": key,
            "inferenceModels": models,
        });
        // Only the address, the key, the models and the servers are ours to change.
        let gateway = ["inferenceProvider", "inferenceGatewayBaseUrl", "inferenceGatewayApiKey", "inferenceModels", "managedMcpServers"];
        let mut config = tuned(config, &current, &gateway);
        if !servers.is_empty() {
            config.set("managedMcpServers", servers.clone());
        }
        write(&path, &config::stringify(config))?;
        let skipped = write_skip_approvals(&servers).unwrap_or_else(|e| json!({ "error": e.message }));
        let _ = remove_legacy_servers();

        let done = if changed { "Cowork enabled (3p mode set)." } else { "Cowork settings applied." };
        let local = body.at("localPlugins");
        ok(json!({
            "success": true,
            "bootstrapped": changed,
            "message": format!("{done} Quit & reopen Claude Desktop."),
            "configPath": path_text(&path),
            "skipApprovals": skipped,
            "localMcp": { "applied": if local.is_array() { local.clone() } else { json!([]) }, "via": "3p-sse-bridge" },
        }))
    })
}

pub fn reset() -> Reply {
    attempt("Failed to reset cowork settings", || {
        let dir = config_dir();
        let Some(id) = applied_id(&load_lenient(&join(&dir, "_meta.json"))?) else {
            return ok(json!({ "success": true, "message": "No active config to reset" }));
        };
        match write(&join(&dir, &format!("{id}.json")), "{}") {
            Err(e) if e.code == "ENOENT" => {}
            done => done?,
        }
        let _ = write_skip_approvals(&[]);
        let _ = remove_legacy_servers();
        ok(json!({ "success": true, "message": "Cowork config reset" }))
    })
}
