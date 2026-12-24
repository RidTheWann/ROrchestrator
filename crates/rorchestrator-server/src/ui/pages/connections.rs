//! Accounts of one provider.
use super::*;
use crate::jobs::ping_schedule;
use rorchestrator_exec::js_engine;

pub(in crate::ui) async fn connections(c: &Context, provider: Option<&str>) -> Result<String> {
    let mut s = String::new();
    if let Some(key) = provider {
        let entry = ai_provider(key);
        if js_engine::is_newer(key) && !js_engine::is_available().await {
            let text = if js_engine::is_only_here(key) {
                "This service needs Node.js 22.13 or newer on this computer."
            } else {
                "There is newer code for this service, which needs Node.js 22.13 or newer on this computer. Until then the older one is used."
            };
            s += &format!(r#"<p class="notice">{} <a class="underline" href="https://nodejs.org" target="_blank" rel="noopener noreferrer">nodejs.org</a></p>"#, lit(text));
        }
        if key == "gitlab" {
            let address = input("baseUrl", "Address of GitLab", "url", "https://gitlab.com");
            let token = address.clone() + &password("token", "Personal access token");
            s += &expandable("+ Add Connection", &form("import-token", key, &token, "Save"));
            let app = address + &text("clientId", "Application ID") + &password("clientSecret", "Secret");
            s += &expandable("Sign in with your own GitLab application", &form("oauth-gitlab", key, &app, "Sign in"));
        } else if crate::api::oauth::has_login(key) {
            s += &form(
                "oauth",
                key,
                "",
                if key == "kiro" {
                    "Sign in with AWS Builder ID"
                } else {
                    "Sign in with provider"
                },
            );
            if key == "kiro" {
                s += &form("kiro-social", "google", "", "Sign in with Google");
                s += &form("kiro-social", "github", "", "Sign in with GitHub");
                let fields =
                    text("startUrl", "AWS access portal URL") + &text("region", "AWS region");
                s += &expandable(
                    "IAM Identity Center",
                    &form("kiro-idc", key, &fields, "Sign in"),
                );
            }
            if !rorchestrator_exec::may_run_here(key) {
                s += "<p>Account linking is available. Chat through this provider is currently unavailable.</p>";
            }
        }
        if rorchestrator_exec::web_login::providers().contains(&key) {
            s += &web_login(key);
        }
        s += &imports(key, c.local);
        if crate::api::oauth::supports_token(key) {
            let mut fields = text("name", "Name") + &password("accessToken", "Access token");
            if key == "antigravity" {
                fields += &text("projectId", "Project ID");
            }
            if matches!(key, "claude" | "google-ai-plan" | "grok-cli") {
                fields += &password("refreshToken", "Refresh token (optional)");
            }
            s += &expandable(
                "+ Add Connection",
                &form("token-account", key, &fields, "Import"),
            );
        }
        if !matches!(key, "trae" | "windsurf") && account::takes_key(key) {
            s += &expandable(
                "+ Add Connection",
                &form(
                    "account",
                    key,
                    &(text("name", "Name")
                        + &if matches!(key, "bedrock" | "bedrock-xai") {
                            provider::aws_fields(&Value::Null, false)
                        } else {
                            let cookie = entry.is_some_and(|e| e.at("category").eq_str("webCookie"));
                            password("apiKey", if cookie { "Cookie" } else if key == "ollama-local" { "API Key (optional)" } else { "API Key" })
                                + &entry.and_then(|e| e.at("authHint").non_empty()).map_or(String::new(), |hint| format!("<p>{}</p>", lit(hint)))
                                + &account::own_fields(key, &Value::Null)
                        }
                        + &account::key_help(key)
                        + &format!(r#"<label><input type="checkbox" name="unchecked"> {}</label>"#, lit("Save without checking the key"))),
                    "Save",
                ),
            );
            let plain = account::own_fields(key, &Value::Null).is_empty() || key == "cloudflare-ai";
            if plain && !matches!(key, "bedrock" | "bedrock-xai") && !entry.is_some_and(|e| e.at("category").eq_str("webCookie")) {
                let hint = if key == "cloudflare-ai" { "One per line, as name|key|account ID" } else { "One per line, as name|key or only the key" };
                s += &expandable("Add several keys", &form("add-keys", key, &area("keys", &lit(hint), ""), "Add"));
            }
        }
    }
    if let Some(key) =
        provider.filter(|id| ai_provider(id).is_none() && !crate::api::oauth::has_login(id))
    {
        if let Ok(Some(node)) = rorchestrator_db::nodes::get_provider_node_by_id(key) {
            let fields = input("name", "Name", "text", node.at("name").text())
                + &input("prefix", "Prefix", "text", node.at("prefix").text())
                + &input("baseUrl", "Base URL", "url", node.at("baseUrl").text())
                + &if node.at("type").eq_str("openai-compatible") {
                    choice("apiType", "OpenAI API", &[("chat", "Chat Completions"), ("responses", "Responses")], node.at("apiType").text())
                } else {
                    String::new()
                };
            s += &expandable("Edit custom provider", &form("edit-node", key, &fields, "Save"));
        }
        s += &confirm("delete-node", key, "Delete custom provider", "");
    }
    let detail = provider.is_some() && c.path.starts_with("/dashboard/providers/");
    let pools = if detail {
        c.get("/api/proxy-pools").await?
    } else {
        Value::Null
    };
    let settings = if detail { c.get("/api/settings").await? } else { Value::Null };
    if let Some(key) = provider.filter(|key| detail && ai_provider(key).is_some_and(|p| p.at("category").eq_str("free") && p.at("noAuth").truthy())) {
        s += &account::without_account(key, &settings, &pools);
    }
    let mut count = 0;
    let all = c.get("/api/providers").await?;
    let own: Vec<&Value> = all.at("connections").items().iter().filter(|a| provider.is_none_or(|p| a.at("provider").eq_str(p))).collect();
    if detail {
        s += &account::several(&own, &pools);
    }
    let now = jsval::env::now_ms();
    for conn in own {
        let key = conn.at("provider").text();
        count += 1;
        let target = conn.at("id").text();
        let label = conn
            .at("name")
            .non_empty()
            .or_else(|| conn.at("email").non_empty())
            .unwrap_or(key);
        let active = conn.at("isActive").truthy();
        let (state, words) = account::state(conn, now);
        let _ = write!(
            s,
            r#"<div class="line account" data-on="{active}" data-state="{state}"><div><strong data-i18n-skip>{1}</strong><small><span data-i18n-skip>{0}</span> · <span class="state" title="{words}">{words}</span></small></div>{2}{3}{4}{5}</div>"#,
            esc(&provider::name(key)),
            esc(label),
            form("test-account", target, "", "Test")
                + &if detail {
                    provider::editor(conn, &pools) + &reconnect(conn) + &auto_ping(conn, &settings, false)
                } else {
                    String::new()
                },
            form("test-quota", target, "", "Quota"),
            form(
                "toggle-account",
                target,
                &hidden("value", if active { "false" } else { "true" }),
                if active { "Disable" } else { "Enable" }
            ),
            confirm("delete-account", target, "Delete", &subject(label))
        );
    }
    if let Some(key) = provider.filter(|_| detail) {
        return provider::detail(c, key, &s, count).await;
    }
    if s.is_empty() {
        s.push_str("<p>No connections</p>")
    }
    Ok(section(
        "dns",
        if provider.is_some() {
            "Connections"
        } else {
            "Quota Tracker"
        },
        &s,
    ))
}

/// Signs in to the same account again. Its name, order and settings stay.
fn reconnect(conn: &Value) -> String {
    let (key, id, data) = (conn.at("provider").text(), conn.at("id").text(), conn.at("providerSpecificData"));
    if !conn.at("authType").eq_str("oauth") || !crate::api::oauth::has_login(key) || matches!(key, "gitlab" | "xiaomi-mimo") {
        return String::new();
    }
    let own = hidden("reconnect", id);
    let method = data.at("authMethod").text();
    match (key, method) {
        ("kiro", "idc") if data.at("startUrl").non_empty().is_some() => {
            let fields = own + &hidden("startUrl", data.at("startUrl").text()) + &hidden("region", data.at("region").text());
            form("kiro-idc", key, &fields, "Sign in again")
        }
        ("kiro", "google" | "github" | "social") => {
            let with = if method == "social" { data.at("provider").text() } else { method };
            form("kiro-social", if with.eq_ignore_ascii_case("github") { "github" } else { "google" }, &own, "Sign in again")
        }
        _ => form("oauth", key, &own, "Sign in again"),
    }
}

fn ping_settings(provider: &str) -> Option<&'static str> {
    match provider {
        "claude" => Some("claudeAutoPing"),
        "codex" => Some("codexAutoPing"),
        _ => None,
    }
}

/// `AutoPingScheduleModal.js`: when the five hours of an account should begin.
pub(super) fn auto_ping(conn: &Value, settings: &Value, on_card: bool) -> String {
    let Some(key) = ping_settings(conn.at("provider").text()).filter(|_| conn.at("authType").eq_str("oauth")) else {
        return String::new();
    };
    let id = conn.at("id").text();
    let saved = settings.at(key).at("schedules").at(id);
    let schedule = ping_schedule::normalize(saved);
    let on_reset = settings.at(key).at("connections").at(id) == &Value::Bool(true);
    let mode = if schedule.is_some() { "schedule" } else if on_reset { "reset" } else { "off" };
    let or = |key: &str, other: &str| saved.get(key).filter(|v| v.truthy()).map_or(other.to_string(), jsval::js_string);
    let field = |name, label, kind, value: &str, hint, attrs| kit::Field { name, label, kind, value, hint, attrs, ..Default::default() }.html();
    let now = schedule.as_ref().map_or(String::new(), |s| {
        format!(r#"<p class="text-sm"><b>Daily pings:</b> <span data-i18n-skip>{}</span></p>"#, esc(&ping_schedule::labels(s).join(" / ")))
    });
    let body = [
        r#"<p class="text-sm text-text-muted">A tiny request starts the five hours of this account: right after the last ones end, or at set times so that they fit your day.</p>"#.into(),
        now,
        r#"<label class="flex flex-col gap-1.5 text-sm font-medium"><span>Mode</span><select class="lg-inset w-full rounded-[14px] py-2 px-3 text-sm" name="mode">"#.into(),
        [("off", "Off"), ("reset", "On reset"), ("schedule", "Schedule")]
            .map(|(value, label)| format!(r#"<option value="{value}"{}>{label}</option>"#, if value == mode { " selected" } else { "" }))
            .concat(),
        r#"</select></label><div class="grid grid-cols-1 gap-3 sm:grid-cols-2" data-schedule>"#.into(),
        field("anchor", "First ping", "time", &or("anchor", "09:30"), "", ""),
        field("timezone", "Time zone", "text", &or("timezone", ""), "Such as Asia/Jakarta. Empty: the zone of this computer.", "data-timezone"),
        field("windowHours", "Window (hours)", "number", &or("windowHours", "5"), "", r#"min="0.5" max="24" step="0.5""#),
        field("slotsPerDay", "Pings per day", "number", &or("slotsPerDay", "3"), "At most as many as fit into 24 hours.", r#"min="1" max="48""#),
        "</div>".into(),
        kit::dialog_buttons("schedule", "Save"),
    ];
    let form = format!(r#"<div class="ref">{}</div>"#, kit::post("auto-ping", id, "ping-form flex flex-col gap-3", &body.concat()));
    if on_card {
        let variant = if mode == "off" { "ghost" } else { "secondary" };
        return format!(r#"<div class="ref mt-2">{}</div>"#, kit::dialog(variant, "sm", "schedule", "Auto-ping", "Auto-ping settings", &form));
    }
    modal(&lit("Auto-ping"), "action", "Auto-ping settings", &form)
}

pub(super) async fn save_auto_ping(c: &Context, fields: &Form) -> Result<()> {
    let f = |key: &str| fields.get(key).map(|v| v.trim()).unwrap_or_default();
    let id = f("id");
    let conn = c.get(&format!("/api/providers/{id}")).await?;
    let key = ping_settings(conn.at("connection").at("provider").text()).ok_or("This account has no auto-ping")?;
    let schedule = match f("mode") {
        "off" | "reset" => json!({"enabled": false}),
        "schedule" => {
            let number = |name: &str| f(name).parse::<f64>().ok().filter(|n| n.is_finite());
            let window = number("windowHours").filter(|n| (0.5..=24.0).contains(n)).ok_or("The window has to be 0.5 to 24 hours")?;
            let most = (24.0 / window).floor().max(1.0);
            let slots = number("slotsPerDay").filter(|n| n.fract() == 0.0 && (1.0..=most).contains(n));
            let slots = slots.ok_or_else(|| format!("Choose 1 to {most} pings per day"))?;
            let anchor = ping_schedule::parse_anchor(&f("anchor").into()).ok_or("Enter the first ping as HH:MM")?;
            let zone = f("timezone");
            if !zone.is_empty() && zone.parse::<chrono_tz::Tz>().is_err() {
                return Err("Unknown time zone".into());
            }
            json!({"enabled": true, "anchor": format!("{:02}:{:02}", anchor.0, anchor.1), "timezone": zone,
                "windowHours": jsval::num::num(window), "slotsPerDay": jsval::num::num(slots)})
        }
        _ => return Err("Choose a mode".into()),
    };
    let mut config = c.get("/api/settings").await?.at(key).clone();
    if !config.is_object() {
        config = json!({});
    }
    for (name, value) in [("connections", json!(f("mode") == "reset")), ("schedules", schedule)] {
        if !config.at(name).is_object() {
            config.set(name, json!({}));
        }
        config.slot(name).set(id, value);
    }
    c.json("PATCH", "/api/settings", json!({(key): config})).await?;
    Ok(())
}

/// `WebLoginButton.js`; `ui/js/web-login.js` opens the window and waits for it.
fn web_login(key: &str) -> String {
    let mut profiles = rorchestrator_exec::web_login::profiles();
    if !profiles.iter().any(|p| p == "default") {
        profiles.insert(0, "default".into());
    }
    let options: String = profiles.iter().map(|p| format!("<option>{}</option>", esc(p))).collect();
    let body = format!(
        r#"<div class="ref flex flex-col gap-3" data-web-login="{}"><p class="text-sm text-text-muted">A browser window opens on this computer. Sign in there by hand; this page updates itself. The cookies stay in the local database.</p><label class="flex flex-col gap-1.5 text-sm font-medium"><span>Browser profile</span><select class="lg-inset w-full rounded-[14px] py-2 px-3 text-sm">{options}</select><span class="text-xs text-text-muted font-normal">Profiles are shared: one Google sign-in serves every provider that accepts it.</span></label><p role="status" class="text-sm"></p><div class="flex flex-wrap items-center justify-end gap-2">{}{}{}</div></div>"#,
        esc(key),
        kit::button("ghost", "md", "add", "New profile", "data-new"),
        kit::button("secondary", "md", "", "Cancel", "data-cancel hidden"),
        kit::button("primary", "md", "open_in_new", "Open browser", "data-start")
    );
    expandable("+ Login via Browser", &body)
}

/// Accounts that come from a program on this computer or from values copied out of it.
fn imports(key: &str, local: bool) -> String {
    match key {
        "zed" if local => form("import-local", key, "", "Import from Zed on this computer"),
        "commandcode" if local => form("import-local", key, "", "Import from the Command Code CLI on this computer"),
        "minimax-code" | "minimax-code-global" if local => form("import-local", key, "", "Use the sign-in of the MiniMax app on this computer"),
        "xiaomi-mimo" if local => {
            let regions = [("cn", "China"), ("sgp", "Singapore"), ("ams", "Europe"), ("ru", "Russia"), ("in", "India")];
            form("import-local", key, "", "Import from MiMo Desktop on this computer")
                + &expandable(
                    "Sign in with a Xiaomi account",
                    &form("mimo-account", key, &(choice("region", "Region", &regions, "cn") + &format!("<p>{}</p>", lit("For the models that run on the weekly quota of your account."))), "Continue"),
                )
        }
        "cursor" => {
            form("import-local", key, "", "Import from Cursor on this computer")
                + &expandable(
                    "Import Token",
                    &form("import-values", key, &(password("accessToken", "Access token") + &text("machineId", "Machine ID")), "Import"),
                )
        }
        "kiro" => {
            form("import-local", key, "", "Import from Kiro on this computer")
                + &expandable("Import Token", &form("import-values", key, &password("refreshToken", "Refresh token"), "Import"))
                + &expandable(
                    "API Key",
                    &form("import-key", key, &(password("apiKey", "API Key") + &text("region", "AWS region (optional)")), "Save"),
                )
                + &expandable(
                    "CLIProxyAPI file",
                    &form("import-file", key, &area("json", "Contents of the auth JSON file", ""), "Import"),
                )
        }
        "codex" | "grok-cli" => expandable(
            "Import accounts",
            &form("import-bulk", key, &area("json", "JSON: a list of accounts, or {accounts: [...]}", ""), "Import"),
        ),
        "iflow" => expandable("Import cookie", &form("import-cookie", key, &password("cookie", "Cookie with BXAuth"), "Import")),
        _ => String::new(),
    }
}

/// Runs the actions of [`imports`].
pub(super) async fn import(c: &Context, action: &str, fields: &Form) -> Result<Option<Response>> {
    let f = |key: &str| fields.get(key).map(|v| v.trim()).unwrap_or_default();
    let (path, body) = match (action, f("id")) {
        ("import-local", provider @ ("zed" | "xiaomi-mimo" | "commandcode")) => {
            let found = c.get(&format!("/api/oauth/{provider}/auto-import")).await?;
            if !found.at("found").truthy() {
                return Err(found.at("error").non_empty().unwrap_or("No signed-in account was found on this computer.").into());
            }
            match provider {
                "zed" => ("/api/oauth/zed/import".to_owned(), found),
                "xiaomi-mimo" => ("/api/oauth/xiaomi-mimo/api-key".to_owned(), found),
                _ => {
                    let name = [found.at("userName"), found.at("keyName")].into_iter().find_map(Js::non_empty).unwrap_or("Command Code CLI");
                    ("/api/providers".to_owned(), json!({"provider": provider, "name": name, "apiKey": found.at("apiKey"), "testStatus": "unknown"}))
                }
            }
        }
        ("import-local", provider @ ("minimax-code" | "minimax-code-global")) => (format!("/api/oauth/{provider}/lease-connect"), json!({})),
        ("import-token", "gitlab") => ("/api/oauth/gitlab/pat".to_owned(), json!({"token": f("token"), "baseUrl": f("baseUrl")})),
        ("add-keys", provider) if account::takes_key(provider) => {
            let (message, ok) = account::add_many(c, provider, f("keys")).await?;
            return Ok(Some(c.notice(&message, ok)));
        }
        ("several-accounts", _) => return account::change_several(c, fields).await.map(Some),
        ("free-proxy", provider) if ai_provider(provider).is_some_and(|p| p.at("noAuth").truthy()) => {
            let rotate = f("rotate");
            if !matches!(rotate, "none" | "round-robin" | "random") {
                return Err("Unknown choice".into());
            }
            account::save_strategy(c, provider, |own| {
                own.set("proxyPoolId", f("pool"));
                own.set("rotateStrategy", rotate);
            })
            .await?;
            return Ok(Some(Redirect::to(&c.path).into_response()));
        }
        ("import-local", provider @ ("cursor" | "kiro")) => {
            let found = c.get(&format!("/api/oauth/{provider}/auto-import")).await?;
            if !found.at("found").truthy() {
                return Err(found.at("error").non_empty().unwrap_or("No signed-in account was found. Import the token instead.").into());
            }
            (format!("/api/oauth/{provider}/import"), found)
        }
        ("import-values", provider @ ("cursor" | "kiro")) => {
            let mut body = json!({});
            for name in ["accessToken", "machineId", "refreshToken"] {
                if !f(name).is_empty() {
                    body.set(name, f(name));
                }
            }
            (format!("/api/oauth/{provider}/import"), body)
        }
        ("import-key", "kiro") => {
            let mut body = json!({"apiKey": f("apiKey")});
            if !f("region").is_empty() {
                body.set("region", f("region"));
            }
            ("/api/oauth/kiro/api-key".to_owned(), body)
        }
        ("import-file", "kiro") => {
            ("/api/oauth/kiro/import-cli-proxy".to_owned(), jsval::parse(f("json")).ok_or("This is not a JSON file")?)
        }
        ("import-bulk", provider @ ("codex" | "grok-cli")) => {
            let body = jsval::parse(f("json")).ok_or("This is not a JSON file")?;
            let done = c.json("POST", &format!("/api/oauth/{provider}/bulk-import"), body).await?;
            let mut message = format!("Imported {} accounts", done.at("success").as_u64().unwrap_or(0));
            for bad in done.at("results").items().iter().filter(|r| !r.at("ok").truthy()) {
                let _ = write!(message, ". Account {}: {}", bad.at("index").as_u64().unwrap_or(0) + 1, bad.at("error").text());
            }
            return Ok(Some(c.notice(&message, done.at("failed").as_u64() == Some(0))));
        }
        ("import-cookie", "iflow") => ("/api/oauth/iflow/cookie".to_owned(), json!({"cookie": f("cookie")})),
        _ => return Ok(None),
    };
    c.json("POST", &path, body).await?;
    Ok(Some(Redirect::to(&c.path).into_response()))
}
