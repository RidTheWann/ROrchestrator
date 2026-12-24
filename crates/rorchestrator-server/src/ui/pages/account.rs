//! What an account needs besides its key, how it is doing, and changes to several at once.
use super::*;
use futures_util::future::join_all;
use std::time::Duration;

const AZURE_VERSION: &str = "2024-10-01-preview";

/// Fields of services that need more than a key. AWS has a form of its own.
pub(super) fn own_fields(key: &str, data: &Value) -> String {
    let of = |name: &str| data.at(name).text();
    match key {
        "azure" => {
            let more: Vec<&str> = data.at("enabledModels").items().iter().map(Js::text).collect();
            let pool = data.at("deploymentMode").eq_str("pool");
            input("azureEndpoint", "Endpoint, such as https://name.openai.azure.com", "url", of("azureEndpoint"))
                + &input("deployment", "Deployment name", "text", of("deployment"))
                + &input("apiVersion", "API version", "text", data.at("apiVersion").non_empty().unwrap_or(AZURE_VERSION))
                + &input("organization", "Organization (optional)", "text", of("organization"))
                + &area("deployments", &lit("Several deployments, one name per line (optional)"), &if pool { more.join("\n") } else { String::new() })
        }
        "cloudflare-ai" => input("accountId", "Account ID", "text", of("accountId")),
        "ollama-local" => input("baseUrl", "Address of Ollama, when it runs on another computer", "url", of("baseUrl")),
        "aws-polly" => input("accessKeyId", "Access key ID", "text", of("accessKeyId")) + &input("region", "AWS Region", "text", of("region")),
        _ => {
            let entry = ai_provider(key).unwrap_or(&jsval::NULL);
            let regions: Vec<(&str, &str)> = entry.at("regions").items().iter().map(|r| (r.at("id").text(), r.at("label").text())).collect();
            if regions.is_empty() {
                return String::new();
            }
            let now = data.at("region").non_empty().or(entry.at("defaultRegion").non_empty()).unwrap_or(regions[0].0);
            choice("region", "Region", &regions, now)
        }
    }
}

/// `providerSpecificData` from [`own_fields`]; `None` when the service has none.
pub(in crate::ui) fn read_own_fields(key: &str, fields: &Form) -> Result<Option<Value>> {
    let f = |name: &str| fields.get(name).map(|v| v.trim()).unwrap_or_default();
    Ok(Some(match key {
        "azure" => {
            let more: Vec<&str> = f("deployments").lines().map(str::trim).filter(|l| !l.is_empty()).collect();
            if !f("azureEndpoint").starts_with("https://") {
                return Err("Enter the endpoint of your Azure resource. It begins with https://".into());
            }
            if f("deployment").is_empty() && more.is_empty() {
                return Err("Enter the name of a deployment".into());
            }
            let version = if f("apiVersion").is_empty() { AZURE_VERSION } else { f("apiVersion") };
            let mode = if more.is_empty() { "fixed" } else { "pool" };
            json!({"azureEndpoint": f("azureEndpoint"), "deployment": f("deployment"), "apiVersion": version,
                "organization": f("organization"), "deploymentMode": mode, "enabledModels": more})
        }
        "cloudflare-ai" if f("accountId").is_empty() => return Err("Enter the account ID. It is in the address of your Cloudflare dashboard.".into()),
        "cloudflare-ai" => json!({"accountId": f("accountId")}),
        "ollama-local" => json!({"baseUrl": f("baseUrl")}),
        "aws-polly" => json!({"accessKeyId": f("accessKeyId"), "region": f("region")}),
        _ if ai_provider(key).is_some_and(|p| p.at("regions").items().iter().any(|r| r.at("id").eq_str(f("region")))) => {
            json!({"region": f("region")})
        }
        _ => return Ok(None),
    }))
}

/// Whether a key can be added to this service.
pub(super) fn takes_key(key: &str) -> bool {
    ai_provider(key).is_none_or(|e| {
        matches!(e.at("category").text(), "apikey" | "freeTier" | "webCookie")
            || e.at("authModes").items().iter().any(|mode| mode.eq_str("apikey"))
    })
}

/// Where the service hands out its keys, and what it says about them.
pub(super) fn key_help(key: &str) -> String {
    let notice = ai_provider(key).unwrap_or(&jsval::NULL).at("display").at("notice");
    let mut html = notice.at("text").non_empty().map_or(String::new(), |text| format!("<p>{}</p>", lit(text)));
    let links = [(notice.at("apiKeyUrl"), "Get a key"), (notice.at("signupUrl"), "Create an account")];
    for (url, label) in links {
        if let Some(url) = url.non_empty().filter(|u| u.starts_with("https://")) {
            let _ = write!(html, r#"<p><a target="_blank" rel="noopener noreferrer" href="{}">{}</a></p>"#, esc(url), lit(label));
        }
    }
    html
}

/// What the service says to a key: `Some(false)` only when it refused it. A service that cannot be
/// reached, or that has no way to ask, says nothing.
async fn check(c: &Context, key: &str, secret: &str, own: Option<&Value>) -> Option<bool> {
    let mut body = json!({"provider": key, "apiKey": secret});
    body.set_opt("providerSpecificData", own.cloned());
    let asked = c.json("POST", "/api/providers/validate", body);
    let answer = tokio::time::timeout(Duration::from_secs(20), asked).await.ok()?.ok()?;
    match answer.at("valid") {
        Value::Bool(true) => Some(true),
        _ if answer.at("error").eq_str("Invalid API key") => Some(false),
        _ => None,
    }
}

/// Adds an account with a key, after the service took it.
pub(in crate::ui) async fn add(c: &Context, key: &str, fields: &Form, aws: Option<Value>) -> Result<()> {
    let f = |name: &str| fields.get(name).map(|v| v.trim()).unwrap_or_default();
    let own = if aws.is_some() { aws } else { read_own_fields(key, fields)? };
    let known = if f("unchecked") == "on" { None } else { check(c, key, f("apiKey"), own.as_ref()).await };
    if known == Some(false) {
        return Err("The service does not accept this key. Check it and try again, or save it without checking.".into());
    }
    let mut body = json!({"provider": key, "name": f("name"), "apiKey": f("apiKey"), "testStatus": if known == Some(true) { "active" } else { "unknown" }});
    body.set_opt("providerSpecificData", own);
    c.json("POST", "/api/providers", body).await?;
    Ok(())
}

/// A line of the list of keys: `name|key`, or only the key. Cloudflare has the account after it.
fn key_line(line: &str) -> (Option<&str>, &str, Option<&str>) {
    let parts: Vec<&str> = line.split('|').map(str::trim).collect();
    match parts[..] {
        [key] => (None, key, None),
        [name, key] => (Some(name).filter(|n| !n.is_empty()), key, None),
        [name, key, account, ..] => (Some(name).filter(|n| !n.is_empty()), key, Some(account).filter(|a| !a.is_empty())),
        [] => (None, "", None),
    }
}

#[test]
fn keys_come_with_and_without_a_name() {
    assert_eq!(key_line("sk-1"), (None, "sk-1", None));
    assert_eq!(key_line(" work | sk-1 "), (Some("work"), "sk-1", None));
    assert_eq!(key_line("work|sk-1|acc"), (Some("work"), "sk-1", Some("acc")));
    assert_eq!(key_line("|sk-1"), (None, "sk-1", None));
}

/// Adds many keys; what happened, and whether all went well.
pub(super) async fn add_many(c: &Context, key: &str, text: &str) -> Result<(String, bool)> {
    let lines: Vec<_> = text.lines().map(key_line).filter(|(_, secret, _)| !secret.is_empty()).collect();
    if lines.is_empty() || lines.len() > 200 {
        return Err("Enter up to 200 keys, one per line".into());
    }
    let own: Vec<Option<Value>> = lines.iter().map(|(_, _, account)| account.map(|id| json!({"accountId": id}))).collect();
    let known = join_all(lines.iter().zip(&own).map(|((_, secret, _), own)| check(c, key, secret, own.as_ref()))).await;
    let all = c.get("/api/providers").await?;
    let mut names: Vec<String> =
        all.at("connections").items().iter().filter(|a| a.at("provider").eq_str(key)).map(|a| a.at("name").text().to_string()).collect();
    let (mut added, mut problems, mut n) = (0, String::new(), 0);
    for (i, ((name, secret, _), own)) in lines.iter().zip(own).enumerate() {
        let name = name.map_or_else(
            || loop {
                n += 1;
                let next = format!("{} {n}", provider::name(key));
                if !names.contains(&next) { break next }
            },
            str::to_string,
        );
        let status = match known[i] {
            Some(false) => {
                let _ = write!(problems, "\n{name}: the service does not accept this key.");
                continue;
            }
            Some(true) => "active",
            None => "unknown",
        };
        let mut body = json!({"provider": key, "name": name, "apiKey": secret, "testStatus": status});
        body.set_opt("providerSpecificData", own);
        match c.json("POST", "/api/providers", body).await {
            Ok(_) => added += 1,
            Err(e) => {
                let _ = write!(problems, "\n{name}: {e}");
            }
        }
        names.push(name);
    }
    Ok((format!("Added {added} of {} keys.{problems}", lines.len()), problems.is_empty()))
}

/// How an account is doing: a word for the style, and the words for the user.
pub(super) fn state(account: &Value, now: i64) -> (&'static str, String) {
    if account.at("isActive") == &Value::Bool(false) {
        return ("off", lit("Off"));
    }
    let locks = account.as_object().into_iter().flatten().filter(|(key, _)| key.starts_with("modelLock_"));
    let until = locks.filter_map(|(_, v)| v.as_i64().or_else(|| jsval::date::parse(v.text()))).filter(|t| *t > now).min();
    if let Some(until) = until {
        let minutes = (until - now + 59_999) / 60_000;
        let time = if minutes < 120 { format!("{minutes} min") } else { format!("{} h", minutes / 60) };
        return ("wait", format!("{} {time}", lit("Has a break for")));
    }
    match account.at("testStatus").text() {
        "success" | "active" | "unavailable" => ("ok", lit("Works")),
        "" | "unknown" => ("new", lit("Not tested yet")),
        "expired" => ("bad", lit("Sign in again")),
        _ => {
            let why = account.at("lastError").non_empty().map(|e| e.chars().take(200).collect::<String>());
            ("bad", why.map_or_else(|| lit("Does not work"), |e| esc(&e)))
        }
    }
}

#[test]
fn an_account_says_how_it_is_doing() {
    let of = |v: Value| { let (kind, words) = state(&v, 1_000_000); (kind, words.replace(DATA, "")) };
    assert_eq!(of(json!({"testStatus": "active"})).0, "ok");
    assert_eq!(of(json!({"testStatus": "active", "isActive": false})).0, "off");
    assert_eq!(of(json!({"testStatus": "unavailable", "modelLock_m": 1_000_000 + 90_000})), ("wait", format!("{} 2 min", lit("Has a break for"))));
    assert_eq!(of(json!({"testStatus": "unavailable", "modelLock_m": 5})).0, "ok", "the break is over");
    assert_eq!(of(json!({"testStatus": "error", "lastError": "<b>no</b>"})), ("bad", "&lt;b&gt;no&lt;/b&gt;".into()));
    assert_eq!(of(json!({})).0, "new");
}

/// The form for several accounts of a service.
pub(super) fn several(accounts: &[&Value], pools: &Value) -> String {
    if accounts.len() < 2 {
        return String::new();
    }
    let mut fields = String::from(r#"<div class="several">"#);
    for a in accounts {
        let name = a.at("name").non_empty().or(a.at("email").non_empty()).unwrap_or("Account");
        let _ = write!(fields, r#"<label><input type="checkbox" name="account-{}" checked> <span data-i18n-skip>{}</span></label>"#, esc(a.at("id").text()), esc(name));
    }
    fields += "</div>";
    fields += &choice("what", "What to do with them", &[("test", "Test"), ("on", "Enable"), ("off", "Disable"), ("pool", "Use a proxy pool"), ("delete", "Delete")], "test");
    fields += &pool_choice(pools, "");
    fields += &format!(r#"<label><input type="checkbox" name="sure"> {}</label>"#, lit("Yes, delete them. This cannot be undone."));
    expandable("Several at once", &form("several-accounts", "", &fields, "Go"))
}

pub(super) fn pool_choice(pools: &Value, selected: &str) -> String {
    let mut html = format!(r#"<label>{}<select class="lg-inset" name="pool"><option value="">{}</option>"#, lit("Proxy Pool"), lit("None"));
    for pool in pools.at("proxyPools").items() {
        let id = pool.at("id").text();
        let mark = if selected == id { " selected" } else { "" };
        let _ = write!(html, r#"<option value="{}"{mark}>{}</option>"#, esc(id), esc(pool.at("name").text()));
    }
    html + "</select></label>"
}

pub(super) async fn change_several(c: &Context, fields: &Form) -> Result<Response> {
    let f = |name: &str| fields.get(name).map(|v| v.trim()).unwrap_or_default();
    let ids: Vec<&str> = fields.keys().filter_map(|k| k.strip_prefix("account-")).filter(|v| id(v)).collect();
    if ids.is_empty() {
        return Err("Choose at least one account".into());
    }
    let what = f("what");
    if what == "delete" && f("sure") != "on" {
        return Err("Tick the box to delete these accounts".into());
    }
    if what == "test" {
        let tests = join_all(ids.iter().map(|id| async move { c.json("POST", &format!("/api/providers/{id}/test"), json!({})).await })).await;
        let bad = tests.iter().filter(|r| !r.as_ref().is_ok_and(|r| r.at("valid").truthy())).count();
        return Ok(c.notice(&format!("{} of {} accounts work.", ids.len() - bad, ids.len()), bad == 0));
    }
    for id in &ids {
        let path = format!("/api/providers/{id}");
        match what {
            "delete" => c.json("DELETE", &path, Value::Null).await?,
            "on" | "off" => c.json("PUT", &path, json!({"isActive": what == "on"})).await?,
            "pool" => c.json("PUT", &path, json!({"proxyPoolId": f("pool")})).await?,
            _ => return Err("Unknown action".into()),
        };
    }
    Ok(Redirect::to(&c.path).into_response())
}

/// A free service without an account can still go through a proxy.
pub(super) fn without_account(key: &str, settings: &Value, pools: &Value) -> String {
    let saved = settings.at("providerStrategies").at(key);
    let rotate = saved.at("rotateStrategy").non_empty().unwrap_or("none");
    let fields = pool_choice(pools, saved.at("proxyPoolId").text())
        + &choice("rotate", "Change the proxy", &[("none", "Never"), ("round-robin", "In turn, through all pools"), ("random", "At random")], rotate);
    format!("<p>{}</p>", lit("Ready to use: this service needs no account."))
        + &expandable("Proxy", &form("free-proxy", key, &fields, "Save"))
}

/// Changes what is stored for one provider under `providerStrategies`, and keeps the rest.
pub(super) async fn save_strategy(c: &Context, key: &str, change: impl FnOnce(&mut Value)) -> Result<()> {
    let mut all = c.get("/api/settings").await?.at("providerStrategies").clone();
    if !all.is_object() {
        all = json!({});
    }
    if !all.at(key).is_object() {
        all.set(key, json!({}));
    }
    change(all.slot(key));
    if all.at(key).as_object().is_some_and(|own| own.is_empty()) {
        all.del(key);
    }
    c.json("PATCH", "/api/settings", json!({"providerStrategies": all})).await?;
    Ok(())
}
