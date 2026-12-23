//! Settings (`dashboard/profile/page.js`).
use super::kit::{Field, button, card, dialog, dialog_buttons, post, submit as send, switch, symbol};
use super::*;

impl Context {
    pub(in crate::ui) fn flat(&self) -> bool {
        auth::cookie(&self.headers, "dashboard_style").as_deref() == Some("flat")
    }
}

fn part(icon: &str, color: &str, title: &str, body: &str) -> String {
    card(&format!(
        r#"<div class="flex items-center gap-3 mb-4"><div class="size-10 rounded-lg {color} flex items-center justify-center shrink-0">{}</div><h3 class="text-base sm:text-lg font-semibold">{}</h3></div>{body}"#,
        symbol(icon, "text-[20px]"),
        lit(title)
    ))
}

fn row(title: &str, text: &str, control: &str) -> String {
    format!(
        r#"<div class="flex items-start sm:items-center justify-between gap-4"><div class="flex-1 min-w-0"><p class="font-medium text-sm sm:text-base">{}</p><p class="text-xs sm:text-sm text-text-muted">{}</p></div>{control}</div>"#,
        lit(title),
        lit(text)
    )
}
const LINE: &str = r#"<div class="border-t border-border/50" style="margin:1rem 0"></div>"#;

/// A setting that is on or off.
fn setting(name: &str, title: &str, text: &str, on: bool) -> String {
    let fields = hidden("action", "settings") + &hidden("name", name) + &hidden("value", if on { "false" } else { "true" });
    row(title, text, &switch(title, on, false, &fields))
}

/// A strategy: `round-robin` or the other one, and how often before the next.
fn strategy(s: &Value, key: &str, other: &str, limit: &str, title: &str, text: &str, limit_title: &str, limit_text: &str, max: u64) -> String {
    let on = s.at(key).eq_str("round-robin");
    let fields = hidden("action", "routing") + &hidden("name", key) + &hidden("value", if on { other } else { "round-robin" });
    let mut html = row(title, text, &switch(title, on, false, &fields));
    if on {
        let value = number(s.at(limit), if limit == "stickyRoundRobinLimit" { 3 } else { 1 });
        let field = format!(
            r#"<form method="post">{}<input class="lg-inset w-20 text-center py-2 px-3 text-sm rounded-[14px]" type="number" min="1" max="{max}" name="value" value="{value}" aria-label="{}" data-autosubmit></form>"#,
            hidden("action", "routing") + &hidden("name", limit),
            lit(limit_title)
        );
        html += LINE;
        html += &row(limit_title, limit_text, &field);
    }
    html
}

pub(in crate::ui) async fn profile(c: &Context) -> Result<String> {
    let s = c.get("/api/settings").await?;
    let theme = c.theme();
    let themes: String = [("light", "light_mode", "Light"), ("dark", "dark_mode", "Dark"), ("system", "contrast", "System")]
        .iter()
        .map(|(id, icon, label)| {
            let (class, now) = if *id == theme { ("bg-[#e56a4a] text-white shadow-sm", r#" aria-current="true""#) } else { ("text-text-muted hover:text-text-main", "") };
            format!(
                r#"<a href="?theme={id}"{now} class="flex items-center justify-center gap-1.5 px-3 py-1.5 rounded-full font-medium transition-all flex-1 sm:flex-initial {class}">{}<span class="text-xs sm:text-sm">{}</span></a>"#,
                symbol(icon, "text-[18px]"),
                lit(label)
            )
        })
        .collect();
    let password_field = Field { name: "password", label: "Current Password", kind: "password", placeholder: "Current password", attrs: "required", ..Default::default() }.html();
    let place = rorchestrator_db::data_dir::data_dir().join("db").join("data.sqlite");
    let local = card(&format!(
        r#"<div class="flex flex-col sm:flex-row sm:items-center sm:justify-between gap-4 mb-4"><div class="flex items-center gap-4"><div class="size-12 rounded-lg bg-green-500/10 text-green-500 flex items-center justify-center shrink-0">{}</div><div><h2 class="text-lg sm:text-xl font-semibold">Local Mode</h2><p class="text-sm text-text-muted">Running on your machine</p></div></div><nav aria-label="Theme" class="inline-flex p-1 rounded-full lg-inset w-full sm:w-auto">{themes}</nav></div>
<div class="flex flex-col gap-3 pt-4 border-t border-border"><div class="p-3 rounded-lg bg-bg border border-border"><p class="font-medium text-sm sm:text-base">Database Location</p><p class="text-xs sm:text-sm text-text-muted font-mono break-all">{}</p></div><div class="flex flex-col sm:flex-row gap-2">{}{}</div></div>"#,
        symbol("computer", "text-2xl"),
        esc(&place.display().to_string()),
        dialog("secondary", "md", "download", "Download Backup", "Confirm Password", &post("export", "", "flex flex-col gap-3",
            &(r#"<p class="text-text-muted text-sm">Enter your current password to export the database.</p>"#.to_owned() + &password_field + &dialog_buttons("download", "Download Backup")))
            .replacen("<form ", "<form data-native ", 1)),
        dialog("outline", "md", "upload", "Import Backup", "Import Backup", &post("import", "", "flex flex-col gap-3",
            &(hidden("confirmed", "yes") + r#"<p class="text-text-muted text-sm">This replaces every setting, account and key on this machine.</p><label class="flex flex-col gap-1.5 text-sm font-medium"><span>Backup file</span><input type="file" accept="application/json,.json" data-into="backup"></label><textarea name="backup" hidden></textarea>"#
                + &password_field + &dialog_buttons("upload", "Import Backup"))))
    ));

    let language = format!(
        r#"<button type="button" popovertarget="language" aria-haspopup="dialog" class="flex items-center justify-between w-full p-3 rounded-lg bg-bg border border-border hover:border-brand-500/50 transition-colors"><span class="text-sm text-text-muted">Display language</span><span class="text-sm font-medium">{}</span>{}</button>"#,
        super::super::locale::NAMES.iter().find(|n| n.0 == c.language()).map_or("English", |n| n.1),
        symbol("expand_more", "text-text-muted")
    );

    let login = s.at("requireLogin").truthy();
    let mut security = setting("requireLogin", "Require login", "When ON, dashboard requires password. When OFF, access without login.", login);
    if login {
        let has = s.at("hasPassword").truthy();
        let field = |name, label, placeholder| Field { name, label, kind: "password", placeholder, attrs: "required", ..Default::default() }.html();
        let current = if has { field("current", "Current Password", "Enter current password") } else { String::new() };
        let label = if has { "Update Password" } else { "Set Password" };
        security += &format!(
            r#"{LINE}{}"#,
            post("password", "", "flex flex-col gap-4", &format!(
                r#"{current}<div class="grid grid-cols-1 sm:grid-cols-2 gap-4">{}{}</div><div class="pt-2">{}</div>"#,
                field("password", "New Password", "Enter new password"),
                field("confirm", "Confirm New Password", "Confirm new password"),
                send("primary", "md", "", label, "")
            ))
        );
    }

    let routing = strategy(&s, "fallbackStrategy", "fill-first", "stickyRoundRobinLimit", "Round Robin", "Cycle through accounts to distribute load", "Sticky Limit", "Calls per account before switching", 10)
        + LINE
        + &strategy(&s, "comboStrategy", "fallback", "comboStickyRoundRobinLimit", "Combo Round Robin", "Cycle through providers in combos instead of always starting with first", "Combo Sticky Limit", "Calls per combo model before switching", 100)
        + LINE
        + &format!(
            r#"<p class="text-xs text-text-muted italic">{} {}</p>"#,
            if s.at("fallbackStrategy").eq_str("round-robin") { "Currently distributing requests across all available accounts." } else { "Currently using accounts in priority order (Fill First)." },
            if s.at("comboStrategy").eq_str("round-robin") { "Combos rotate between their models." } else { "Combos always start with their first model." }
        );

    let proxied = s.at("outboundProxyEnabled").truthy();
    let mut network = setting("outboundProxyEnabled", "Outbound Proxy", "Enable proxy for OAuth + provider outbound requests.", proxied);
    if proxied {
        network += LINE;
        network += &post("outbound", "", "flex flex-col gap-4", &format!(
            r#"{}{}<div class="flex flex-col sm:flex-row gap-2">{}{}</div>"#,
            Field { name: "outboundProxyUrl", label: "Proxy URL", value: s.at("outboundProxyUrl").text(), placeholder: "http://127.0.0.1:7897", hint: "Leave empty to inherit existing env proxy (if any).", ..Default::default() }.html(),
            Field { name: "outboundNoProxy", label: "No Proxy", value: s.at("outboundNoProxy").text(), placeholder: "localhost,127.0.0.1", hint: "Comma-separated hostnames/domains to bypass the proxy.", ..Default::default() }.html(),
            send("secondary", "md", "", "Test proxy URL", r#"name="action" value="outbound-test""#),
            send("primary", "md", "", "Apply", "")
        ));
    }

    let appearance = format!(
        r#"<form method="post" data-native>{}{}</form>"#,
        hidden("action", "appearance"),
        row("Dashboard style", "Glass is the default frosted look. Flat is lighter on the computer.", &format!(
            r#"<select class="lg-inset rounded-[14px] py-2 px-3 text-sm" name="style" aria-label="Dashboard style" data-autosubmit><option value="glass">Glass</option><option value="flat"{}>Flat</option></select>"#,
            if c.flat() { " selected" } else { "" }
        ))
    );
    let end = format!(
        r#"<div class="flex flex-col sm:flex-row gap-2">{}{}</div><div class="text-center text-xs sm:text-sm text-text-muted py-4"><p>ROrchestrator v{}</p><p class="mt-1">Local Mode - All data stored on your machine</p></div>"#,
        button("outline", "md", "power_settings_new", "Shutdown", r#"popovertarget="shutdown" style="flex:1""#),
        button("outline", "md", "logout", "Logout", r#"popovertarget="logout" style="flex:1""#),
        env!("CARGO_PKG_VERSION")
    );
    let parts = [
        local,
        part("language", "bg-blue-500/10 text-blue-500", "Language", &language),
        part("shield", "bg-brand-500/10 text-primary", "Security", &security),
        sso(c, &s),
        part("route", "bg-blue-500/10 text-blue-500", "Routing Strategy", &routing),
        part("wifi", "bg-purple-500/10 text-purple-500", "Network", &network),
        part("monitoring", "bg-orange-500/10 text-orange-500", "Observability",
            &setting("enableObservability", "Enable Observability", "Record request details for inspection in the logs view", s.at("enableObservability").truthy())),
        part("brush", "bg-indigo-500/10 text-indigo-500", "Appearance", &appearance),
        part("info", "bg-green-500/10 text-green-500", "About", ABOUT),
        end,
    ];
    Ok(format!(r#"<div class="ref max-w-2xl mx-auto w-full flex flex-col gap-6">{}</div>"#, parts.concat()))
}

fn sso(c: &Context, s: &Value) -> String {
    let mode = s.at("authMode").text();
    let saml = !s.at("ssoType").eq_str("oidc");
    let state = match (mode, if saml { "SAML 2.0" } else { "OIDC" }) {
        ("sso" | "oidc" | "saml", kind) => format!("{kind} SSO active"),
        ("both", kind) => format!("Password + {kind} active"),
        _ => "Optional SSO via Okta, Entra ID, Keycloak, or OIDC".into(),
    };
    let choice = |name: &str, value: &str, title: &str, text: &str, on: bool| {
        format!(
            r#"<label class="sso-choice text-left rounded-lg border border-border bg-bg p-3 cursor-pointer"><input type="radio" name="{name}" value="{value}"{}><span class="font-medium text-sm sm:text-base">{title}</span><span class="block text-xs sm:text-sm text-text-muted mt-1">{text}</span></label>"#,
            if on { " checked" } else { "" }
        )
    };
    let kinds = choice("ssoType", "saml", "SAML 2.0", "Okta, Entra ID, AWS IAM Identity Center", saml)
        + &choice("ssoType", "oidc", "OIDC", "Keycloak, Authentik, Auth0, Google", !saml);
    let modes = choice("authMode", "password", "Password only", "Keep legacy password login.", !matches!(mode, "sso" | "oidc" | "saml" | "both"))
        + &choice("authMode", "sso", "SSO only", "Require SSO for dashboard access.", matches!(mode, "sso" | "oidc" | "saml"))
        + &choice("authMode", "both", "Both", "Allow password or SSO login.", mode == "both");
    let origin = c.origin();
    let shown = |label: &str, value: String| {
        format!(
            r#"<div class="flex items-center gap-2 text-xs"><span class="font-medium shrink-0">{label}</span><code class="flex-1 min-w-0 break-all">{}</code>{}</div>"#,
            esc(&value),
            copy(&value, "Copy")
        )
    };
    let field = |name, label, placeholder, hint| Field { name, label, value: s.at(name).text(), placeholder, hint, ..Default::default() }.html();
    let issuer = s.at("samlIssuer").non_empty().unwrap_or("urn:rorchestrator:sp");
    let saml_fields = [
        format!(
            r#"<div class="rounded-lg border border-border p-3 flex flex-col gap-2"><p class="font-medium text-sm">Values for your identity provider</p>{}{}<a class="text-xs text-primary underline" href="/api/auth/saml/metadata" download="saml-metadata.xml">Download SP XML Metadata</a></div>"#,
            shown("ACS Callback URL", format!("{origin}/api/auth/saml/acs")),
            shown("Audience URI", issuer.into())
        ),
        r#"<label class="flex flex-col gap-1.5 text-sm font-medium"><span>IdP Metadata XML</span><input type="file" accept=".xml,text/xml,application/xml" data-saml-metadata><span class="text-xs text-text-muted font-normal">Fills in the sign-on address and the certificate below.</span></label>"#.into(),
        field("samlEntryPoint", "Single Sign-On Service URL", "https://idp.example.com/sso/saml", ""),
        field("samlIssuer", "SP Entity ID / Audience", "urn:rorchestrator:sp", ""),
        Field { name: "samlCert", label: "IdP X.509 Certificate", kind: "textarea", value: s.at("samlCert").text(), placeholder: "-----BEGIN CERTIFICATE-----", hint: "Paste raw Base64 certificate or PEM block.", attrs: r#"rows="4" spellcheck="false""#, ..Default::default() }.html(),
        field("samlLoginLabel", "Login Button Label", "Sign in with SAML SSO", ""),
        format!(r#"<div class="grid grid-cols-1 sm:grid-cols-2 gap-4">{}{}</div>"#, field("samlAttributeEmail", "Email Claim Attribute", "email", ""), field("samlAttributeName", "Display Name Claim", "name", "")),
    ];
    let secret = if s.at("oidcConfigured").truthy() { "Leave blank to keep existing secret" } else { "" };
    let oidc_fields = [
        shown("Redirect URI", format!("{origin}/api/auth/oidc/callback")),
        field("oidcIssuerUrl", "Issuer URL", "https://idp.example.com", ""),
        field("oidcClientId", "Client ID", "rorchestrator", ""),
        Field { name: "oidcClientSecret", label: "Client Secret", kind: "password", placeholder: secret, hint: "This value is write-only after saving.", ..Default::default() }.html(),
        field("oidcScopes", "Scopes", "openid profile email", ""),
        field("oidcLoginLabel", "Login Button Label", "Sign in with OIDC", ""),
    ];
    let body = post("sso", "", "sso flex flex-col gap-4 mt-4", &format!(
        r#"<p class="text-xs sm:text-sm text-text-muted">Configure enterprise Single Sign-On (SSO) for dashboard access using SAML 2.0 or OIDC.</p>
<fieldset class="flex flex-col gap-2"><legend class="font-medium text-sm mb-2">SSO Protocol</legend><div class="grid grid-cols-1 sm:grid-cols-2 gap-2">{kinds}</div></fieldset>
<fieldset class="flex flex-col gap-2"><legend class="font-medium text-sm mb-2">Auth Mode</legend><div class="grid grid-cols-1 sm:grid-cols-3 gap-2">{modes}</div></fieldset>
<div data-kind="saml" class="flex flex-col gap-4">{}</div><div data-kind="oidc" class="flex flex-col gap-4">{}</div><p role="status" class="text-sm"></p><div class="flex flex-col sm:flex-row gap-2">{}{}</div>"#,
        saml_fields.concat(),
        oidc_fields.concat(),
        button("secondary", "md", "", "Test connection", "data-sso-test"),
        send("primary", "md", "", "Save SSO settings", "")
    ));
    card(&format!(
        r#"<details class="fold" id="sso"><summary class="w-full flex items-center gap-3 text-left"><span class="size-10 rounded-lg bg-indigo-500/10 text-indigo-500 shrink-0 flex items-center justify-center">{}</span><span class="flex-1 min-w-0"><span class="block text-base sm:text-lg font-semibold">Single Sign-On (SSO)</span><span class="block text-xs text-text-muted">{}</span></span>{}</summary>{body}</details>"#,
        symbol("lock_open", "text-[20px]"),
        lit(&state),
        symbol("expand_more", "text-text-muted shrink-0")
    ))
}

/// The origin and its license: keep both (see `LICENSE`).
const ABOUT: &str = r#"<p class="text-sm">ROrchestrator is a fork of <a class="underline" href="https://github.com/decolua/9router" target="_blank" rel="noopener noreferrer">9Router</a> by decolua and contributors, used under the MIT license.</p><p class="mt-2 text-sm"><a class="text-primary underline" href="/ui/license.txt" target="_blank">View license</a></p>"#;

fn number(value: &Value, default: u64) -> String {
    value.as_u64().unwrap_or(default).to_string()
}

/// Page specific form actions. `None` hands the action to `ui::actions`.
pub(in crate::ui) async fn submit(c: &Context, action: &str, fields: &Form) -> Result<Option<Response>> {
    let f = |key: &str| fields.get(key).map(|v| v.trim()).unwrap_or_default();
    let change = match action {
        "routing" => match f("name") {
            key @ "fallbackStrategy" if matches!(f("value"), "round-robin" | "fill-first") => json!({key: f("value")}),
            key @ "comboStrategy" if matches!(f("value"), "round-robin" | "fallback") => json!({key: f("value")}),
            key @ ("stickyRoundRobinLimit" | "comboStickyRoundRobinLimit") => {
                let limit = f("value").parse::<u64>().ok().filter(|n| (1..=100).contains(n));
                json!({key: limit.ok_or("Enter a number from 1 to 100")?})
            }
            _ => return Err("Invalid setting".into()),
        },
        "sso" => {
            let mut change = json!({});
            for key in [
                "authMode", "ssoType", "oidcIssuerUrl", "oidcClientId", "oidcScopes", "oidcLoginLabel", "samlEntryPoint", "samlIssuer",
                "samlCert", "samlLoginLabel", "samlAttributeEmail", "samlAttributeName",
            ] {
                // Only what the chosen kind shows is sent; an empty field is a change as well.
                if let Some(value) = fields.get(key) {
                    change[key] = value.trim().into();
                }
            }
            if !f("oidcClientSecret").is_empty() {
                change["oidcClientSecret"] = f("oidcClientSecret").into();
            }
            change
        }
        "appearance" if matches!(f("style"), "glass" | "flat") => {
            let mut res = Redirect::to(&c.path).into_response();
            auth::set_cookie(&mut res, "dashboard_style", f("style"), 31_536_000,
                jsval::env::now_ms(), auth::wants_secure_cookie(&c.headers));
            return Ok(Some(res));
        }
        "outbound" => json!({"outboundProxyUrl": f("outboundProxyUrl"), "outboundNoProxy": f("outboundNoProxy")}),
        "outbound-test" => {
            let result = c.json("POST", "/api/settings/proxy-test", json!({"proxyUrl": f("outboundProxyUrl")})).await?;
            let ok = result.at("ok").truthy() || result.at("success").truthy();
            let message = result.at("error").non_empty().unwrap_or(if ok { "The proxy works" } else { "The proxy does not answer" });
            return Ok(Some(c.notice(message, ok)));
        }
        _ => return Ok(None),
    };
    c.json("PATCH", "/api/settings", change).await?;
    Ok(Some(Redirect::to(&c.path).into_response()))
}
