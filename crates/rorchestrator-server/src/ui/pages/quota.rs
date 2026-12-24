//! Quota tracker: `ui/js/quota.js` asks for the limits of each account and draws them.
use super::*;
use crate::api::manage::providers::tells_quota;

/// Accounts on one page of the list.
const SIZES: [u32; 4] = [10, 20, 50, 100];
const SIZE: u32 = 20;

pub(in crate::ui) async fn render(c: &Context) -> Result<String> {
    let accounts = c.get("/api/providers").await?;
    let settings = c.get("/api/settings").await?;
    let mut cards = String::new();
    let mut providers = String::new();
    let mut seen = Vec::new();
    for conn in accounts.at("connections").items() {
        let provider = conn.at("provider").text();
        if !tells_quota(conn) {
            continue;
        }
        let on = conn.at("isActive") != &Value::Bool(false);
        let name = display_name(provider).unwrap_or(provider);
        let account = conn.at("name").non_empty().or_else(|| conn.at("email").non_empty()).unwrap_or(provider);
        let target = conn.at("id").text();
        if !seen.contains(&provider) {
            seen.push(provider);
            let _ = write!(providers, r#"<option value="{}">{}</option>"#, esc(provider), esc(name));
        }
        let _ = write!(
            cards,
            r#"<section class="lg-surface quota-card" data-quota="{}" data-provider="{}" data-on="{on}"><header>{}<div><strong>{}</strong><small>{}</small></div><span class="tag" data-off{}>Turned off</span><span class="tag" data-plan hidden></span></header><div data-limits>{}</div>{}{}</section>"#,
            esc(target),
            esc(provider),
            kit::logo(provider, 28),
            esc(name),
            esc(account),
            if on { " hidden" } else { "" },
            // Without scripts: the plain answer of the API.
            form("test-quota", target, "", "Show quota"),
            credential(provider, target),
            connections::auto_ping(conn, &settings, true),
        );
    }
    if cards.is_empty() {
        let action = r#"<a class="action primary" href="/dashboard/providers">Connect a provider</a>"#;
        return Ok(panel(&empty("data_usage", "Nothing to track yet", "Limits appear here once an account is connected whose provider reports them.", action)));
    }
    Ok(format!(
        r#"<div class="ref quota-bar flex flex-wrap items-center gap-2"><input class="lg-inset h-9 rounded-full px-4 text-sm flex-1 min-w-0" type="search" aria-label="Search accounts" placeholder="Search accounts">{}{}{}<label class="flex items-center gap-2 text-xs text-text-muted"><input type="checkbox" role="switch" data-quota-auto>Auto-refresh</label><span class="text-xs text-text-muted" data-quota-time></span>{}{}{}</div><div class="quota-grid" data-hidden="{}">{cards}</div><nav class="ref flex flex-wrap items-center justify-end gap-2 mt-3" data-quota-pages hidden aria-label="{}">{}{}<span class="text-xs text-text-muted" role="status" data-quota-page></span>{}</nav>"#,
        pick("provider", "Provider", &format!(r#"<option value="">All providers</option>{providers}"#)),
        pick("status", "Status", r#"<option value="">All accounts</option><option value="ok">Available</option><option value="low">Nearly used up</option><option value="error">With a problem</option><option value="off">Turned off</option>"#),
        pick("sort", "Order", r#"<option value="">Default order</option><option value="left">Least left first</option><option value="reset">Expiring first</option>"#),
        kit::button("secondary", "md", "toggle_off", "Turn off empty", "data-quota-stop hidden"),
        kit::button("secondary", "md", "toggle_on", "Turn on available", "data-quota-start hidden"),
        kit::button("secondary", "md", "refresh", "Refresh", "data-quota-refresh"),
        esc(&jsval::stringify(settings.at("quotaVisibility"))),
        lit("Pages of accounts"),
        pick("size", "Accounts per page", &SIZES.map(|n| format!(r#"<option value="{n}"{}>{n}</option>"#, if n == SIZE { " selected" } else { "" })).concat()),
        kit::button("secondary", "sm", "chevron_left", "Previous", "data-quota-back"),
        kit::button("secondary", "sm", "chevron_right", "Next", "data-quota-next")
    ))
}

fn pick(name: &str, label: &str, options: &str) -> String {
    format!(r#"<select class="lg-inset h-9 rounded-full px-3 text-xs" data-quota-{name} aria-label="{label}">{options}</select>"#)
}

/// What a provider wants for its limits besides the key of the chat.
fn wanted(provider: &str) -> &'static Value {
    ai_provider(provider).map_or(&jsval::NULL, |p| p.at("usageCredential"))
}

/// A form for that. What is saved already never comes back.
fn credential(provider: &str, id: &str) -> String {
    let wanted = wanted(provider);
    let Some(title) = wanted.at("title").non_empty() else { return String::new() };
    let mut body = format!(r#"<p class="text-sm text-text-muted">{}</p>"#, lit(wanted.at("prompt").text()));
    for field in wanted.at("fields").items() {
        body += &kit::Field {
            name: field.at("key").text(),
            label: field.at("label").text(),
            kind: if field.at("secret").truthy() { "password" } else { "text" },
            placeholder: field.at("placeholder").text(),
            hint: &lit(field.at("hint").text()),
            ..Default::default()
        }
        .html();
    }
    body += r#"<p class="text-xs text-text-muted">What is saved is not shown again. An empty field leaves it as it is.</p>"#;
    if let Some(url) = wanted.at("helpUrl").non_empty() {
        let _ = write!(body, r#"<a class="text-sm text-primary underline" href="{}">{}</a>"#, esc(url), lit(wanted.at("helpLabel").text()));
    }
    let form = kit::post("quota-key", id, "flex flex-col gap-3", &(body + &kit::dialog_buttons("", "Save")));
    format!(r#"<div class="ref mt-2">{}</div>"#, kit::dialog("secondary", "sm", "key", title, title, &format!(r#"<div class="ref">{form}</div>"#)))
}

async fn save_credential(c: &Context, fields: &Form) -> Result<()> {
    let f = |key: &str| fields.get(key).map(|v| v.trim()).unwrap_or_default();
    let path = format!("/api/providers/{}", f("id"));
    let account = c.get(&path).await?;
    let mut data = json!({});
    for field in wanted(account.at("connection").at("provider").text()).at("fields").items() {
        let key = field.at("key").text();
        if !f(key).is_empty() {
            data.set(key, f(key));
        }
    }
    if data == json!({}) {
        return Err("Enter a value to save.".into());
    }
    c.json("PUT", &path, json!({"providerSpecificData": data})).await.map(|_| ())
}

/// Page specific form actions. `None` hands the action to `ui::actions`.
pub(in crate::ui) async fn submit(c: &Context, action: &str, fields: &Form) -> Result<Option<Response>> {
    match action {
        "auto-ping" => connections::save_auto_ping(c, fields).await?,
        "quota-key" => save_credential(c, fields).await?,
        _ => return Ok(None),
    }
    Ok(Some(Redirect::to(&c.path).into_response()))
}
