//! CLI tool configuration.
use super::*;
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

/// The active keys by name; the page only gets their ids. `info` is what the tool uses
/// now: a key that is already in there stays selected, otherwise the first one is.
async fn key_fields(c: &Context, info: &Value) -> Result<String> {
    let all = c.get("/api/keys").await?;
    let keys: Vec<_> = all.at("keys").items().iter().filter(|k| k.at("isActive").truthy()).collect();
    let current = jsval::stringify(info);
    let used = keys.iter().position(|k| k.at("key").non_empty().is_some_and(|key| current.contains(key)));
    if info.at("settings").at("env").at("ANTHROPIC_AUTH_TOKEN").truthy() {
        // `api::cli_tools::claude` never replaces a token, which may be the user's own.
        let name = used.map_or("Key already in Claude Code", |n| keys[n].at("name").text());
        return Ok(format!(
            r#"<label>API Key<input class="lg-inset" readonly title="Claude Code keeps this key. Reset settings to choose another." value="{}"></label>{}"#,
            esc(name),
            hidden("keyId", "keep")
        ));
    }
    let mut options = String::new();
    for (n, k) in keys.iter().enumerate() {
        let selected = if n == used.unwrap_or(0) { " selected" } else { "" };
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
    for (key, label, suggested) in CLAUDE_ROLES {
        let model = env.at(key).non_empty().unwrap_or(suggested);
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

pub(in crate::ui) async fn tools(c: &Context, tool: Option<&str>) -> Result<String> {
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
                let (main, sub) = crate::api::cli_tools::codex_models(info.at("config").text());
                model_input("model", "Model", &main) + &model_input("subagentModel", "Subagent model (optional)", &sub)
            }
            "hermes" => profiles::hermes_fields(profiles::selected(c)?, &info),
            _ => model_input("model", "Model", ""),
        };
        let fields = [
            input("baseUrl", "Base URL", "url", &c.origin()),
            key_fields(c, &info).await?,
            models,
        ]
        .concat();
        return Ok(model_options(&["llm"]).await + &before + &section(
            "terminal",
            name,
            &(format!(r#"<p><span class="tag">{status}</span></p>"#)
                + &form("tool", t, &fields, "Apply settings")
                + &confirm("reset-tool", t, "Reset settings", &reset)),
        ) + &after);
    }
    let all = c.get("/api/cli-tools/all-statuses").await?;
    let mut grid = String::new();
    for &(key, name) in TOOLS {
        let info = all.at(key);
        let status = if info.at("hasROrchestrator").truthy() {
            "Configured"
        } else if info.at("installed").truthy() {
            "Not configured"
        } else {
            "Not installed"
        };
        let status = if status == "Configured" { "Connected" } else { status };
        grid += &tool_card(key, name, status, &format!("/dashboard/cli-tools/{key}"));
    }
    let mitm: String = [("antigravity", "Antigravity"), ("copilot", "GitHub Copilot"), ("kiro", "Kiro")]
        .iter()
        .map(|(key, name)| tool_card(key, name, "", "/dashboard/mitm"))
        .collect();
    Ok(format!(
        r#"<div class="ref mx-auto flex w-full max-w-5xl flex-col gap-6"><div class="grid grid-cols-1 sm:grid-cols-2 lg:grid-cols-3 gap-3 sm:gap-4">{grid}</div><div class="flex flex-col gap-3 sm:gap-4"><div class="flex items-center gap-2 px-1">{}<h2 class="text-sm font-semibold text-text-main">MITM Tools</h2></div><div class="grid grid-cols-1 sm:grid-cols-2 lg:grid-cols-3 gap-3 sm:gap-4">{mitm}</div></div></div>"#,
        kit::symbol("shield", "text-[18px] text-primary")
    ))
}

/// `ToolSummaryCard.js`
fn tool_card(key: &str, name: &str, status: &str, url: &str) -> String {
    let color = match status {
        "Connected" => "bg-green-500/10 text-green-600 dark:text-green-400",
        "Not configured" => "bg-yellow-500/10 text-yellow-600 dark:text-yellow-400",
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
    if action != "tool" {
        return Ok(None);
    }
    let f = |key: &str| fields.get(key).map(|v| v.trim()).unwrap_or_default();
    let (tool, base, model) = (f("id"), f("baseUrl"), f("model"));
    if !TOOLS.iter().any(|(key, _)| *key == tool) {
        return Err("Unknown tool".into());
    }
    let key = match f("keyId") {
        "keep" if tool == "claude" => String::new(),
        "custom" if f("apiKey").is_empty() => return Err("Enter your API key".into()),
        "custom" => f("apiKey").to_owned(),
        id => {
            let all = c.get("/api/keys").await?;
            let chosen = all.at("keys").items().iter().find(|k| k.at("isActive").truthy() && k.at("id").eq_str(id));
            chosen.ok_or("Select an active API key")?.at("key").text().to_owned()
        }
    };
    let mut body = if tool == "claude" {
        claude_body(fields, base, &key)
    } else {
        json!({"baseUrl":base,"apiKey":key,"model":model,"models":[model]})
    };
    if tool == "codex" {
        body.set("subagentModel", f("subagentModel"));
    }
    if tool == "hermes" {
        return profiles::apply_hermes(c, fields, body).await.map(Some);
    }
    c.json("POST", &format!("/api/cli-tools/{tool}-settings"), body).await?;
    if tool == "claude" {
        c.json("PATCH", "/api/settings", json!({"ccFilterNaming": f("ccFilterNaming") == "on"})).await?;
    }
    Ok(Some(Redirect::to(&c.path).into_response()))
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
