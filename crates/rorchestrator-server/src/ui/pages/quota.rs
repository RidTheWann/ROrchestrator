//! Quota tracker: `ui/js/quota.js` asks for the limits of each account and draws them.
use super::*;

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
        // Compatible providers have no known way to ask.
        if !conn.at("isActive").truthy() || ai_provider(provider).is_none() {
            continue;
        }
        let name = display_name(provider).unwrap_or(provider);
        let account = conn.at("name").non_empty().or_else(|| conn.at("email").non_empty()).unwrap_or(provider);
        let target = conn.at("id").text();
        if !seen.contains(&provider) {
            seen.push(provider);
            let _ = write!(providers, r#"<option value="{}">{}</option>"#, esc(provider), esc(name));
        }
        let _ = write!(
            cards,
            r#"<section class="lg-surface quota-card" data-quota="{}" data-provider="{}"><header>{}<div><strong>{}</strong><small>{}</small></div><span class="tag" data-plan hidden></span></header><div data-limits>{}</div>{}</section>"#,
            esc(target),
            esc(provider),
            kit::logo(provider, 28),
            esc(name),
            esc(account),
            // Without scripts: the plain answer of the API.
            form("test-quota", target, "", "Show quota"),
            connections::auto_ping(conn, &settings, true),
        );
    }
    if cards.is_empty() {
        let action = r#"<a class="action primary" href="/dashboard/providers">Connect a provider</a>"#;
        return Ok(panel(&empty("data_usage", "Nothing to track yet", "Limits appear here once an account is connected.", action)));
    }
    Ok(format!(
        r#"<div class="ref quota-bar flex flex-wrap items-center gap-2"><input class="lg-inset h-9 rounded-full px-4 text-sm flex-1 min-w-0" type="search" aria-label="Search accounts" placeholder="Search accounts">{}{}{}<label class="flex items-center gap-2 text-xs text-text-muted"><input type="checkbox" role="switch" data-quota-auto>Auto-refresh</label><span class="text-xs text-text-muted" data-quota-time></span>{}</div><div class="quota-grid">{cards}</div><nav class="ref flex flex-wrap items-center justify-end gap-2 mt-3" data-quota-pages hidden aria-label="{}">{}{}<span class="text-xs text-text-muted" role="status" data-quota-page></span>{}</nav>"#,
        pick("provider", "Provider", &format!(r#"<option value="">All providers</option>{providers}"#)),
        pick("status", "Status", r#"<option value="">All accounts</option><option value="ok">Available</option><option value="low">Nearly used up</option><option value="error">With a problem</option>"#),
        pick("sort", "Order", r#"<option value="">Default order</option><option value="left">Least left first</option><option value="reset">Expiring first</option>"#),
        kit::button("secondary", "md", "refresh", "Refresh", "data-quota-refresh"),
        lit("Pages of accounts"),
        pick("size", "Accounts per page", &SIZES.map(|n| format!(r#"<option value="{n}"{}>{n}</option>"#, if n == SIZE { " selected" } else { "" })).concat()),
        kit::button("secondary", "sm", "chevron_left", "Previous", "data-quota-back"),
        kit::button("secondary", "sm", "chevron_right", "Next", "data-quota-next")
    ))
}

fn pick(name: &str, label: &str, options: &str) -> String {
    format!(r#"<select class="lg-inset h-9 rounded-full px-3 text-xs" data-quota-{name} aria-label="{label}">{options}</select>"#)
}

/// Page specific form actions. `None` hands the action to `ui::actions`.
pub(in crate::ui) async fn submit(c: &Context, action: &str, fields: &Form) -> Result<Option<Response>> {
    if action != "auto-ping" {
        return Ok(None);
    }
    connections::save_auto_ping(c, fields).await?;
    Ok(Some(Redirect::to(&c.path).into_response()))
}
