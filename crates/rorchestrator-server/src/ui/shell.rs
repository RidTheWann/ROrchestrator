//! What surrounds a page: navigation, header, dialogs and the sign-in page
//! (`Sidebar.js`, `Header.js`, `HeaderMenu.js`, `LanguageSwitcher.js`, `login/page.js`).
use super::*;
use pages::kit;
use std::fmt::Write;

const RELEASES: &str = "https://github.com/RidTheWann/ROrchestrator/releases";
const DOCS: &str = "https://github.com/RidTheWann/ROrchestrator#readme";

/// The sidebar: what a request passes through, what came of it, and the tools around it.
const GROUPS: [(&str, &[(&str, &str, &str)]); 2] = [
    ("", &[
        ("/dashboard/agent", "Agent Chat", "auto_awesome"),
        ("/dashboard/endpoint", "Endpoint & Key", "api"),
        ("/dashboard/providers", "Providers", "dns"),
        ("/dashboard/combos", "Combo & Vision Adapter", "layers"),
        ("/dashboard/usage", "Usage", "bar_chart"),
        ("/dashboard/quota", "Quota Tracker", "data_usage"),
        ("/dashboard/token-saver", "Token Saver", "savings"),
        ("/dashboard/cli-tools", "CLI Tools", "terminal"),
    ]),
    ("System", &[
        ("/dashboard/proxy-pools", "Proxy Pools", "lan"),
        ("/dashboard/skills", "Skills", "extension"),
        ("/dashboard/console-log", "Console Log", "terminal"),
        ("/dashboard/translator", "Translator", "translate"),
    ]),
];
const MEDIA_ROOT: &str = "/dashboard/media-providers";

/// Puts values in place of `@@NAME@@`. The same text inside a value stays as it is.
fn fill(template: &str, values: &[(&str, &str)]) -> String {
    let part = |(n, text)| match values.iter().find(|(name, _)| n % 2 == 1 && *name == text) {
        Some((_, value)) => *value,
        None => text,
    };
    template.split("@@").enumerate().map(part).collect()
}

/// The page itself or one below it.
fn under(path: &str, href: &str) -> bool {
    path.strip_prefix(href).is_some_and(|rest| rest.is_empty() || rest.starts_with('/'))
}

fn link(path: &str, href: &str, label: &str, icon: &str) -> String {
    let active = under(path, href) || (path == "/dashboard" && href == "/dashboard/endpoint");
    let (class, fill, current) = if active {
        ("lg-nav-active text-text-main", "fill-1", r#" aria-current="page""#)
    } else {
        ("text-text-muted hover:text-text-main", "group-hover:text-primary transition-colors", "")
    };
    let target = if href.starts_with("https:") { r#" target="_blank" rel="noopener noreferrer""# } else { "" };
    format!(
        r#"<a class="lg-nav-item flex items-center gap-2.5 px-3 py-1 rounded-full transition-all group {class}" href="{href}" title="{0}"{current}{target}>{1}<span class="nav-label text-[13px] font-medium">{0}</span></a>"#,
        lit(label),
        kit::symbol(icon, fill)
    )
}

/// The entries, and those that stay at the bottom of the sidebar.
fn navigation(path: &str) -> (String, String) {
    let translator = std::env::var("ENABLE_TRANSLATOR").is_ok_and(|v| v == "true") || path == "/dashboard/translator";
    let mut html = String::new();
    for (group, entries) in GROUPS {
        html += r#"<div class="nav-group">"#;
        if !group.is_empty() {
            let _ = write!(html, r#"<p class="nav-label">{group}</p>"#);
            html += &media_navigation(path);
        }
        for (href, label, icon) in entries.iter().filter(|(href, ..)| translator || *href != "/dashboard/translator") {
            html += &link(path, href, label, icon);
        }
        html += "</div>";
    }
    let foot = link(path, DOCS, "Documentation", "menu_book") + &link(path, "/dashboard/profile", "Settings", "settings");
    (html, foot)
}

fn media_navigation(path: &str) -> String {
    let open = if under(path, MEDIA_ROOT) { " open" } else { "" };
    let mut html = format!(
        r#"<details class="media-nav"{open}><summary class="lg-nav-item flex items-center gap-2.5 px-3 py-1 rounded-full text-text-muted" title="Media Providers">{}<span class="nav-label">Media Providers</span>{}</summary><div id="media-providers-subnav">"#,
        kit::symbol("perm_media", ""), kit::symbol("expand_more", "nav-label")
    );
    for (kind, name, icon, _) in pages::MEDIA {
        if matches!(kind, "imageToText" | "music" | "webFetch") {
            continue;
        }
        if kind == "webSearch" {
            let active = if under(path, "/dashboard/media-providers/webSearch") || under(path, "/dashboard/media-providers/webFetch") {
                "/dashboard/media-providers/web"
            } else { path };
            html += &link(active, "/dashboard/media-providers/web", "Web Fetch & Search", icon);
        } else {
            html += &link(path, &format!("{MEDIA_ROOT}/{kind}"), name, icon);
        }
    }
    html + "</div></details>"
}

/// The title of the header, with the way back on pages of one provider.
fn heading(path: &str, title: &str, icon: &str, description: &str) -> String {
    let parts: Vec<_> = path.trim_start_matches("/dashboard").trim_start_matches('/').split('/').collect();
    let (provider, crumbs) = match parts[..] {
        ["providers", key] if key != "new" => (key, vec![("Providers", "/dashboard/providers".to_owned())]),
        ["media-providers", kind, key] if kind != "combo" => {
            let label = pages::MEDIA.iter().find(|m| m.0 == kind).map_or("Media Providers", |m| m.1);
            let href = format!("{MEDIA_ROOT}/{kind}");
            (key, vec![("Media Providers", href.clone()), (label, href)])
        }
        _ => {
            let description = if description.is_empty() {
                String::new()
            } else {
                format!(r#"<p class="page-description text-sm text-text-muted truncate">{}</p>"#, lit(description))
            };
            return format!(
                r#"<div class="flex items-center gap-2 min-w-0">{}<h1 class="text-base lg:text-2xl font-semibold tracking-tight truncate">{}</h1></div>{description}"#,
                kit::symbol(icon, "text-primary text-xl lg:text-2xl"),
                lit(title)
            );
        }
    };
    let mut html = String::from(r#"<nav aria-label="Breadcrumb" class="flex items-center gap-1.5 sm:gap-2 min-w-0">"#);
    for (label, href) in crumbs {
        let _ = write!(
            html,
            r#"<a class="crumb text-text-muted hover:text-primary transition-colors truncate" href="{href}">{label}</a>{}"#,
            kit::symbol("chevron_right", "crumb text-text-muted text-base")
        );
    }
    // The name of a provider is data.
    write!(
        html,
        r#"{}<h1 class="text-base lg:text-2xl font-semibold text-text-main tracking-tight truncate">{}</h1></nav>"#,
        kit::logo(provider, 28),
        esc(title)
    )
    .unwrap();
    html
}

/// A dialog that a button with `popovertarget` opens, with or without scripts.
fn dialog(id: &str, title: &str, class: &str, attrs: &str, body: &str) -> String {
    format!(
        r#"<div id="{id}" popover role="dialog" aria-label="{title}" class="shell-dialog {class}" {attrs}><header><h2 class="text-lg font-semibold text-text-main">{title}</h2><button type="button" class="flex size-8 shrink-0 items-center justify-center rounded-full text-text-muted hover:text-text-main hover:bg-black/[0.04] dark:hover:bg-white/8" popovertarget="{id}" popovertargetaction="hide" aria-label="Close">{}</button></header>{body}</div>"#,
        kit::symbol("close", "text-[18px]")
    )
}

fn confirm_dialog(id: &str, title: &str, message: &str, action: &str, confirm: &str) -> String {
    let cancel = kit::button("ghost", "md", "", "Cancel", &format!(r#"popovertarget="{id}" popovertargetaction="hide""#));
    let buttons = cancel + r#"<input type="hidden" name="confirmed" value="yes">"# + &kit::submit("danger", "md", "", confirm, "");
    let body = format!(r#"<p class="text-text-muted">{message}</p>"#)
        + &kit::post(action, "", "flex items-center justify-end gap-3 mt-6", &buttons);
    dialog(id, title, "small", "", &body)
}

/// The change log, with that of 9Router below our own.
pub(super) fn changelog() -> &'static [u8] {
    include_bytes!("../../../../CHANGELOG.md")
}

impl Context {
    pub(super) fn theme(&self) -> &'static str {
        match auth::cookie(&self.headers, "dashboard_theme").as_deref() {
            Some("dark") => "dark",
            Some("light") => "light",
            _ => "system",
        }
    }

    fn languages(&self) -> String {
        let current = self.language();
        let mut grid = String::new();
        for (code, name, flag) in locale::NAMES {
            let active = code == current;
            let _ = write!(
                grid,
                r#"<button type="submit" name="locale" value="{code}" lang="{code}" aria-pressed="{active}" class="flex flex-col items-center gap-1 px-2 py-3 rounded-lg text-xs font-medium transition-colors w-full cursor-pointer {}"><span class="text-2xl">{flag}</span><span class="text-center leading-tight">{name}</span></button>"#,
                if active { "bg-primary/15 text-primary ring-2 ring-primary" } else { "text-text-main hover:bg-black/5 dark:hover:bg-white/5" }
            );
        }
        // A new language changes the whole page, so scripts leave this form alone.
        let form = format!(
            r#"<form method="post" data-native class="language-grid"><input type="hidden" name="action" value="locale">{grid}</form>"#
        );
        dialog("language", "Select Language", "wide", "data-i18n-skip", &form)
    }

    pub(super) fn page(&self, title: &str, icon: &str, description: &str, body: String) -> Response {
        let dialogs = self.languages()
            + &dialog("changelog", "Change Log", "wide", "", &format!(
                r#"<div class="changelog-body text-text-main" data-i18n-skip data-changelog="/ui/changelog.md"><a class="text-primary underline" href="{RELEASES}" target="_blank" rel="noopener noreferrer">{RELEASES}</a></div>"#
            ))
            + &confirm_dialog("shutdown", "Close Proxy", "Are you sure you want to close the proxy server?", "shutdown", "Shutdown")
            + &confirm_dialog("logout", "Logout", "Are you sure you want to sign out of the dashboard?", "logout", "Logout");
        let (navigation, foot) = navigation(&self.path);
        let shell = fill(include_str!("../../ui/shell.html"), &[
            ("STYLE", if self.flat() { "flat" } else { "glass" }),
            ("VERSION", env!("CARGO_PKG_VERSION")),
            ("NAV", &navigation),
            ("NAV_FOOT", &foot),
            ("FILTER", &pages::providers::provider_filter(self)),
            ("HEADING", &heading(&self.path, title, icon, description)),
            ("THEME_ICON", if self.dark { "light_mode" } else { "dark_mode" }),
            ("NEXT", if self.dark { "light" } else { "dark" }),
            ("DIALOGS", &dialogs),
            ("BODY", &format!("<div class=\"stack\">{body}</div>")),
        ]);
        document(title, &self.localized(shell), self.theme(), self.language())
    }

    pub(super) fn login(&self, message: &str) -> Response {
        let s = crate::settings().unwrap_or_default();
        let mode = s.at("authMode").non_empty().unwrap_or("password");
        let sso = matches!(mode, "sso" | "saml" | "oidc" | "both");
        let saml = s.at("ssoType").non_empty().unwrap_or(mode) == "saml";
        let ready = sso && if saml { auth::saml_configured(&s) } else { auth::oidc_configured(&s) };
        let kind = if saml { "saml" } else { "oidc" };
        let password = !ready || mode == "both";

        let mut body = String::new();
        if ready {
            let (key, default) =
                if saml { ("samlLoginLabel", "Sign in with SAML SSO") } else { ("oidcLoginLabel", "Sign in with OIDC") };
            let label = s.at(key).non_empty().filter(|l| *l != default).map_or_else(|| lit(default), esc);
            let _ = write!(body, r#"<a class="sso{}" href="/api/auth/{kind}/start">{label}</a>"#, if password { " secondary" } else { "" });
        }
        let alert = if message.is_empty() {
            String::new()
        } else {
            format!(r#"<p role="alert" class="text-xs text-red-700 dark:text-red-400">{}</p>"#, lit(message))
        };
        if password {
            let mut notes = String::new();
            let label = if saml { "SAML SSO" } else { "OIDC" };
            if sso && !ready {
                let _ = write!(notes, r#"<p class="text-xs text-amber-700 dark:text-amber-400 text-center">{label} login is enabled, but configuration is incomplete. Password login is still available for recovery.</p>"#);
            } else if ready {
                let _ = write!(notes, r#"<p class="text-xs text-text-muted text-center">Password and {label} login are both enabled.</p>"#);
            }
            let mut hints = String::new();
            if !message.is_empty() {
                hints += r#"<p class="text-xs text-text-muted">Forgot password? Open <code class="bg-sidebar px-1 rounded">rorchestrator</code> CLI on the host → <b>Settings</b> → <b>Reset Password to Default</b>.</p>"#;
            }
            // Only this machine is told that the default password still works.
            if !s.at("password").truthy() && auth::env("INITIAL_PASSWORD").is_none() && self.peer.0.ip().is_loopback() {
                hints += r#"<p class="text-xs text-center text-text-muted mt-2">Default password is <code class="bg-sidebar px-1 rounded">123456</code></p><p class="text-xs text-center text-amber-700 dark:text-amber-400">Security risk: no password set. You will be asked to set one when logging in remotely.</p>"#;
            }
            let form = include_str!("../../ui/login-form.html");
            body += &fill(form, &[("NOTES", &notes), ("ALERT", &alert), ("HINTS", &hints)]);
        } else {
            body += &alert;
        }
        let intro = match (ready, saml) {
            (true, true) => "Sign in with SAML 2.0 Single Sign-On",
            (true, false) => "Sign in with your OIDC provider to access the dashboard",
            _ => "Enter your password to access the dashboard",
        };
        let html = fill(include_str!("../../ui/login.html"), &[("INTRO", intro), ("FORM", &body)]);
        document("Login", &self.localized(html), self.theme(), self.language())
    }
}

#[test]
fn active_items_and_crumbs() {
    let active = |path: &str| {
        let (entries, foot) = navigation(path);
        let html = entries + &foot;
        assert!(html.matches("aria-current").count() <= 1, "{path}");
        html.split("aria-current").next().unwrap().rsplit("href=\"").next().unwrap().split('"').next().unwrap().to_owned()
    };
    for (path, item) in [
        ("/dashboard", "/dashboard/endpoint"),
        ("/dashboard/providers/openai", "/dashboard/providers"),
    ] {
        assert_eq!(active(path), item, "{path}");
    }
    assert_eq!(active("/dashboard/media-providers/tts/openai"), "/dashboard/media-providers/tts");
    assert_eq!(active("/dashboard/media-providers/webSearch/jina-reader"), "/dashboard/media-providers/web");
    let crumbs = heading("/dashboard/media-providers/tts/openai", "OpenAI", "x", "");
    assert!(crumbs.contains("Media Providers") && crumbs.contains("/dashboard/media-providers/tts"));
    let changes = String::from_utf8_lossy(changelog()).to_lowercase();
    assert!(changes.contains("v0.6") && changes.contains("fork of [9router]"));
}
