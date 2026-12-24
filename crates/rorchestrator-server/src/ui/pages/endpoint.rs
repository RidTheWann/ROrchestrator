//! API endpoint, tunnel and API keys.
use super::*;

fn model_scope(key: &Value) -> String {
    let access = key.at("access");
    if !access.at("restricted").truthy() { return "All models".into(); }
    match access.at("allow").items().len() {
        0 => "No models".into(),
        1 => "1 model".into(),
        n => format!("{n} models"),
    }
}

#[test]
fn restricted_scope_does_not_imply_unlimited_access() {
    assert_eq!(model_scope(&json!({"access":{"restricted":true,"allow":[]}})), "No models");
    assert_eq!(model_scope(&json!({"access":{"restricted":true,"allow":["a"]}})), "1 model");
    assert_eq!(model_scope(&json!({"access":{"restricted":false,"allow":[]}})), "All models");
}

const EXPIRY: [(&str, &str); 5] =
    [("never", "Never"), ("7d", "In 7 days"), ("30d", "In 30 days"), ("90d", "In 90 days"), ("custom", "On a day of your choice")];

/// The day of an instant on this computer.
fn day(ms: i64) -> String {
    let local = chrono::DateTime::from_timestamp_millis(ms + rorchestrator_db::local::offset_ms(ms)).unwrap_or_default();
    local.format("%Y-%m-%d").to_string()
}

fn day_of(iso: &str) -> String {
    jsval::date::parse(iso).map(day).unwrap_or_default()
}

/// When a key ends: a preset or a day, which shows when it is chosen.
fn expiry(saved: &str) -> String {
    let chosen = if saved.is_empty() { "never" } else { "custom" };
    choice("expiry", "Expires", &EXPIRY, chosen).replacen("<label>", r#"<label class="key-choice">"#, 1)
        + &input("expiresAt", "Last day", "date", &day_of(saved)).replacen("<label>", r#"<label class="custom-key">"#, 1)
}

/// The end that [`expiry`] asks for. The key works through the whole last day. `saved` is the
/// end before the change, which stays as it is while its day is the same.
pub(in crate::ui) fn expires_at(choice: &str, date: &str, saved: &str, now: i64) -> Result<Value> {
    let days = match choice {
        "never" => return Ok(Value::Null),
        "7d" => 7,
        "30d" => 30,
        "90d" => 90,
        _ if date.is_empty() && choice != "custom" => return Ok(Value::Null),
        _ if date.is_empty() => return Err("Choose the last day of the key".into()),
        _ if day_of(saved) == date => return Ok(saved.into()),
        // More than a day: a time that a program sent.
        _ if date.len() > 10 => return Ok(date.into()),
        _ if chrono::NaiveDate::parse_from_str(date, "%Y-%m-%d").is_err() => return Err("Invalid date".into()),
        _ if *date < *day(now) => return Err("The last day of the key is already over".into()),
        _ => return Ok(format!("{date}T23:59:59.999").into()),
    };
    Ok(jsval::date::iso(now + days * 86_400_000).into())
}

#[test]
fn a_key_ends_after_its_last_day() {
    let now = jsval::date::parse("2026-12-24T12:00:00.000Z").unwrap();
    let ends = |choice: &str, date: &str, saved: &str| expires_at(choice, date, saved, now);
    assert_eq!(ends("never", "2027-01-01", "").unwrap(), Value::Null);
    assert_eq!(ends("30d", "", "").unwrap(), "2027-01-23T12:00:00.000Z");
    assert_eq!(ends("custom", "2027-02-01", "").unwrap(), "2027-02-01T23:59:59.999");
    // The same day keeps the exact end, so that saving another field changes nothing.
    let saved = "2027-02-01T12:34:56.000Z";
    assert_eq!(ends("custom", &day_of(saved), saved).unwrap(), saved);
    assert!(expiry(saved).contains(&format!(r#"type="date" name="expiresAt" value="{DATA}{}""#, day_of(saved))));
    for (choice, date) in [("custom", ""), ("custom", "2026-12-01"), ("custom", "tomorrow!!")] {
        assert!(ends(choice, date, "").is_err(), "{choice} {date}");
    }
}

pub(in crate::ui) fn edit_key(k: &Value) -> String {
    let allow = k
        .at("access")
        .at("allow")
        .items()
        .iter()
        .map(Value::text)
        .collect::<Vec<_>>()
        .join("\n");
    let restricted = k.at("access").at("restricted").truthy();
    let limit = k.at("limit");
    let amount = limit
        .at("value")
        .as_f64()
        .map(|n| n.to_string())
        .unwrap_or_default();
    // Compare against the fields the user saw so an unrelated edit in another
    // tab cannot silently undo a new restriction. Never embed the key itself.
    let original = json!({
        "name": k.at("name").text(), "note": k.at("note").text(),
        "access": {"restricted":restricted,"allow":k.at("access").at("allow").items()},
        "limit":limit, "expiresAt":k.at("expiresAt"),
    });
    let fields=[
        hidden("original", &jsval::stringify(&original)),
        input("name","Name","text",k.at("name").text()),
        input("note","Note","text",k.at("note").text()),
        choice("access","Access",&[("All models","All models"),("Restricted","Restricted")],if restricted{"Restricted"}else{"All models"}),
        model_list("allow","Allowed models (one per line)",&allow),
        format!(r#"<label>Limit<input type="number" min="0" step="any" name="limit" value="{amount}"></label>"#),
        choice("type","Unit",&[("tokens","Tokens"),("usd","USD")],limit.at("type").text()),
        choice("reset","Reset",&[("never","Never"),("daily","Daily"),("weekly","Weekly"),("monthly","Monthly")],limit.at("reset").text()),
        expiry(k.at("expiresAt").text()),
    ].concat();
    expandable(
        "Edit",
        &form("edit-key", k.at("id").text(), &fields, "Save"),
    )
}

pub(in crate::ui) fn changed_fields(body: &mut Value, original: &str) {
    let Some(snapshot) = jsval::parse(original).filter(Value::is_object) else { return };
    if let Some(fields) = body.as_object_mut() {
        fields.retain(|k, v| snapshot.get(k) != Some(v));
    }
}

#[test]
fn editing_name_preserves_concurrent_access_changes() {
    let mut update = json!({"name":"after","access":{"restricted":false,"allow":[]},"limit":null});
    changed_fields(&mut update, r#"{"name":"before","access":{"restricted":false,"allow":[]},"limit":null}"#);
    assert_eq!(update, json!({"name":"after"}));
}

/// The addresses that work from the internet, what they still need, and who may use them.
fn from_outside(settings: &Value, status: &Value, open: bool, left: &[(&str, &str)]) -> String {
    let mut links = String::new();
    let on = |key: &str| settings.at(key).truthy();
    for (label, key, prefix, url) in [
        // The address of the tunnel itself changes with every start; the public one stays.
        ("Tunnel", "tunnelEnabled", "", status.at("tunnel").at("publicUrl").non_empty().unwrap_or(settings.at("tunnelUrl").text())),
        ("Tailscale", "tailscaleEnabled", "tailscale-", settings.at("tailscaleUrl").text()),
    ] {
        if !on(key) {
            let button = form("tunnel", &format!("{prefix}enable"), "", "Enable");
            let button = if left.is_empty() { button } else { button.replacen("<button ", "<button disabled ", 1) };
            let _ = write!(links, r#"<div class="endpoint {prefix}"><label>{label}</label><div>{button}</div></div>"#);
            continue;
        }
        let address = if url.is_empty() {
            "<div></div>".into()
        } else {
            let url = format!("{url}/v1");
            format!(
                r#"<input class="lg-inset" readonly id="address-{prefix}open" value="{}">{}"#,
                esc(&url),
                copy(&url, "Copy address")
            )
        };
        let _ = write!(
            links,
            r#"<div class="endpoint {prefix}"><label for="address-{prefix}open">{label}</label>{address}{}</div>"#,
            form("tunnel", &format!("{prefix}disable"), "", "Disable")
        );
    }
    if !left.is_empty() {
        let _ = write!(
            links,
            r#"<p class="mt-4">{}</p>"#,
            lit(if open {
                "This computer can be reached from the internet, but something is missing:"
            } else {
                "Before this computer can be reached from the internet:"
            })
        );
        for (what, place) in left {
            let link = if place.starts_with('#') { "Go to the switch" } else { "Open settings" };
            let _ = write!(links, r#"<p class="tunnel-warning"><span>{}</span> <a href="{place}">{link}</a></p>"#, lit(what));
        }
    }
    if open {
        links += &toggle(settings, "tunnelDashboardAccess", "Allow dashboard access via tunnel");
        links.push_str("<p>When this is on, the dashboard opens at these addresses too, after signing in. When it is off, only apps with a key get an answer there.</p>");
    }
    links
}

#[test]
fn an_open_address_is_the_lasting_one_with_v1() {
    let settings = json!({"tunnelEnabled": true, "tunnelUrl": "https://one-two.trycloudflare.com", "tailscaleEnabled": true,
        "tailscaleUrl": "https://pc.tail1.ts.net", "tunnelDashboardAccess": true});
    let status = json!({"tunnel": {"publicUrl": "https://rabc123.example"}});
    let html = from_outside(&settings, &status, true, &[]).replace(DATA, "");
    for url in ["https://rabc123.example/v1", "https://pc.tail1.ts.net/v1"] {
        assert!(html.contains(&format!(r#"value="{url}""#)) && html.contains(&format!(r#"data-copy="{url}""#)), "{html}");
    }
    assert!(!html.contains("trycloudflare") && html.contains(r#"value="tunnelDashboardAccess""#));
    let html = from_outside(&settings, &Value::Null, true, &[("Turn it on", "/x")]).replace(DATA, "");
    assert!(html.contains("https://one-two.trycloudflare.com/v1") && html.contains("something is missing"));
}

#[test]
fn nothing_can_be_opened_while_something_is_missing() {
    let closed = |left: &[(&str, &str)]| from_outside(&json!({}), &Value::Null, false, left);
    let html = closed(&[("Choose a password", "/dashboard/profile")]);
    assert_eq!(html.matches("<button disabled ").count(), 2);
    assert!(html.contains(r#"<a href="/dashboard/profile">"#) && !html.contains("tunnelDashboardAccess"));
    assert!(!closed(&[]).contains("disabled") && !closed(&[]).contains("tunnel-warning"));
}

pub(in crate::ui) async fn endpoint(c: &Context) -> Result<String> {
    let settings = c.get("/api/settings").await?;
    let mut links = format!(
        r#"<div class="endpoint"><label for="endpoint">Local</label><input class="lg-inset" readonly id="endpoint" value="{}/v1">{}</div>"#,
        esc(&c.origin()),
        copy(&format!("{}/v1", c.origin()), "Copy address")
    );
    let left = crate::api::system::before_opening(&crate::settings().unwrap_or_default());
    let open = settings.at("tunnelEnabled").truthy() || settings.at("tailscaleEnabled").truthy();
    let status = if open { c.get("/api/tunnel/status").await.unwrap_or_default() } else { Value::Null };
    links += &from_outside(&settings, &status, open, &left);
    let mut keys = expandable(
        "+ Create Key",
        &form(
            "key",
            "",
            &[
                text("name", "Name"),
                input("limit", "Limit", "number", "")
                    .replace("type=\"number\"", "type=\"number\" min=\"0\" step=\"any\""),
                select("type", "Unit", &["tokens", "usd"], "tokens"),
                select(
                    "reset",
                    "Reset",
                    &["never", "daily", "weekly", "monthly"],
                    "never",
                ),
                expiry(""),
            ]
            .concat(),
            "Create Key",
        ),
    );
    keys = format!(r#"<div class="key-header">{keys}</div>"#);
    keys += &toggle(&settings, "requireApiKey", "Require API key");
    keys.push_str("<p>Requests without a valid key will be rejected</p>");
    for k in c.get("/api/keys").await?.at("keys").items() {
        let key = k.at("key").text();
        let masked = if key.is_ascii() && key.len() >= 13 {
            format!("{}•••••••••••••••{}", &key[..6], &key[key.len() - 4..])
        } else {
            "••••••••".into()
        };
        let target = k.at("id").text();
        let on = k.at("isActive").truthy();
        let created = esc(k.at("createdAt").text().split('T').next().unwrap_or(""));
        let scope = model_scope(k);
        let _ = write!(
            keys,
            r#"<div class="line key-row" data-key="{}"><div><strong>{}</strong><p><code>{}</code></p><small class="muted">Created {created}　{scope}</small></div>{}{}{}</div>"#,
            esc(target),
            esc(k.at("name").text()),
            esc(&masked),
            form("show-key", target, "", "Show") + &edit_key(k),
            format!(r#"<form method="post">{}{}{}<button type="submit" role="switch" aria-checked="{on}" aria-label="{}"></button></form>"#,
                hidden("action", "toggle-key"), hidden("id", target), hidden("value", if on { "false" } else { "true" }),
                lit(if on { "Pause key" } else { "Resume key" })),
            confirm("delete-key", target, "Delete", &subject(k.at("name").text()))
        );
        if k.at("limitStatus").is_object() {
            keys += &pretty(k.at("limitStatus"))
        }
    }
    keys = format!("<div class=\"keys\">{keys}</div>");
    Ok(model_options(&["llm","embedding","image","tts","stt","video","webSearch","webFetch","systemone"]).await
        + &section("api", "API Endpoint", &links) + &section("vpn_key", "API Keys", &keys))
}

/// Tailscale from the first click to the open address. What a person has to do on the site of
/// Tailscale in between is a page with a link; `ui/js/endpoint.js` waits there and goes on.
async fn tailscale(c: &Context) -> Result<Response> {
    let found = c.get("/api/tunnel/tailscale-check").await?;
    if !found.at("installed").truthy() {
        return Ok(c.page("Tailscale", "", install_page(&found)));
    }
    let result = c.json("POST", "/api/tunnel/tailscale-enable", json!({})).await?;
    if result.at("success").truthy() {
        return Ok(c.notice("Tailscale is on. Your address is ready.", true));
    }
    match step_page(&result)? {
        Some(page) => Ok(c.page("Tailscale", "", page)),
        None => Err(result.at("error").non_empty().unwrap_or("Tailscale could not be started").into()),
    }
}

/// The step that waits for a person, if `result` asks for one.
fn step_page(result: &Value) -> Result<Option<String>> {
    let (step, url, title, text, button) = if result.at("needsLogin").truthy() {
        (
            "login",
            result.at("authUrl"),
            "Sign in to Tailscale",
            "This computer gets its address from your Tailscale account. Open the sign-in page, sign in or make a free account, and come back.",
            "Open the sign-in page",
        )
    } else if result.at("funnelNotEnabled").truthy() {
        (
            "funnel",
            result.at("enableUrl"),
            "Allow Funnel in Tailscale",
            "Funnel is the part of Tailscale that makes this computer reachable from the internet. Your account has to allow it once. Open the page, allow it, and come back.",
            "Open the Funnel page",
        )
    } else {
        return Ok(None);
    };
    let url = url.text();
    if !url::Url::parse(url).is_ok_and(|u| u.scheme() == "https") {
        return Err("Invalid sign-in address".into());
    }
    Ok(Some(format!(
        r#"<section class="lg-surface" data-tailscale="{step}"><h2>{}</h2><p>{}</p><p class="mt-4"><a class="action primary" target="_blank" rel="noopener noreferrer" href="{}">{}</a></p><p class="mt-4" role="status"></p><div class="flex flex-wrap items-center gap-2">{}<a class="action" href="/dashboard/endpoint">Cancel</a></div></section>"#,
        lit(title),
        lit(text),
        esc(url),
        lit(button),
        form("tunnel", "tailscale-enable", "", "Check again")
    )))
}

/// Asks before a program is installed, and says which one.
fn install_page(found: &Value) -> String {
    let brew = found.at("brewAvailable").truthy();
    let windows = found.at("platform").eq_str("win32");
    let how = if windows {
        "The installer is downloaded from pkgs.tailscale.com and started. Windows asks for your permission."
    } else if brew {
        "Homebrew installs the package “tailscale”."
    } else if found.at("platform").eq_str("darwin") {
        "The installer is downloaded from pkgs.tailscale.com and started as administrator."
    } else {
        "The install script of tailscale.com is downloaded and started as administrator."
    };
    let mut fields = hidden("confirmed", "yes");
    if !windows && !brew && !found.at("hasCachedPassword").truthy() {
        fields += &password("sudoPassword", "Administrator password of this computer");
        fields += "<p>It is used for this installation only and is not saved.</p>";
    }
    format!(
        r#"<section class="lg-surface" data-tailscale-install><h2>Install Tailscale?</h2><p>Tailscale is not on this computer yet. It is a program of Tailscale Inc. that gives this computer an address on the internet. You need an account there; the one for personal use is free.</p><p>{}</p>{}<p role="status"></p><pre hidden></pre><p class="mt-4"><a class="action" href="/dashboard/endpoint">Cancel</a></p></section>"#,
        lit(how),
        form("tunnel", "tailscale-install", &fields, "Install Tailscale").replacen("<button ", r#"<button class="action primary" "#, 1)
    )
}

/// Waits for the end of the installation; with scripts the page shows its progress instead.
async fn install(c: &Context, password: &str) -> Result<()> {
    let body = if password.is_empty() { json!({}) } else { json!({"sudoPassword": password}) };
    let res = c.call("POST", "/api/tunnel/tailscale-install", body).await;
    let started = res.status().is_success();
    let bytes = to_bytes(res.into_body(), 4 << 20).await.map_err(|_| "Response too large")?;
    let text = String::from_utf8_lossy(&bytes);
    if !started {
        return Err(jsval::parse(&text).unwrap_or_default().at("error").non_empty().unwrap_or("Tailscale could not be installed").into());
    }
    install_error(&text).map_or(Ok(()), Err)
}

/// What went wrong, by the last of the events.
fn install_error(events: &str) -> Option<String> {
    let last = events.trim_end().rsplit("\n\n").next().unwrap_or_default();
    let (event, data) = last.strip_prefix("event: ").and_then(|e| e.split_once("\ndata: ")).unwrap_or_default();
    let data = jsval::parse(data).unwrap_or_default();
    (event != "done").then(|| data.at("error").non_empty().unwrap_or("Tailscale could not be installed").to_owned())
}

/// Page specific form actions. `None` hands the action to `ui::actions`.
pub(in crate::ui) async fn submit(c: &Context, action: &str, fields: &Form) -> Result<Option<Response>> {
    let f = |key: &str| fields.get(key).map(String::as_str).unwrap_or_default();
    if action != "tunnel" {
        return Ok(None);
    }
    let target = f("id");
    // The API refuses as well. Here it comes before the question whether to install something.
    if !target.ends_with("disable")
        && let Some((message, _)) = crate::api::system::before_opening(&crate::settings().unwrap_or_default()).first()
    {
        return Err((*message).into());
    }
    match target {
        "enable" => {
            c.json("POST", "/api/tunnel/enable", json!({})).await?;
            Ok(Some(c.notice("The tunnel is open. Your address is ready.", true)))
        }
        "disable" | "tailscale-disable" => {
            c.json("POST", &format!("/api/tunnel/{target}"), json!({})).await?;
            Ok(Some(Redirect::to(&c.path).into_response()))
        }
        "tailscale-install" if f("confirmed") != "yes" => Err("Confirmation required".into()),
        "tailscale-install" => {
            install(c, f("sudoPassword")).await?;
            tailscale(c).await.map(Some)
        }
        "tailscale-enable" => tailscale(c).await.map(Some),
        _ => Err("Unknown action".into()),
    }
}

#[test]
fn tailscale_steps_lead_to_its_own_site() {
    let login = step_page(&json!({"success": false, "needsLogin": true, "authUrl": "https://login.tailscale.com/a/1\"><b>"})).unwrap().unwrap();
    assert!(login.contains(r#"data-tailscale="login""#) && login.contains("https://login.tailscale.com/a/1&quot;&gt;&lt;b&gt;"));
    let funnel = step_page(&json!({"funnelNotEnabled": true, "enableUrl": "https://login.tailscale.com/f/funnel?node=x"})).unwrap().unwrap();
    assert!(funnel.contains(r#"data-tailscale="funnel""#) && funnel.contains("https://login.tailscale.com/f/funnel?node=x"));
    assert!(step_page(&json!({"needsLogin": true, "authUrl": "javascript:alert(1)"})).is_err());
    assert!(step_page(&json!({"success": false, "error": "gone"})).unwrap().is_none());
}

#[test]
fn the_installation_is_asked_for_and_its_end_is_read() {
    let windows = install_page(&json!({"installed": false, "platform": "win32"}));
    assert!(windows.contains("pkgs.tailscale.com") && windows.contains(r#"name="confirmed""#) && !windows.contains("sudoPassword"));
    assert!(install_page(&json!({"platform": "linux"})).contains("sudoPassword"));
    assert!(!install_page(&json!({"platform": "linux", "hasCachedPassword": true})).contains("sudoPassword"));
    assert_eq!(install_error("event: progress\ndata: {\"message\":\"x\"}\n\nevent: done\ndata: {\"success\":true}\n\n"), None);
    assert_eq!(install_error("event: error\ndata: {\"error\":\"Download failed\"}\n\n").unwrap(), "Download failed");
    assert!(install_error("").is_some());
}
