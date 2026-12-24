//! CLI tool configuration.
use super::*;
use crate::api::cli_tools::{Current, GROK_SUBAGENTS, codex_models, current, manual, own_name};
mod guides;
mod profiles;

pub(in crate::ui) const TOOLS: &[(&str, &str)] = &[
    ("claude", "Claude Code"),
    ("openclaw", "Open Claw"),
    ("codex", "OpenAI Codex CLI / App"),
    ("copilot", "GitHub Copilot"),
    ("opencode", "OpenCode"),
    ("cowork", "Claude Cowork"),
    ("cline", "Cline CLI"),
    ("crush", "Crush"),
    ("smelt", "Smelt"),
    ("deepseek-tui", "DeepSeek TUI"),
    ("devin", "Devin"),
    ("droid", "Factory Droid"),
    ("grok-build", "Grok Build"),
    ("hermes", "Hermes"),
    ("jcode", "JCode"),
    ("kilo", "Kilo Code CLI"),
    ("omp", "Oh My Pi"),
    ("pi", "Pi"),
    ("forge", "Forge"),
    ("codewhale", "CodeWhale"),
];

/// Where an app can reach ROrchestrator, with a name for the usual places. Without `/v1`.
async fn addresses(c: &Context) -> Result<Vec<(&'static str, String)>> {
    let settings = c.get("/api/settings").await?;
    let mut all = vec![("This computer", format!("http://127.0.0.1:{}", crate::port()))];
    let mut add = |name: &'static str, url: &str| {
        let url = without_v1(url);
        if !url.is_empty() && !all.iter().any(|(_, known)| known == url) {
            all.push((name, url.to_owned()));
        }
    };
    let host = c.headers.get(header::HOST).and_then(|h| h.to_str().ok()).unwrap_or_default();
    if !crate::client_ip::is_loopback_name(host) {
        add("The address of this page", &c.origin());
    }
    if settings.at("tunnelEnabled").truthy() {
        // The other address of the tunnel changes with every start.
        let status = c.get("/api/tunnel/status").await.unwrap_or_default();
        add("Tunnel", status.at("tunnel").at("publicUrl").non_empty().unwrap_or(settings.at("tunnelUrl").text()));
    }
    if settings.at("tailscaleEnabled").truthy() {
        add("Tailscale", settings.at("tailscaleUrl").text());
    }
    for url in settings.at("toolAddresses").items() {
        add("", url.text());
    }
    Ok(all)
}

fn without_v1(url: &str) -> &str {
    let url = url.trim().trim_end_matches('/');
    url.strip_suffix("/v1").unwrap_or(url)
}

/// Only what may stand in a page: no password in it.
fn valid_address(url: &str) -> Result<&str> {
    let known = url::Url::parse(url).is_ok_and(|u| {
        matches!(u.scheme(), "http" | "https") && u.username().is_empty() && u.password().is_none() && u.query().is_none() && u.fragment().is_none()
    });
    // It is written into files where these have a meaning.
    let plain = !url.contains(|c: char| c.is_whitespace() || c.is_control() || matches!(c, '"' | '\'' | '\\'));
    if known && plain { Ok(without_v1(url)) } else { Err("Enter an address that starts with http:// or https://".into()) }
}

/// `now` is empty until the app is connected; after that its address is selected.
fn address_field(all: &[(&'static str, String)], now: &str) -> String {
    let now = without_v1(now);
    let mut options = String::new();
    let own = Some(("", now.to_owned())).filter(|_| !now.is_empty() && !all.iter().any(|(_, url)| url == now));
    for (name, url) in all.iter().chain(&own) {
        let name = if name.is_empty() { esc(url) } else { lit(name) };
        let _ = write!(options, r#"<option value="{}"{}>{name}</option>"#, esc(url), if url == now { " selected" } else { "" });
    }
    format!(
        r#"<label class="key-choice">Address of ROrchestrator<select class="lg-inset" name="address">{options}<option value="custom">Another address</option></select></label>{}"#,
        input("baseUrl", "Another address", "url", "").replace("<label>", r#"<label class="custom-key">"#)
    )
}

/// The active keys by name; the page only gets their ids. The key that the tool uses now
/// stays selected, otherwise the first one is.
async fn key_fields(c: &Context, tool: &str, now: &Current) -> Result<String> {
    let all = c.get("/api/keys").await?;
    let keys: Vec<_> = all.at("keys").items().iter().filter(|k| k.at("isActive").truthy()).collect();
    let used = keys.iter().position(|k| k.at("key").non_empty().is_some_and(|key| key == now.key));
    if tool == "claude" && !now.key.is_empty() {
        // `api::cli_tools::claude` never replaces a token, which may be the user's own.
        let name = used.map_or("Key already in Claude Code", |n| keys[n].at("name").text());
        return Ok(format!(
            r#"<label>API Key<input class="lg-inset" readonly title="Claude Code keeps this key. Reset settings to choose another." value="{}"></label>{}"#,
            esc(name),
            hidden("keyId", "keep")
        ));
    }
    let mut options = String::new();
    let foreign = used.is_none() && !now.key.is_empty();
    if foreign {
        options += r#"<option value="keep" selected>The key that is set now</option>"#;
    }
    for (n, k) in keys.iter().enumerate() {
        let selected = if n == used.unwrap_or(0) && !foreign { " selected" } else { "" };
        let _ = write!(options, r#"<option value="{}"{selected}>{}</option>"#, esc(k.at("id").text()), esc(k.at("name").text()));
    }
    Ok(format!(
        r#"<label class="key-choice">API Key<select class="lg-inset" name="keyId">{options}<option value="custom">Use a custom key</option></select></label>{}"#,
        password("apiKey", "Custom API key").replace("<label>", r#"<label class="custom-key">"#)
    ))
}

/// The model behind each name that Claude Code offers, with what 9Router suggests.
const CLAUDE_ROLES: [(&str, &str, &str); 4] = [
    ("ANTHROPIC_DEFAULT_FABLE_MODEL", "Claude Fable", "cc/claude-fable-5"),
    ("ANTHROPIC_DEFAULT_OPUS_MODEL", "Claude Opus", "cc/claude-opus-5"),
    ("ANTHROPIC_DEFAULT_SONNET_MODEL", "Claude Sonnet", "cc/claude-sonnet-5"),
    ("ANTHROPIC_DEFAULT_HAIKU_MODEL", "Claude Haiku", "cc/claude-haiku-4-5-20251001"),
];
/// Slightly below the round number, to stay under the limit of the service.
const CLAUDE_WINDOWS: [(&str, &str); 5] =
    [("", "Default"), ("198000", "200K"), ("298000", "300K"), ("498000", "500K"), ("698000", "700K")];

/// What is set, or a suggestion as long as Claude Code is not connected.
fn claude_model<'a>(env: &'a Value, key: &str) -> &'a str {
    let suggested = CLAUDE_ROLES.iter().find(|r| r.0 == key).filter(|_| !env.at("ANTHROPIC_BASE_URL").truthy());
    env.at(key).non_empty().or(suggested.map(|r| r.2)).unwrap_or_default()
}

fn check(name: &str, label: &str, hint: &str, on: bool) -> String {
    let on = if on { " checked" } else { "" };
    format!(r#"<label class="check"><input type="checkbox" name="{name}"{on}><span>{label}<small class="muted">{hint}</small></span></label>"#)
}

/// What `api::cli_tools::claude` replaces on every save, so all of it has to be in the form.
async fn claude_fields(c: &Context, info: &Value) -> Result<String> {
    let env = info.at("settings").at("env");
    let mut fields = String::new();
    // Overrides the four names below, so it shows up only where somebody set it.
    if let Some(model) = env.at("ANTHROPIC_MODEL").non_empty() {
        fields += &model_input("ANTHROPIC_MODEL", "Model for everything", model);
    }
    let mut long = false;
    for (key, label, _) in CLAUDE_ROLES {
        let model = claude_model(env, key);
        long |= model.ends_with("[1m]");
        fields += &model_input(key, label, model);
    }
    fields += &model_input("compactModel", "Model for compaction (optional)", info.at("compactModel").text());
    let window = jsval::js_string(jsval::or(env.at("CLAUDE_CODE_AUTO_COMPACT_WINDOW"), &Value::from("")));
    let mut windows = choice("autoCompactWindow", "Auto-compact window", &CLAUDE_WINDOWS, &window);
    if !CLAUDE_WINDOWS.iter().any(|(value, _)| *value == window) {
        let own = format!(r#"<option value="{0}" selected>{0}</option></select>"#, esc(&window));
        windows = windows.replace("</select>", &own);
    }
    let settings = c.get("/api/settings").await?;
    Ok(fields
        + &windows
        + &check("long", "1M context", "Only for models that really accept 1M tokens.", long)
        + &check(
            "ccFilterNaming",
            "Filter naming requests",
            "Answers the requests that name a topic here, without a model.",
            settings.at("ccFilterNaming").truthy(),
        )
        + &check(
            "exaMcpEnabled",
            "Web search with Exa MCP",
            "Lets other models search the web. Restart Claude Code after saving.",
            info.at("exaMcpEnabled").truthy(),
        ))
}

fn claude_body(fields: &Form, base: &str, key: &str) -> Value {
    let f = |key: &str| fields.get(key).map(|v| v.trim()).unwrap_or_default();
    let on = |key: &str| f(key) == "on";
    let mut env = json!({"ANTHROPIC_BASE_URL": base, "ANTHROPIC_AUTH_TOKEN": key});
    for name in CLAUDE_ROLES.iter().map(|(name, ..)| *name).chain(["ANTHROPIC_MODEL"]) {
        let model = f(name).trim_end_matches("[1m]");
        if !model.is_empty() {
            env.set(name, format!("{model}{}", if on("long") { "[1m]" } else { "" }));
        }
    }
    json!({
        "env": env, "exaMcpEnabled": on("exaMcpEnabled"),
        "autoCompactWindow": f("autoCompactWindow"), "compactModel": f("compactModel"),
    })
}

/// The models of subagents and the like: the name of the field, its label and what is set.
fn more_models(t: &str, info: &Value) -> Vec<(String, String, String)> {
    let (config, settings) = (info.at("config"), info.at("settings"));
    let field = |name: &str, label: &str, model: &str| (name.to_owned(), lit(label), model.to_owned());
    match t {
        "claude" => CLAUDE_ROLES.iter().map(|(key, label, _)| field(key, label, claude_model(settings.at("env"), key))).collect(),
        "codex" => vec![field("subagentModel", "Subagent model (optional)", &codex_models(config.text()).1)],
        "opencode" => {
            let explorer = own_name(config.at("agent").at("explorer").at("model").text());
            vec![field("subagentModel", "Subagent model (optional)", explorer.unwrap_or_default())]
        }
        "cline" => {
            let plan = settings.at("planModeOpenAiModelId");
            let other = plan.non_empty().filter(|m| !settings.at("openAiModelId").eq_str(m));
            vec![field("planModel", "Model for planning (optional)", other.unwrap_or_default())]
        }
        "grok-build" => {
            let model = |kind: &str| settings.at("subagentModels").at(kind).at("model").text().to_owned();
            GROK_SUBAGENTS.iter().map(|kind| (format!("subagent:{kind}"), esc(kind), model(kind))).collect()
        }
        "openclaw" => {
            let field = |(n, agent): (usize, &Value)| {
                let name = agent.at("name").non_empty().unwrap_or(agent.at("id").text());
                (format!("agent:{n}"), esc(name), own_name(agent.at("model").text()).unwrap_or_default().to_owned())
            };
            info.at("agents").items().iter().enumerate().map(field).collect()
        }
        _ => Vec::new(),
    }
}

/// The apps that take a list of models; the first one is the main one.
fn takes_list(t: &str) -> bool {
    matches!(t, "copilot" | "opencode" | "cowork" | "droid" | "pi")
}

/// The MCP servers of Cowork: the kind, what the page shows of it and whether it is on.
fn plugins(info: &Value, connected: bool) -> Vec<(&'static str, &Value, bool)> {
    let now = info.at("cowork");
    let mut all: Vec<(&'static str, &Value, bool)> = Vec::new();
    for p in now.at("plugins").items().iter().filter(|_| connected) {
        all.push(("plugin", p, true));
    }
    for p in info.at("defaultPlugins").items() {
        if !all.iter().any(|(_, known, _)| known.at("name") == p.at("name")) {
            all.push(("plugin", p, !connected));
        }
    }
    for p in info.at("localStdioPlugins").items() {
        all.push(("local", p, now.at("localPlugins").items().contains(p.at("name"))));
    }
    all.extend(now.at("customPlugins").items().iter().map(|p| ("custom", p, true)));
    all
}

fn plugin_fields(info: &Value, connected: bool) -> String {
    let title = |p: &Value| {
        let known = info.at("defaultPlugins").items().iter().find(|d| d.at("name") == p.at("name")).unwrap_or(p);
        let hint = known.at("description").non_empty().map_or_else(|| esc(p.at("url").text()), lit);
        (esc(known.at("title").non_empty().unwrap_or(p.at("name").text())), hint)
    };
    let mut html = String::new();
    for (kind, p, on) in plugins(info, connected) {
        let (title, hint) = title(p);
        html += &check(&esc(&format!("{kind}:{}", p.at("name").text())), &title, &hint, on);
    }
    fold("MCP servers", &html)
}

fn model_fields(t: &str, info: &Value, now: &Current) -> String {
    let connected = !now.url.is_empty();
    let more = more_models(t, info);
    let inputs = |fields: &[(String, String, String)]| -> String {
        let one = |(name, label, model): &(String, String, String)| {
            model_input(name, "", model).replacen("<label>", &format!("<label>{label}"), 1)
        };
        fields.iter().map(one).collect()
    };
    let main = if takes_list(t) {
        model_list("models", "Models (one per line, the main one first)", &now.models.join("\n"))
    } else if t == "omp" {
        String::new()
    } else {
        model_input("model", "Model", now.models.first().map_or("", String::as_str))
    };
    match t {
        "codex" => model_input("model", "Model", &codex_models(info.at("config").text()).0) + &inputs(&more),
        "opencode" => {
            let active = info.at("opencode").at("activeModel").text();
            main + &model_input("activeModel", "Model in use (optional)", active) + &inputs(&more)
        }
        "cowork" => main + &plugin_fields(info, connected),
        "grok-build" => main + &fold("Models of subagents (optional)", &inputs(&more)),
        "openclaw" if !more.is_empty() => {
            let ids: Vec<&Value> = info.at("agents").items().iter().map(|a| a.at("id")).collect();
            main + &hidden("agents", &jsval::stringify(&json!(ids))) + &fold("Models of agents (empty: the main model)", &inputs(&more))
        }
        _ => main + &inputs(&more),
    }
}

/// The settings as text, for a computer that this page cannot reach.
fn manual_text(t: &str, info: &Value, now: &Current, all: &[(&'static str, String)]) -> String {
    let here = |url: &str| {
        let host = url::Url::parse(url).ok().and_then(|u| u.host_str().map(crate::client_ip::is_loopback_name));
        host.unwrap_or(true)
    };
    // What the app here uses, when it works from outside too, or another address that does.
    let set = without_v1(&now.url);
    let others = || all.iter().filter(|(name, _)| !name.is_empty()).map(|(_, url)| url.as_str()).find(|url| !here(url));
    let url = Some(set).filter(|url| !here(url)).or_else(others).unwrap_or(&all[0].1);
    let sub: Vec<String> = more_models(t, info).into_iter().map(|(_, _, model)| model).collect();
    let mut html = format!(
        "<p>{}</p><p>{}</p>",
        lit("Put this text into the settings file on the other computer. Replace YOUR_API_KEY with a key from Address and keys. On Windows, ~ is your user folder."),
        if here(url) { lit("The address in it only works on this computer. Turn on the tunnel or Tailscale first to use another one.") } else { String::new() }
    );
    for (file, text) in manual(t, &format!("{url}/v1"), &now.models, &sub) {
        let _ = write!(html, r#"<div class="line"><code>{}</code>{}</div><pre>{}</pre>"#, esc(file), copy(&text, "Copy text"), esc(&text));
    }
    fold("Set up another computer by hand", &html.replace("<p></p>", ""))
}

/// The addresses that people typed in, with a button to forget them.
fn saved_addresses(all: &[(&'static str, String)]) -> String {
    let rows: String = all
        .iter()
        .filter(|(name, _)| name.is_empty())
        .map(|(_, url)| format!(r#"<div class="line"><code>{}</code>{}</div>"#, esc(url), form("forget-address", "", &hidden("address", url), "Remove")))
        .collect();
    if rows.is_empty() { rows } else { fold("Saved addresses", &rows) }
}

/// What is set now, or nothing when the tool belongs to another service: its address and key
/// are not for us.
fn in_use(t: &str, info: &Value, all: &[(&'static str, String)]) -> Current {
    let now = current(t, info);
    // Claude Code keeps its token whatever is chosen, which the page has to say.
    let ours = t == "claude" || info.at("hasROrchestrator").truthy() || all.iter().any(|(_, url)| url == without_v1(&now.url));
    match valid_address(&now.url) {
        _ if !ours => Current::default(),
        // Such as one with a password in it, which must not get into the page.
        Err(_) if !now.url.is_empty() => Current { url: String::new(), ..now },
        _ => now,
    }
}

pub(in crate::ui) async fn tools(c: &Context, tool: Option<&str>) -> Result<String> {
    if let Some(guide) = tool.and_then(guides::find) {
        return guides::page(c, guide, None).await;
    }
    if let Some(t) = tool {
        let name = TOOLS
            .iter()
            .find(|(key, _)| *key == t)
            .ok_or("Unknown CLI tool")?
            .1;
        let mut before = String::new();
        let mut after = String::new();
        let mut reset = String::new();
        let mut path = format!("/api/cli-tools/{t}-settings");
        if t == "hermes" {
            let profile = profiles::selected(c)?;
            let list = c.get("/api/cli-tools/hermes-profiles").await?;
            before = profiles::hermes_list(&list, profile)?;
            reset = subject(profile) + &hidden("profile", profile);
            path += &format!("?profile={profile}");
        }
        let info = c.get(&path).await?;
        let all = addresses(c).await?;
        let now = in_use(t, &info, &all);
        let status = if info.at("hasROrchestrator").truthy() {
            "Configured"
        } else if info.at("installed").truthy() {
            "Not configured"
        } else {
            "Not installed"
        };
        if t == "devin" {
            return Ok(section("terminal", name, &format!("<p>{}</p><code>{}</code>",
                esc(info.at("message").text()), esc(info.at("version").text()))));
        }
        let models = match t {
            "claude" => claude_fields(c, &info).await?,
            "codex" => {
                after = profiles::codex_list(&c.get("/api/cli-tools/codex-profiles").await?);
                model_fields(t, &info, &now)
            }
            "hermes" => profiles::hermes_fields(profiles::selected(c)?, &info),
            _ => model_fields(t, &info, &now),
        };
        let fields = [address_field(&all, &now.url), key_fields(c, t, &now).await?, models].concat();
        let set = if now.url.is_empty() { String::new() } else { format!(" <code>{}</code>", esc(&now.url)) };
        let hint = if t == "omp" { "<p>All models appear in this app by themselves.</p>" } else { "" };
        return Ok(model_options(&["llm"]).await + &before + &section(
            "terminal",
            name,
            &(format!(r#"<p><span class="tag">{status}</span>{set}</p>{hint}"#)
                + &form("tool", t, &fields, "Apply settings")
                + &confirm("reset-tool", t, "Reset settings", &reset)
                + &manual_text(t, &info, &now, &all)
                + &saved_addresses(&all)),
        ) + &after);
    }
    let all = c.get("/api/cli-tools/all-statuses").await?;
    let mut grid = String::new();
    for &(key, name) in TOOLS {
        let info = all.at(key);
        let status = if info.at("hasROrchestrator").truthy() {
            "Connected"
        } else if info.at("installed").truthy() {
            "Not configured"
        } else if info.at("error").truthy() {
            // Its page says what is wrong with the file.
            "Needs attention"
        } else {
            "Not installed"
        };
        grid += &tool_card(key, name, status, &format!("/dashboard/cli-tools/{key}"));
    }
    let mitm: String = [("antigravity", "Antigravity"), ("copilot", "GitHub Copilot"), ("kiro", "Kiro")]
        .iter()
        .map(|(key, name)| tool_card(key, name, "", "/dashboard/mitm"))
        .collect();
    let by_hand: String = guides::GUIDES.iter().map(|g| tool_card(g.id, g.name, "Guide", &format!("/dashboard/cli-tools/{}", g.id))).collect();
    Ok(format!(
        r#"<div class="ref mx-auto flex w-full max-w-5xl flex-col gap-6"><div class="grid grid-cols-1 sm:grid-cols-2 lg:grid-cols-3 gap-3 sm:gap-4">{grid}</div><div class="flex flex-col gap-3 sm:gap-4"><div class="flex items-center gap-2 px-1">{}<h2 class="text-sm font-semibold text-text-main">Apps to set up by hand</h2></div><div class="grid grid-cols-1 sm:grid-cols-2 lg:grid-cols-3 gap-3 sm:gap-4">{by_hand}</div></div><div class="flex flex-col gap-3 sm:gap-4"><div class="flex items-center gap-2 px-1">{}<h2 class="text-sm font-semibold text-text-main">MITM Tools</h2></div><div class="grid grid-cols-1 sm:grid-cols-2 lg:grid-cols-3 gap-3 sm:gap-4">{mitm}</div></div></div>"#,
        kit::symbol("menu_book", "text-[18px] text-primary"),
        kit::symbol("shield", "text-[18px] text-primary")
    ))
}

/// `ToolSummaryCard.js`
fn tool_card(key: &str, name: &str, status: &str, url: &str) -> String {
    let color = match status {
        "Connected" => "bg-green-500/10 text-green-600 dark:text-green-400",
        "Not configured" | "Needs attention" => "bg-yellow-500/10 text-yellow-600 dark:text-yellow-400",
        _ => "bg-gray-500/10 text-gray-500",
    };
    let chip = if status.is_empty() {
        String::new()
    } else {
        format!(r#"<span class="inline-block mt-1 px-1.5 py-0.5 text-[10px] font-medium rounded-full {color}">{status}</span>"#)
    };
    format!(
        r#"<a href="{url}" class="tool-card block lg-surface rounded-[18px] p-4"><span class="flex items-center gap-3">{}<span class="min-w-0 flex-1"><span class="block font-medium text-sm truncate text-text-main">{}</span>{chip}</span>{}</span></a>"#,
        kit::logo(key, 32),
        esc(name),
        kit::symbol("chevron_right", "text-text-muted text-[18px] shrink-0")
    )
}

/// Page specific form actions. `None` hands the action to `ui::actions`.
pub(in crate::ui) async fn submit(c: &Context, action: &str, fields: &Form) -> Result<Option<Response>> {
    if let Some(response) = profiles::submit(c, action, fields).await? {
        return Ok(Some(response));
    }
    let f = |key: &str| fields.get(key).map(|v| v.trim()).unwrap_or_default();
    match action {
        "tool" => {}
        "guide" => {
            let guide = guides::find(f("id")).ok_or("Unknown tool")?;
            let html = guides::page(c, guide, Some(fields)).await?;
            return Ok(Some(c.page("Apps", "", html)));
        }
        "forget-address" => {
            keep_addresses(c, |saved| saved.retain(|url| url != f("address"))).await?;
            return Ok(Some(Redirect::to(&c.path).into_response()));
        }
        _ => return Ok(None),
    }
    let tool = f("id");
    if !TOOLS.iter().any(|(key, _)| *key == tool) {
        return Err("Unknown tool".into());
    }
    let base = chosen_address(fields)?;
    let settings = format!("/api/cli-tools/{tool}-settings");
    let profile = if tool == "hermes" { format!("?profile={}", profiles::selected(c)?) } else { String::new() };
    let info = c.get(&(settings.clone() + &profile)).await?;
    let all = addresses(c).await?;
    let now = in_use(tool, &info, &all);
    let key = match f("keyId") {
        "keep" if tool == "claude" => String::new(),
        "keep" if !now.key.is_empty() => now.key.clone(),
        "custom" if f("apiKey").is_empty() => return Err("Enter your API key".into()),
        "custom" => f("apiKey").to_owned(),
        id => own_key(c, id).await?,
    };
    if tool == "hermes" {
        let body = json!({"baseUrl": base, "apiKey": key, "model": f("model")});
        let done = profiles::apply_hermes(c, fields, body, &info).await?;
        remember_address(c, &all, base).await?;
        return Ok(Some(done));
    }
    let body = if tool == "claude" { claude_body(fields, base, &key) } else { body_of(tool, fields, &info, &now, base, &key)? };
    c.json("POST", &settings, body).await?;
    if tool == "claude" {
        c.json("PATCH", "/api/settings", json!({"ccFilterNaming": f("ccFilterNaming") == "on"})).await?;
    }
    remember_address(c, &all, base).await?;
    Ok(Some(Redirect::to(&c.path).into_response()))
}

fn chosen_address(fields: &Form) -> Result<&str> {
    let f = |key: &str| fields.get(key).map(|v| v.trim()).unwrap_or_default();
    valid_address(match f("address") {
        "" | "custom" => f("baseUrl"),
        address => address,
    })
}

async fn own_key(c: &Context, id: &str) -> Result<String> {
    let all = c.get("/api/keys").await?;
    let chosen = all.at("keys").items().iter().find(|k| k.at("isActive").truthy() && k.at("id").eq_str(id));
    Ok(chosen.ok_or("Select an active API key")?.at("key").text().to_owned())
}

/// Offers a typed address again the next time. The oldest of many goes.
async fn remember_address(c: &Context, all: &[(&'static str, String)], url: &str) -> Result<()> {
    if all.iter().any(|(_, known)| known == url) {
        return Ok(());
    }
    keep_addresses(c, |saved| {
        saved.push(url.to_owned());
        saved.drain(..saved.len().saturating_sub(8));
    })
    .await
}

async fn keep_addresses(c: &Context, change: impl FnOnce(&mut Vec<String>)) -> Result<()> {
    let settings = c.get("/api/settings").await?;
    let mut saved: Vec<String> = settings.at("toolAddresses").items().iter().map(|v| v.text().to_owned()).collect();
    change(&mut saved);
    c.json("PATCH", "/api/settings", json!({"toolAddresses": saved})).await.map(drop)
}

/// What the settings route of a tool gets: all that is set, with the changes of the form.
fn body_of(tool: &str, fields: &Form, info: &Value, now: &Current, base: &str, key: &str) -> Result<Value> {
    let f = |key: &str| fields.get(key).map(|v| v.trim()).unwrap_or_default();
    let connected = !now.url.is_empty();
    let mut models: Vec<&str> = Vec::new();
    for model in f("models").split([',', '\n']).map(str::trim).filter(|m| !m.is_empty()) {
        if !models.contains(&model) {
            models.push(model);
        }
    }
    let mut body = json!({"baseUrl": base, "apiKey": key});
    if takes_list(tool) {
        if models.is_empty() {
            return Err("Add at least one model".into());
        }
    } else if tool != "omp" {
        if f("model").is_empty() {
            return Err("Choose a model".into());
        }
        body.set("model", f("model"));
        models = vec![f("model")];
    }
    match tool {
        "codex" => body.set("subagentModel", f("subagentModel")),
        "cline" => body.set("planModel", f("planModel")),
        // Claude Desktop adds nothing to this address, so it is the whole one.
        "cowork" => {
            body.set("baseUrl", format!("{base}/v1"));
            let on = |kind: &str| -> Vec<&Value> {
                let chosen = |(k, p, _): &(&str, &Value, bool)| *k == kind && f(&format!("{kind}:{}", p.at("name").text())) == "on";
                plugins(info, connected).into_iter().filter(chosen).map(|(_, p, _)| p).collect()
            };
            body.set("plugins", json!(on("plugin")));
            body.set("localPlugins", on("local").iter().map(|p| p.at("name").clone()).collect::<Value>());
            body.set("customPlugins", json!(on("custom")));
        }
        "opencode" => {
            let (before, active) = (info.at("opencode").at("activeModel").text(), f("activeModel"));
            body.set("replaceModels", true);
            body.set("subagentModel", f("subagentModel"));
            if !active.is_empty() {
                // A model that was taken out of the list cannot stay in use, a new choice belongs to it.
                if !models.contains(&active) && active != before {
                    models.push(active);
                }
                body.set("activeModel", if models.contains(&active) { active } else { models[0] });
            } else if connected && before.is_empty() {
                body.set("keepActiveModel", true);
            } else if connected {
                body.set("activeModel", "");
            }
        }
        "grok-build" => {
            let window = |old: &Value, model: &str| if old.at("model").eq_str(model) { old.at("context_window").clone() } else { Value::Null };
            body.set("contextWindow", window(info.at("settings").at("model"), f("model")));
            let mut subagents = json!({});
            for kind in GROK_SUBAGENTS {
                let model = f(&format!("subagent:{kind}"));
                let old = info.at("settings").at("subagentModels").at(kind);
                subagents.set(kind, json!({"model": model, "contextWindow": window(old, model)}));
            }
            body.set("subagentModels", subagents);
        }
        "openclaw" => {
            let mut agents = json!({});
            for (n, id) in jsval::parse(f("agents")).unwrap_or_default().items().iter().enumerate() {
                if let Some(id) = id.non_empty().filter(|_| !f(&format!("agent:{n}")).is_empty()) {
                    agents.set(id, f(&format!("agent:{n}")));
                }
            }
            body.set("agentModels", agents);
        }
        _ => {}
    }
    body.set("models", json!(models));
    Ok(body)
}

#[test]
fn claude_form_keeps_what_the_api_would_remove() {
    let form = |pairs: &[(&str, &str)]| pairs.iter().map(|(k, v)| (k.to_string(), v.to_string())).collect::<Form>();
    let all = form(&[
        ("ANTHROPIC_DEFAULT_OPUS_MODEL", "cc/a[1m]"),
        ("long", "on"),
        ("exaMcpEnabled", "on"),
        ("autoCompactWindow", "298000"),
        ("compactModel", "cc/b"),
    ]);
    let body = claude_body(&all, "http://localhost", "sk");
    assert_eq!(body.at("env").at("ANTHROPIC_DEFAULT_OPUS_MODEL").text(), "cc/a[1m]");
    assert!(body.at("env").get("ANTHROPIC_MODEL").is_none());
    assert_eq!(body.at("exaMcpEnabled"), &Value::Bool(true));
    assert_eq!((body.at("autoCompactWindow").text(), body.at("compactModel").text()), ("298000", "cc/b"));
    let short = claude_body(&form(&[("ANTHROPIC_DEFAULT_OPUS_MODEL", "cc/a[1m]")]), "http://localhost", "");
    assert_eq!(short.at("env").at("ANTHROPIC_DEFAULT_OPUS_MODEL").text(), "cc/a");
}

#[test]
fn every_tool_has_a_text_with_a_placeholder_for_the_key() {
    let models = ["cc/a".to_string(), "cc/b".to_string()];
    let sub = ["cc/s".to_string(), String::new(), String::new()];
    for (tool, _) in TOOLS {
        let files = manual(tool, "https://x.example/v1", &models, &sub);
        let text: String = files.iter().map(|(_, text)| text.as_str()).collect();
        assert!(*tool == "devin" || text.contains("YOUR_API_KEY") && text.contains("https://x.example"), "{tool}: {text}");
        assert!(matches!(*tool, "devin" | "claude" | "omp") || text.contains("cc/a"), "{tool}: {text}");
        let several = matches!(*tool, "copilot" | "opencode" | "cowork" | "droid" | "pi");
        assert_eq!(text.contains("cc/b"), several, "{tool}: {text}");
        let subagents = matches!(*tool, "claude" | "codex" | "opencode" | "cline" | "grok-build");
        assert_eq!(text.contains("cc/s"), subagents, "{tool}: {text}");
    }
}
