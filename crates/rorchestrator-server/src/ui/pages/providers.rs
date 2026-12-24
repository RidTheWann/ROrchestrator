//! Provider grid and custom provider form.
use super::*;

fn healthy(account: &Value, now: i64) -> bool {
    match account.at("testStatus").text() {
        "success" | "active" => true,
        "unavailable" => !account.as_object().into_iter().flatten().any(|(key, until)| {
            key.starts_with("modelLock_") && until.as_i64().or_else(|| jsval::date::parse(until.text())).is_some_and(|t| t > now)
        }),
        _ => false,
    }
}

#[test]
fn readiness_tracks_cooldown() {
    let row = json!({"testStatus":"unavailable","modelLock_a":"2026-01-01T00:00:00Z"});
    let end = jsval::date::parse("2026-01-01T00:00:00Z").unwrap();
    assert!(!healthy(&row, end - 1));
    assert!(healthy(&row, end));
    assert!(!healthy(&json!({"testStatus":"expired"}), end));
    assert!(healthy(&json!({"testStatus":"success"}), end));
}

pub(in crate::ui) fn node_form(selected: &str) -> String {
    form(
        "node",
        "",
        &[
            text("name", "Name"),
            text("prefix", "Prefix"),
            input("baseUrl", "Base URL", "url", ""),
            choice("apiType", "OpenAI API", &[("chat", "Chat Completions"), ("responses", "Responses")], "chat"),
            select(
                "type",
                "Provider type",
                &[
                    "openai-compatible",
                    "anthropic-compatible",
                    "custom-embedding",
                ],
                selected,
            ),
        ]
        .concat(),
        "Add provider",
    )
}

pub(in crate::ui) fn provider_filter(c: &Context) -> String {
    if c.path != "/dashboard/providers" {
        return String::new();
    }
    let mut options = String::new();
    for (value, label) in [
        ("all", "All"),
        ("active", "Active"),
        ("inactive", "Inactive"),
        ("none", "No connection"),
    ] {
        let selected = if c.query.get("status").is_some_and(|s| s == value) {
            " selected"
        } else {
            ""
        };
        write!(
            options,
            r#"<option value="{value}"{selected}>{label}</option>"#
        )
        .unwrap();
    }
    let q = esc(c.query.get("q").map(String::as_str).unwrap_or(""));
    format!(
        r#"<form method="get" class="provider-filter"><select class="lg-inset" aria-label="Connection status" name="status">{options}</select><label class="lg-inset"><button aria-label="Search" type="submit"><span class="material-symbols-outlined">search</span></button><input name="q" type="search" aria-label="Search providers" placeholder="Search providers..." value="{q}"></label></form>"#
    )
}

pub(in crate::ui) async fn providers(c: &Context, kind: Option<&str>) -> Result<String> {
    let accounts = c.get("/api/providers").await?;
    let search = c
        .query
        .get("q")
        .map(|v| v.trim().to_lowercase())
        .unwrap_or_default();
    let status = c.query.get("status").map(String::as_str).unwrap_or("all");
    let now = jsval::env::now_ms();
    let stats = |key: &str, anonymous: bool| {
        let mut count = 0;
        let mut active = 0;
        let mut ready = false;
        for a in accounts
            .at("connections")
            .items()
            .iter()
            .filter(|v| v.at("provider").eq_str(key))
        {
            count += 1;
            if a.at("isActive") != &Value::Bool(false) {
                active += 1;
                ready |= healthy(a, now);
            }
        }
        let state = if anonymous || active > 0 {
            "active"
        } else if count > 0 {
            "inactive"
        } else {
            "none"
        };
        let subtitle = if anonymous && rorchestrator_exec::may_run_here(key) {
            "Ready".to_string()
        } else if count == 0 {
            "No connections".to_string()
        } else if active == 0 {
            "Inactive".to_string()
        } else {
            format!("{active} connected")
        };
        (state, subtitle, ready || (anonymous && (count == 0 || active > 0)))
    };
    let mut cards = String::from("<div class=\"provider-grid\">");
    let mut own = String::new();
    if kind.is_none() {
        own += r#"<div class="provider-title"><h2>Custom Providers</h2><div><a class="action" href="/dashboard/providers/new?type=anthropic-compatible">＋ Add Anthropic Compatible</a> <a class="action lg-inset" href="/dashboard/providers/new?type=openai-compatible">＋ Add OpenAI Compatible</a></div></div>"#;
        let mut custom = Vec::new();
        for n in c.get("/api/provider-nodes").await?.at("nodes").items() {
            if n.at("type").eq_str("custom-embedding") { continue; }
            let key = n.at("id").text();
            let name = n.at("name").text();
            let (state, _, ready) = stats(key, false);
            if !id(key)
                || !name.to_lowercase().contains(&search)
                || (status != "all" && state != status)
            {
                continue;
            }
            custom.push((!ready, name.to_lowercase(), tile(
                key,
                name,
                n.at("prefix").text(),
                &format!("/dashboard/providers/{key}"),
            )));
        }
        if custom.is_empty() {
            own += r#"<p class="empty-custom"><span class="material-symbols-outlined">extension</span> No custom providers</p>"#;
        } else {
            custom.sort();
            let tiles: String = custom.into_iter().map(|(_, _, tile)| tile).collect();
            write!(own, r#"<div class="tiles">{tiles}</div>"#).unwrap();
        }
    } else {
        cards += &format!(
            r#"<form class="fields" method="get">{}<button>Search</button></form>"#,
            input("q", "Search", "search", &search)
        );
    }
    for (group, label, categories) in [
        ("oauth", "Sign in with your account", &["oauth"][..]),
        ("free", "Free to start", &["free", "freeTier"]),
        ("apikey", "With a key from the service", &["apikey", "webCookie"]),
    ] {
        let mut entries = Vec::new();
        for p in ai_providers()
            .filter(|p| categories.contains(&p.at("category").text()) && !p.at("hidden").truthy())
        {
            let key = p.at("id").text();
            if !id(key) {
                continue;
            }
            let media = rorchestrator_providers::data::provider_media(key);
            let supports = |k: &str| p.at("serviceKinds").items().iter().any(|v| v.eq_str(k));
            if let Some(k) = kind {
                let configured = match k {
                    "webSearch" => media.at("searchConfig").truthy() || media.at("searchViaChat").truthy(),
                    "webFetch" => media.at("fetchConfig").truthy(),
                    _ => media.at(&format!("{k}Config")).truthy(),
                };
                if !configured
                    && !media.at(k).truthy()
                    && !supports(k)
                {
                    continue;
                }
            } else if matches!(p.at("category").text(), "freeTier" | "apikey" | "webCookie")
                && p.at("serviceKinds").is_array()
                && !supports("llm")
                // Providers of speech, images or search have no entry of their own: a search finds them.
                && search.is_empty()
            {
                continue;
            }
            let name = display_name(key).unwrap_or(key);
            let (state, subtitle, ready) = stats(key, p.at("noAuth").truthy());
            if (status != "all" && status != state)
                || !format!("{key} {name}").to_lowercase().contains(&search)
            {
                continue;
            }
            entries.push((
                !ready,
                p.at("priority").as_i64().unwrap_or(999),
                name.to_lowercase(),
                key,
                name,
                subtitle,
                p.at("category").eq_str("apikey"),
            ));
        }
        if entries.is_empty() {
            continue;
        }
        entries.sort();
        let mut grid = String::new();
        let mut keys = 0;
        let limit =
            kind.is_none() && search.is_empty() && status == "all" && !c.query.contains_key("all");
        for (_, _, _, key, name, subtitle, apikey) in entries {
            if apikey {
                keys += 1;
                if limit && keys > 20 {
                    continue;
                }
            }
            let path = kind
                .map(|k| format!("/dashboard/media-providers/{k}/{key}"))
                .unwrap_or_else(|| format!("/dashboard/providers/{key}"));
            grid += &tile(key, name, &subtitle, &path);
        }
        let test = if kind.is_none() {
            form("test-batch", group, "", "Test All")
        } else {
            String::new()
        };
        write!(cards,r#"<div class="provider-title"><h2>{label}</h2>{test}</div><div class="tiles">{grid}</div>"#).unwrap();
        if limit && keys > 20 {
            write!(
                cards,
                r#"<a class="empty-custom" href="?all=1">⌄ Show all {keys} providers</a>"#
            )
            .unwrap();
        }
    }
    if kind.is_none() {
        // These are omitted by the model catalog, but upstream has sign-in pages.
        let mut more = String::new();
        for (key, name) in [
            ("gitlab", "GitLab"),
            ("iflow", "iFlow"),
        ] {
            let (state, subtitle, _) = stats(key, false);
            if (status == "all" || state == status) && name.to_lowercase().contains(&search) {
                more += &tile(key, name, &subtitle, &format!("/dashboard/providers/{key}"));
            }
        }
        if !more.is_empty() {
            let tiles = format!(r#"<div class="tiles">{more}</div>"#);
            if search.is_empty() {
                cards += &expandable("More sign-ins", &tiles);
            } else {
                cards += &tiles;
            }
        }
    }
    cards += &own;
    cards += "</div>";
    Ok(cards)
}

/// Page specific form actions. `None` hands the action to `ui::actions`.
pub(in crate::ui) async fn submit(_c: &Context, _action: &str, _fields: &Form) -> Result<Option<Response>> {
    Ok(None)
}
