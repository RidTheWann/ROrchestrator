//! MITM: routes the requests of IDEs on this computer to other models.
//! The page first says what a step changes on the computer (`crate::mitm`).
use super::*;
use crate::mitm::TOOLS;

const API: &str = "/api/cli-tools/antigravity-mitm";

fn list(title: &str, items: &Value) -> String {
    let rows: String = items.items().iter().map(|v| format!("<li><code>{}</code></li>", esc(v.text()))).collect();
    if rows.is_empty() { String::new() } else { format!("<p>{}</p><ul class=\"plain\">{rows}</ul>", lit(title)) }
}

/// What the server does to this computer before it can listen.
fn changes(status: &Value) -> String {
    let c = status.at("changes");
    let mut html = format!(
        r#"<p>Starting changes this computer:</p><ul class="plain"><li>{} <code>{}</code></li><li>{} <code>{}</code></li></ul>"#,
        lit("Trusts a certificate made on this computer:"),
        esc(c.at("certificate").text()),
        lit("Adds the hosts of the tools you enable to"),
        esc(c.at("hostsFile").text())
    );
    html += &list("Commands that run as administrator:", c.at("trust"));
    if let Some(command) = c.at("nodeCa").non_empty() {
        let _ = write!(html, "<p>{}</p><p><code>{}</code></p>", lit("So that Node programs trust it:"), esc(command));
    }
    html
}

fn sudo(status: &Value) -> String {
    if status.at("needsSudoPassword").truthy() { password("sudoPassword", "Administrator password") } else { String::new() }
}

pub(in crate::ui) async fn render(c: &Context) -> Result<String> {
    let status = c.get(API).await?;
    let running = status.at("running").truthy();
    let keys = c.get("/api/keys").await?;
    let options: String = keys
        .at("keys")
        .items()
        .iter()
        .filter(|k| k.at("isActive").truthy())
        .map(|k| format!(r#"<option value="{}">{}</option>"#, esc(k.at("id").text()), esc(k.at("name").text())))
        .collect();

    let mut html = String::from(
        r#"<p class="notice">MITM intercepts HTTPS traffic of IDE tools (Antigravity, GitHub Copilot, Kiro) via local CA to redirect requests to your providers. May violate ToS → account ban. Use at your own risk.</p>"#,
    );
    let tag = |label: &str, on: bool| format!(r#"<span class="tag{}">{}</span>"#, if on { " on" } else { "" }, lit(label));
    let mut server = format!(
        "<p>{} {}</p>",
        tag(if running { "Running" } else { "Stopped" }, running),
        tag(if status.at("certTrusted").truthy() { "Certificate trusted" } else { "Certificate not trusted" }, status.at("certTrusted").truthy())
    );
    if !status.at("canElevate").truthy() {
        server += r#"<p class="warn">ROrchestrator needs administrator rights for this. Start it as administrator.</p>"#;
    }
    if status.at("leftovers").truthy() {
        server += r#"<p class="warn">The last run did not end cleanly. Stop MITM to restore the hosts file.</p>"#;
    }
    server += r#"<div class="line">"#;
    if running {
        server += &form("mitm-stop", "", &sudo(&status), "Stop");
        if !status.at("certTrusted").truthy() {
            server += &form("mitm-trust", "", &sudo(&status), "Trust certificate");
        }
    } else {
        let fields = changes(&status)
            + &format!(r#"<label>API Key<select class="lg-inset" name="keyId" required>{options}</select></label>"#)
            + &input("router", "ROrchestrator address", "url", status.at("mitmRouterBaseUrl").text())
            + &sudo(&status);
        server += &expandable("+ Start MITM", &form("mitm-start", "", &fields, "Start"));
    }
    if status.at("certExists").truthy() || status.at("leftovers").truthy() {
        let more = list("Commands that run as administrator:", status.at("changes").at("untrust")) + &sudo(&status);
        server += &confirm("mitm-remove", "", "Stop and remove certificate", &more);
    }
    server += "</div>";
    html += &section("shield", "MITM server", &server);

    let aliases = c.get(&format!("{API}/alias")).await?;
    html += &model_options(&["llm"]).await;
    for tool in &TOOLS {
        let on = status.at("dnsStatus").at(tool.id).truthy();
        let mapped = aliases.at("aliases").at(tool.id);
        let hosts: String = tool.hosts.iter().map(|h| format!("<code>{h}</code> ")).collect();
        let mut card = format!(r#"<div class="line"><div><p>{} {hosts}</p></div>"#, tag(if on { "Enabled" } else { "Disabled" }, on));
        if on {
            card += &form("mitm-disable", tool.id, &sudo(&status), "Disable");
            let mut fields = String::from("<p>Requests for a model without a choice go to the original service.</p>");
            for (alias, label) in tool.models() {
                fields += &model_input(&format!("model:{alias}"), label, mapped.at(alias).text());
            }
            card += &modal("Models", "action", tool.name, &form("mitm-models", tool.id, &fields, "Save"));
        } else if running {
            card += &form("mitm-enable", tool.id, &sudo(&status), "Enable");
        } else {
            card += r#"<p class="muted">Start MITM first.</p>"#;
        }
        html += &section("extension", tool.name, &(card + "</div>"));
    }
    Ok(html)
}

/// Page specific form actions. `None` hands the action to `ui::actions`.
pub(in crate::ui) async fn submit(c: &Context, action: &str, fields: &Form) -> Result<Option<Response>> {
    let f = |key: &str| fields.get(key).map(String::as_str).unwrap_or_default();
    let tool = f("id");
    let mut body = json!({});
    if !f("sudoPassword").is_empty() {
        body.set("sudoPassword", f("sudoPassword"));
    }
    let (method, path) = match action {
        "mitm-start" => {
            let all = c.get("/api/keys").await?;
            let key = all.at("keys").items().iter().find(|k| k.at("isActive").truthy() && k.at("id").eq_str(f("keyId")));
            body.set("apiKey", key.ok_or("Select an active API key")?.at("key").text());
            body.set("mitmRouterBaseUrl", f("router").trim());
            ("POST", API.to_owned())
        }
        "mitm-stop" => ("DELETE", API.to_owned()),
        "mitm-remove" if f("confirmed") == "yes" => {
            body.set("removeCert", true);
            ("DELETE", API.to_owned())
        }
        "mitm-enable" | "mitm-disable" | "mitm-trust" => {
            let step = action.trim_start_matches("mitm-");
            body.set("action", if step == "trust" { "trust-cert" } else { step });
            body.set("tool", tool);
            ("PATCH", API.to_owned())
        }
        "mitm-models" => {
            let mut mappings = json!({});
            for (name, model) in fields {
                if let Some(alias) = name.strip_prefix("model:") {
                    mappings.set(alias, model.trim());
                }
            }
            body = json!({"tool": tool, "mappings": mappings});
            ("PUT", format!("{API}/alias"))
        }
        _ => return Ok(None),
    };
    c.json(method, &path, body).await?;
    Ok(Some(Redirect::to(&c.path).into_response()))
}
