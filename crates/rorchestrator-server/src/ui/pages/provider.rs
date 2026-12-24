//! Provider detail, per-provider routing and model visibility.
use super::*;
use crate::api::catalog::{merge_catalog_models, supports_live_catalog};
use rorchestrator_db::connections::{get_provider_connections, read_provider_catalogs};
use rorchestrator_providers::provider::{is_anthropic_compatible, is_openai_compatible};

pub(in crate::ui) fn alias(key: &str) -> &str {
    ai_provider(key)
        .and_then(|entry| {
            entry
                .at("uiAlias")
                .non_empty()
                .or(entry.at("alias").non_empty())
        })
        .unwrap_or(key)
}
/// What the user calls a provider: a custom one has a name and a prefix of its own.
fn of_node(key: &str, field: &str) -> Option<String> {
    let node = rorchestrator_db::nodes::get_provider_node_by_id(key).ok().flatten()?;
    node.at(field).non_empty().map(str::to_string)
}

pub(in crate::ui) fn name(key: &str) -> String {
    display_name(key).map(str::to_string).or_else(|| of_node(key, "name")).unwrap_or_else(|| key.to_string())
}

pub(in crate::ui) async fn catalog(c: &Context, key: &str) -> Result<Vec<(String, String, bool)>> {
    let mut models = Vec::new();
    let mut seen = std::collections::HashSet::new();
    let custom = c.get("/api/models/custom").await?;
    let alias = alias(key);
    let added = custom
        .at("models")
        .items()
        .iter()
        .filter(|m| m.at("providerAlias").eq_str(alias));
    let live = live_models(key);
    let mut offered = if live.is_empty() { rorchestrator_providers::models::models_by_provider_id(key).to_vec() } else { live };
    if key == "kilocode" {
        // A list of its own that anybody can read. The page does not wait long for it.
        let free = c.get("/api/providers/kilo/free-models");
        if let Ok(Ok(free)) = tokio::time::timeout(std::time::Duration::from_secs(3), free).await {
            offered.extend(free.at("models").items().iter().cloned());
        }
    }
    for m in offered.iter().chain(added) {
        let kind = m.at("type").non_empty().or(m.at("kind").non_empty());
        if kind.is_some_and(|kind| kind != "llm") {
            continue;
        }
        let Some(id) = m.at("id").non_empty() else {
            continue;
        };
        if seen.insert(id) {
            models.push((
                id.to_string(),
                m.at("name").non_empty().unwrap_or(id).to_string(),
                m.at("providerAlias").eq_str(alias),
            ));
        }
    }
    Ok(models)
}

/// Every effort that some model knows, the least first.
const EFFORTS: [&str; 8] = ["minimal", "low", "medium", "high", "xhigh", "max", "ultra", "persistent"];

/// What the thinking of a provider can be set to.
pub(in crate::ui) fn is_thinking_mode(mode: &str) -> bool {
    matches!(mode, "auto" | "on" | "off") || EFFORTS.contains(&mode)
}

/// The choices that the models of a provider really have. Empty when none of them thinks.
fn thinking_modes(key: &str, models: &[(String, String, bool)], now: &str) -> Vec<&'static str> {
    let known: std::collections::HashSet<String> =
        models.iter().filter_map(|(id, _, _)| rorchestrator_providers::thinking_levels(Some(key), id)).flatten().collect();
    let efforts = EFFORTS.into_iter().filter(|level| known.contains(*level) || *level == now);
    if known.is_empty() && now == "auto" { Vec::new() } else { ["auto", "on", "off"].into_iter().chain(efforts).collect() }
}

#[test]
fn a_provider_offers_the_efforts_of_its_models() {
    let of = |key: &str, ids: &[&str], now: &str| {
        let models: Vec<_> = ids.iter().map(|id| (id.to_string(), id.to_string(), false)).collect();
        thinking_modes(key, &models, now).join(" ")
    };
    assert_eq!(of("codex", &["gpt-6.3-astra", "gpt-5.5"], "auto"), "auto on off minimal low medium high xhigh max ultra persistent");
    assert_eq!(of("codex", &["gpt-6-luna"], "auto"), "auto on off low medium high xhigh max");
    assert_eq!(of("claude", &["claude-opus-5-6"], "auto"), "auto on off low medium high xhigh max");
    assert_eq!(of("antigravity", &["gemini-4-carbon"], "max"), "auto on off low medium high max", "what is saved stays visible");
    assert_eq!(of("openai", &["gpt-4o"], "auto"), "", "nothing to choose");
}

/// An account whose own list of models can be asked for.
fn live_account(key: &str) -> Option<Value> {
    let accounts = get_provider_connections(Some(key), Some(true)).unwrap_or_default();
    accounts.into_iter().find(supports_live_catalog)
}

/// What the provider listed last, for an account that is still there.
fn live_models(key: &str) -> Vec<Value> {
    if live_account(key).is_none() {
        return Vec::new();
    }
    let saved = read_provider_catalogs(&[key]).unwrap_or_default();
    saved.get(key).map_or_else(Vec::new, |entry| merge_catalog_models(key, entry.at("models").items()))
}

/// `handleImport` of `CompatibleModelsSection.js`: how many models were new.
async fn import_models(c: &Context, key: &str) -> Result<usize> {
    let account = get_provider_connections(Some(key), Some(true)).unwrap_or_default().into_iter().next();
    let account = account.ok_or("Add an active connection first")?;
    let found = c.get(&format!("/api/providers/{}/models", account.at("id").text())).await?;
    let known = catalog(c, key).await?;
    let mut added = std::collections::HashSet::new();
    for m in found.at("models").items() {
        let id = [m.at("id"), m.at("name"), m.at("model")].into_iter().find_map(Js::non_empty).unwrap_or_default();
        if id.is_empty() || known.iter().any(|(have, _, _)| have == id) || !added.insert(id.to_string()) {
            continue;
        }
        let model = json!({"providerAlias": alias(key), "id": id, "name": m.at("name").non_empty().unwrap_or(id)});
        c.json("POST", "/api/models/custom", model).await?;
    }
    Ok(added.len())
}

pub(super) fn aws_fields(data: &Value, edit: bool) -> String {
    let mut fields = input("region", "AWS Region", "text", data.at("region").text());
    fields += &input(
        "profile",
        "AWS profile (instead of keys)",
        "text",
        data.at("profile").text(),
    );
    fields += &input(
        "accessKeyId",
        "Access key ID",
        "text",
        data.at("accessKeyId").text(),
    );
    fields += &password(
        "apiKey",
        if edit {
            "New secret access key (optional)"
        } else {
            "Secret access key"
        },
    );
    fields += &password("sessionToken", "Session token (temporary keys)");
    if edit {
        fields += r#"<label><input name="clearSession" type="checkbox"> Remove stored session token</label>"#;
    }
    fields
}

pub(super) fn editor(conn: &Value, pools: &Value) -> String {
    let mut fields = input("name", "Name", "text", conn.at("name").text());
    fields += &input(
        "priority",
        "Priority",
        "number",
        &conn.at("priority").as_i64().unwrap_or(1).to_string(),
    );
    fields += &input(
        "defaultModel",
        "Default model",
        "text",
        conn.at("defaultModel").text(),
    );
    fields += &account::pool_choice(pools, conn.at("providerSpecificData").at("proxyPoolId").text());
    if matches!(conn.at("provider").text(), "bedrock" | "bedrock-xai") {
        fields += &aws_fields(conn.at("providerSpecificData"), true);
    } else if conn.at("authType").eq_str("apikey") {
        fields += &password("apiKey", "New API key (optional)");
        fields += &account::own_fields(conn.at("provider").text(), conn.at("providerSpecificData"));
    }
    expandable(
        "Edit",
        &form("edit-account", conn.at("id").text(), &fields, "Save"),
    )
}

/// Stands for a stored value that looks like a secret; it never reaches the page.
const KEPT: &str = "••••••";

async fn headers_form(c: &Context, key: &str) -> Result<String> {
    let saved = c.get(&format!("/api/providers/{key}/overrides")).await?;
    let list = |headers: &Value| {
        let mut lines = String::new();
        for (name, value) in headers.as_object().into_iter().flatten() {
            let lower = name.to_lowercase();
            let secret = ["key", "token", "secret", "auth"].iter().any(|word| lower.contains(word));
            let _ = writeln!(lines, "{name}: {}", if secret { KEPT } else { value.text() });
        }
        lines
    };
    let own = area("headers", "One header per line, as Name: value", list(saved.at("headers")).trim_end());
    let builtin = list(saved.at("builtinHeaders"));
    let mut body = form("provider-headers", key, &own, "Save");
    if !builtin.is_empty() {
        let _ = write!(body, "<p>Sent already; a line above replaces it:</p><pre>{}</pre>", esc(builtin.trim_end()));
    }
    Ok(expandable("Request headers", &body))
}

async fn aliases(c: &Context, key: &str) -> Result<String> {
    let all = c.get("/api/models/alias").await?;
    let own = [format!("{}/", alias(key)), format!("{key}/")];
    let mut rows = String::new();
    for (name, model) in all.at("aliases").as_object().into_iter().flatten() {
        let model = model.text();
        if own.iter().any(|prefix| model.starts_with(prefix)) {
            let fields = hidden("alias", name) + &subject(name);
            let _ = write!(
                rows,
                r#"<div class="line"><div><strong>{}</strong><small>{}</small></div>{}</div>"#,
                esc(name),
                esc(model),
                confirm("delete-alias", key, "Delete", &fields)
            );
        }
    }
    let fields = text("alias", "Short name") + &model_input("model", "Model", &own[0]);
    Ok(format!(
        r#"<section class="lg-surface lg-pane provider-detail"><div class="line"><div><h2>Model aliases</h2><p>Another name for a model of this provider.</p></div>{}</div>{rows}</section>"#,
        expandable("+ Add alias", &form("add-alias", key, &fields, "Save"))
    ))
}

pub(super) async fn detail(c: &Context, key: &str, accounts: &str, count: usize) -> Result<String> {
    let name = name(key);
    let alias = alias(key);
    let prefix = of_node(key, "prefix").unwrap_or_else(|| alias.to_string());
    let image = match key {
        "chatgpt" => "openai",
        "minimax-code" | "minimax-code-global" => "minimax",
        _ => key,
    };
    let path = format!("/providers/{image}.png");
    let logo = if asset(&path).is_some() {
        format!(r#"<img alt="" src="{}">"#, esc(&path))
    } else {
        icon("extension")
    };
    let settings = c.get("/api/settings").await?;
    let rr = settings
        .at("providerStrategies")
        .at(key)
        .at("fallbackStrategy")
        .eq_str("round-robin");
    let mode = settings
        .at("providerThinking")
        .at(key)
        .at("mode")
        .non_empty()
        .unwrap_or("auto");
    let switch = hidden("id", key)
        + &hidden("action", "provider-rotation")
        + &hidden("value", if rr { "false" } else { "true" });
    let label = if count == 1 {
        "connection"
    } else {
        "connections"
    };
    let mut html = format!(
        r#"<div class="provider-heading"><a class="muted" href="/dashboard/providers">← Back to Providers</a><div>{logo}<div><h2>{}</h2><p>{count} {label}</p></div></div></div>
<section class="lg-surface lg-pane provider-detail"><div class="line"><h2>Connections</h2>
<form class="line" method="post">{switch}<label for="rotation">Round Robin</label><button id="rotation" role="switch" aria-checked="{rr}" aria-label="Round Robin"></button></form></div>"#,
        esc(&name)
    );
    if rr {
        let own = settings.at("providerStrategies").at(key).at("stickyRoundRobinLimit");
        let now = if own.truthy() { own } else { settings.at("stickyRoundRobinLimit") };
        html += &form("provider-sticky", key, &input("limit", "Requests in a row with the same account", "number", &jsval::js_string(now)), "Save");
    }
    if count == 0 {
        html += r#"<div class="line"><p>No connections yet</p>"#;
    }
    html += accounts;
    if count == 0 {
        html += "</div>";
    }
    html += "</section>";
    let models = catalog(c, key).await?;
    let disabled = c
        .get(&format!(
            "/api/models/disabled?providerAlias={}",
            jsval::text::encode_uri_component(alias)
        ))
        .await?;
    let hidden_ids = disabled.at("ids").items();
    let modes = thinking_modes(key, &models, mode);
    let mut controls = if modes.is_empty() { String::new() } else { form("provider-thinking", key, &select("mode", "Thinking", &modes, mode), "Save") };
    controls += &headers_form(c, key).await?;
    if live_account(key).is_some() {
        controls += &form("refresh-models", key, "", "Refresh models");
    } else if count > 0 && (is_openai_compatible(key) || is_anthropic_compatible(key)) {
        controls += &form("import-models", key, "", "Import from /models");
    }
    if !models.is_empty() {
        let off = models.iter().filter(|(id, _, _)| hidden_ids.iter().any(|v| v.eq_str(id))).count();
        if off > 0 {
            controls += &form("enable-models", key, "", "Enable All");
        }
        if off < models.len() {
            let ask = format!("<p>Disable all {} models?</p>", models.len());
            let body = ask + &form("disable-models", key, &hidden("confirmed", "yes"), "Confirm");
            controls += &modal("Disable All", "action", "Disable All", &body);
        }
    }
    write!(html,r#"<section class="lg-surface lg-pane provider-detail"><div class="line"><h2>Available Models</h2>{controls}</div><div class="model-grid">"#).unwrap();
    for (model, title, custom) in models {
        let off = hidden_ids.iter().any(|v| v.eq_str(&model));
        let action = if off { "enable-model" } else { "disable-model" };
        let verb = if off { "Enable" } else { "Disable" };
        let symbol = if off { "visibility_off" } else { "visibility" };
        let fields = hidden("model", &model) + &hidden("id", key) + &hidden("action", action);
        // As in the name that a client sends: the effort in brackets, where the model has it.
        let effort = rorchestrator_providers::thinking_levels(Some(key), &model).is_some_and(|l| l.iter().any(|l| l == mode));
        let plain = format!("{prefix}/{model}");
        let full = if effort { format!("{plain}({mode})") } else { plain.clone() };
        let test = hidden("model", &plain) + &hidden("id", key) + &hidden("action", "test-model");
        let copy = copy(&full, "Copy the name");
        let full = esc(&full);
        write!(html,r#"<div class="model-card" data-disabled="{off}"><span class="material-symbols-outlined">smart_toy</span><div><code title="{full}">{full}</code><small>{}</small></div>{copy}<form method="post">{test}<button aria-label="Test {full}" title="Test"><span class="material-symbols-outlined">play_arrow</span></button></form><form method="post">{fields}<button aria-label="{verb} {full}" title="{verb}"><span class="material-symbols-outlined">{symbol}</span></button></form>"#,esc(&title)).unwrap();
        if custom {
            html += &confirm("delete-model", key, "Remove", &hidden("model", &model));
        }
        html += "</div>";
    }
    html += "</div>";
    html += &expandable(
        "+ Add Model",
        &form(
            "add-model",
            key,
            &(text("model", "Model ID")
                + &text("name", "Display name")
                + &text("upstream", "Upstream model ID")),
            "Add Model",
        ),
    );
    html += "</section>";
    html += &aliases(c, key).await?;
    Ok(model_options(&["llm"]).await + &html)
}

/// Page specific form actions. `None` hands the action to `ui::actions`.
pub(in crate::ui) async fn submit(c: &Context, action: &str, fields: &Form) -> Result<Option<Response>> {
    let f = |key: &str| fields.get(key).map(|v| v.trim()).unwrap_or_default();
    match action {
        "add-alias" => {
            c.json("PUT", "/api/models/alias", json!({"alias": f("alias"), "model": f("model")})).await?;
        }
        "auto-ping" => connections::save_auto_ping(c, fields).await?,
        "refresh-models" => {
            let account = live_account(f("id")).ok_or("No active account to ask")?;
            let found = c.json("POST", &format!("/api/providers/{}/models", account.at("id").text()), json!({})).await?;
            if let Some(warning) = found.at("warning").non_empty() {
                return Ok(Some(c.notice(warning, false)));
            }
        }
        "import-models" => {
            if import_models(c, f("id")).await? == 0 {
                return Ok(Some(c.notice("No new models were added.", true)));
            }
        }
        "delete-alias" if f("confirmed") == "yes" => {
            let name = jsval::text::encode_uri_component(f("alias"));
            c.json("DELETE", &format!("/api/models/alias?alias={name}"), Value::Null).await?;
        }
        "test-model" => {
            let answer = c.json("POST", "/api/models/test", json!({"model": f("model")})).await?;
            let ok = answer.at("ok").truthy();
            let message = if ok {
                format!("{} answers. ({} ms)", f("model"), answer.at("latencyMs").as_u64().unwrap_or(0))
            } else {
                format!("{} does not answer: {}", f("model"), answer.at("error").non_empty().unwrap_or("no reason given"))
            };
            return Ok(Some(c.notice(&message, ok)));
        }
        "provider-sticky" => {
            let limit: u32 = f("limit").parse().ok().filter(|n| (1..=1000).contains(n)).ok_or("Enter a number from 1 to 1000")?;
            account::save_strategy(c, f("id"), |own| own.set("stickyRoundRobinLimit", limit)).await?;
        }
        "provider-headers" if ai_provider(f("id")).is_some() || of_node(f("id"), "name").is_some() => {
            let path = format!("/api/providers/{}/overrides", f("id"));
            let saved = c.get(&path).await?;
            let mut headers = json!({});
            for line in f("headers").lines().filter(|line| !line.trim().is_empty()) {
                let (name, value) = line.split_once(':').ok_or("Write each header as Name: value")?;
                let (name, value) = (name.trim(), value.trim());
                headers.set(name, if value == KEPT { saved.at("headers").at(name).text() } else { value });
            }
            c.json("PUT", &path, json!({"headers": headers})).await?;
        }
        _ => return connections::import(c, action, fields).await,
    }
    Ok(Some(Redirect::to(&c.path).into_response()))
}
