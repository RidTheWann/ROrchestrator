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
        input("expiresAt","Expires (ISO 8601)","text",k.at("expiresAt").text()),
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

pub(in crate::ui) async fn endpoint(c: &Context) -> Result<String> {
    let settings = c.get("/api/settings").await?;
    let mut links = format!(
        r#"<div class="endpoint"><label for="endpoint">Local</label><input class="lg-inset" readonly id="endpoint" value="{}/v1">{}</div>"#,
        esc(&c.origin()),
        copy(&format!("{}/v1", c.origin()), "Copy address")
    );
    for (label, key, prefix) in [
        ("Tunnel", "tunnelEnabled", ""),
        ("Tailscale", "tailscaleEnabled", "tailscale-"),
    ] {
        let enabled = settings.at(key).truthy();
        let cmd = if enabled { "disable" } else { "enable" };
        let target = format!("{prefix}{cmd}");
        let url = if enabled {
            esc(settings
                .at(if prefix.is_empty() {
                    "tunnelUrl"
                } else {
                    "tailscaleUrl"
                })
                .text())
        } else {
            String::new()
        };
        let _ = write!(
            links,
            r#"<div class="endpoint {prefix}"><label>{label}</label><div>{}</div><code>{url}</code></div>"#,
            form(
                "tunnel",
                &target,
                "",
                if enabled { "Disable" } else { "Enable" }
            )
        );
    }
    if !settings.at("hasPassword").truthy()
        && auth::env("INITIAL_PASSWORD").is_none_or(|p| p.is_empty() || p == "123456")
    {
        links.push_str(r#"<p class="tunnel-warning">Change the default dashboard password before activating the tunnel. <a href="/dashboard/profile">Open settings</a></p>"#);
    }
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
                input("expiresAt", "Expires", "datetime-local", ""),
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
            r#"<div class="line key-row"><div><strong>{}</strong><p><code>{}</code></p><small class="muted">Created {created}　{scope}</small></div>{}{}{}</div>"#,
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

/// Page specific form actions. `None` hands the action to `ui::actions`.
pub(in crate::ui) async fn submit(_c: &Context, _action: &str, _fields: &Form) -> Result<Option<Response>> {
    Ok(None)
}
