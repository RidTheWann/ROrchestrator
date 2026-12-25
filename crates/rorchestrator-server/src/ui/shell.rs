//! What surrounds a page: the menu, the title, dialogs and the sign-in page.
use super::*;
use pages::kit;
use std::fmt::Write;

const RELEASES: &str = "https://github.com/RidTheWann/ROrchestrator/releases";
const DOCS: &str = "https://github.com/RidTheWann/ROrchestrator#readme";
const MEDIA_ROOT: &str = "/dashboard/media-providers";

/// A place on the menu, and the pages that belong to it. They are named by what a person
/// wants to do; how it works inside is for the page itself.
struct Place {
    href: &'static str,
    label: &'static str,
    icon: &'static str,
    pages: &'static [(&'static str, &'static str)],
}

const PLACES: [Place; 6] = [
    Place { href: "/dashboard/agent", label: "Chat", icon: "chat", pages: &[] },
    Place {
        href: "/dashboard/providers",
        label: "Connect",
        icon: "power",
        pages: &[
            ("/dashboard/providers", "AI accounts"),
            ("/dashboard/endpoint", "Address and keys"),
            ("/dashboard/cli-tools", "Apps"),
        ],
    },
    Place {
        href: "/dashboard/combos",
        label: "Models",
        icon: "layers",
        pages: &[("/dashboard/combos", "Combos"), ("/dashboard/media-providers/image", "Pictures, sound and search")],
    },
    Place {
        href: "/dashboard/usage",
        label: "Usage",
        icon: "bar_chart",
        pages: &[("/dashboard/usage", "Overview"), ("/dashboard/quota", "Limits"), ("/dashboard/token-saver", "Token Saver")],
    },
    Place {
        href: "/dashboard/skills",
        label: "Tools",
        icon: "build",
        pages: &[
            ("/dashboard/skills", "Skills"),
            ("/dashboard/proxy-pools", "Proxy Pools"),
            ("/dashboard/console-log", "Console Log"),
            ("/dashboard/translator", "Translator"),
        ],
    },
    Place { href: "/dashboard/profile", label: "Settings", icon: "settings", pages: &[] },
];

/// Pages that a link inside another page leads to.
fn home_of(path: &str) -> &str {
    for (page, parent) in [
        ("/dashboard/mitm", "/dashboard/cli-tools"),
        ("/dashboard/pxpipe", "/dashboard/token-saver"),
        ("/dashboard/settings", "/dashboard/usage"),
        ("/dashboard/basic-chat", "/dashboard/agent"),
        (MEDIA_ROOT, "/dashboard/media-providers/image"),
    ] {
        if under(path, page) {
            return parent;
        }
    }
    path
}

/// Puts values in place of `@@NAME@@`. The same text inside a value stays as it is.
pub(super) fn fill(template: &str, values: &[(&str, &str)]) -> String {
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

/// The logo. In Agent Chat `ui/js/agent-list.js` puts a sign at its corner that says how the chats are doing.
pub(super) fn mark() -> String {
    format!(r#"<span class="mark" title="ROrchestrator v{}"><img src="/ui/logo.svg" width="38" height="38" alt=""></span>"#, env!("CARGO_PKG_VERSION"))
}

/// The other places, for the end of the list of chats: Agent Chat has one sidebar for both, so that
/// nothing but the conversation is left when it is hidden.
pub(super) fn places(path: &str) -> String {
    let link = |p: &Place| format!(r#"<a href="{}" title="{1}">{2}<span>{1}</span></a>"#, p.href, p.label, kit::symbol(p.icon, ""));
    let links: String = PLACES.iter().filter(|p| p.href != path).map(link).collect();
    format!(r#"<nav class="agent-places" aria-label="Main navigation">{links}</nav>"#)
}

/// The menu of every page but Agent Chat: at the side of the window, on a phone at its bottom.
/// Chat is at the top and the rest at the end, where Agent Chat has it too. The pet walks along
/// the bottom edge.
pub(super) fn dock(path: &str, look: &look::Look) -> String {
    let path = home_of(path);
    let logo = format!(r#"<img src="/ui/logo.svg" width="38" height="38" alt="" title="ROrchestrator v{}">"#, env!("CARGO_PKG_VERSION"));
    let mut html = format!(r#"<nav class="dock" aria-label="Main navigation"><i class="dock-blob" aria-hidden="true"></i>{logo}"#);
    for place in &PLACES {
        let here = path == place.href || place.pages.iter().any(|(href, _)| under(path, href));
        let current = if here { r#" aria-current="page""# } else { "" };
        let _ = write!(html, r#"<a href="{}"{current}>{}<span>{}</span></a>"#, place.href, kit::symbol(place.icon, ""), place.label);
    }
    html + "</nav>" + &look.pet()
}

/// The pages of the place that `path` belongs to, and below them the kinds of media.
fn tabs(path: &str) -> String {
    let translator = std::env::var("ENABLE_TRANSLATOR").is_ok_and(|v| v == "true") || path == "/dashboard/translator";
    let near = home_of(path);
    let Some(place) = PLACES.iter().find(|p| p.pages.iter().any(|(href, _)| under(near, href))) else {
        return String::new();
    };
    let tab = |href: &str, label: &str, here: bool| {
        format!(r#"<a href="{href}"{}>{}</a>"#, if here { r#" aria-current="page""# } else { "" }, lit(label))
    };
    let pages = place.pages.iter().filter(|(href, _)| translator || *href != "/dashboard/translator");
    let pages: String = pages.map(|(href, label)| tab(href, label, under(near, href))).collect();
    let mut html = format!(r#"<nav class="tabs" aria-label="{}">{pages}</nav>"#, place.label);
    if under(path, MEDIA_ROOT) {
        let web = ["web", "webSearch", "webFetch"].iter().any(|kind| under(path, &format!("{MEDIA_ROOT}/{kind}")));
        let kinds: String = pages::MEDIA
            .iter()
            .filter(|m| !matches!(m.0, "imageToText" | "music" | "webFetch"))
            .map(|(kind, name, ..)| match *kind {
                "webSearch" => tab("/dashboard/media-providers/web", "Web Fetch & Search", web),
                _ => tab(&format!("{MEDIA_ROOT}/{kind}"), name, under(path, &format!("{MEDIA_ROOT}/{kind}"))),
            })
            .collect();
        html += &format!(r#"<nav class="tabs small" aria-label="Media Providers">{kinds}</nav>"#);
    }
    html
}

/// The title of the header, with the way back on pages of one provider.
fn heading(path: &str, title: &str, description: &str) -> String {
    let parts: Vec<_> = path.trim_start_matches("/dashboard").trim_start_matches('/').split('/').collect();
    let (provider, crumbs) = match parts[..] {
        ["providers", key] if key != "new" => (key, vec![("AI accounts", "/dashboard/providers".to_owned())]),
        ["media-providers", kind, key] if kind != "combo" => {
            let label = pages::MEDIA.iter().find(|m| m.0 == kind).map_or("Media Providers", |m| m.1);
            let href = format!("{MEDIA_ROOT}/{kind}");
            (key, vec![("Media Providers", href.clone()), (label, href)])
        }
        _ => {
            let description = if description.is_empty() { String::new() } else { format!("<p>{}</p>", lit(description)) };
            return format!("<h1>{}</h1>{description}", lit(title));
        }
    };
    let mut html = String::from(r#"<nav aria-label="Breadcrumb" class="crumbs">"#);
    for (label, href) in crumbs {
        let _ = write!(html, r#"<a href="{href}">{label}</a>{}"#, kit::symbol("chevron_right", ""));
    }
    // The name of a provider is data.
    let _ = write!(html, r#"</nav><h1>{}{}</h1>"#, kit::logo(provider, 28), esc(title));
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

    pub(super) fn page(&self, title: &str, description: &str, body: String) -> Response {
        let look = look::Look::load();
        let dialogs = self.languages()
            + &dialog("changelog", "Change Log", "wide", "", &format!(
                r#"<div class="changelog-body text-text-main" data-i18n-skip data-changelog="/ui/changelog.md"><a class="text-primary underline" href="{RELEASES}" target="_blank" rel="noopener noreferrer">{RELEASES}</a></div>"#
            ))
            + &look_dialog(&look, self.theme())
            + &confirm_dialog("shutdown", "Close Proxy", "Are you sure you want to close the proxy server?", "shutdown", "Shutdown")
            + &confirm_dialog("logout", "Logout", "Are you sure you want to sign out of the dashboard?", "logout", "Logout");
        let shell = fill(include_str!("../../ui/html/shell.html"), &[
            ("SCENE", &look.scene(false, true)),
            ("DOCK", &dock(&self.path, &look)),
            ("TABS", &tabs(&self.path)),
            ("DOCS", DOCS),
            ("RELEASES", RELEASES),
            ("FILTER", &pages::providers::provider_filter(self)),
            ("HEADING", &heading(&self.path, title, description)),
            ("THEME_ICON", if self.dark { "light_mode" } else { "dark_mode" }),
            ("NEXT", if self.dark { "light" } else { "dark" }),
            ("DIALOGS", &dialogs),
            ("BODY", &format!("<div class=\"stack\">{body}</div>")),
        ]);
        document(title, &self.localized(shell), self.theme(), self.language())
    }

    /// The page that asked for the sign-in with `?next=`. Only pages of the dashboard can.
    pub(super) fn next(&self) -> &str {
        let ours = |path: &&str| path.strip_prefix("/dashboard/").is_some_and(|rest| rest.split('/').all(id));
        self.query.get("next").map(String::as_str).filter(ours).unwrap_or("/dashboard")
    }

    /// The sign-in page, or the dashboard for a person who does not have to sign in. A few
    /// things, such as MITM, need a session even with the login switched off: `?next=` asks
    /// for the form then.
    pub(super) fn gate(&self) -> Response {
        let s = crate::settings().unwrap_or_default();
        let error = self.query.get("error").map(String::as_str).unwrap_or_default();
        let open = s.at("requireLogin") == &Value::Bool(false) && error.is_empty() && !self.query.contains_key("next");
        // `guard.rs` sends a tunnel without access back here.
        let shut = crate::guard::is_tunnel_host(&self.headers, &s) && !crate::guard::tunnel_access(&s);
        if !shut && (open || auth::session(&self.headers).is_some()) {
            return Redirect::to(self.next()).into_response();
        }
        self.login(error)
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
            let form = include_str!("../../ui/html/login-form.html");
            body += &fill(form, &[("NOTES", &notes), ("ALERT", &alert), ("HINTS", &hints)]);
        } else {
            body += &alert;
        }
        let intro = match (ready, saml) {
            (true, true) => "Sign in with SAML 2.0 Single Sign-On",
            (true, false) => "Sign in with your OIDC provider to access the dashboard",
            _ => "Enter your password to access the dashboard",
        };
        let html = fill(include_str!("../../ui/html/login.html"), &[("SCENE", &look::Look::load().scene(true, false)), ("INTRO", intro), ("FORM", &body)]);
        document("Login", &self.localized(html), self.theme(), self.language())
    }
}

/// Everything about the looks in one place, from every page.
pub(super) fn look_dialog(look: &look::Look, mode: &str) -> String {
    dialog("look", "Appearance", "wide", "", &look.dialog(mode))
}

#[test]
fn active_items_and_crumbs() {
    let look = look::Look::load();
    let active = |html: &str| {
        assert!(html.matches("aria-current").count() <= 1, "{html}");
        html.split(r#"" aria-current"#).next().unwrap().rsplit("href=\"").next().unwrap().to_owned()
    };
    for (path, place) in [
        ("/dashboard/agent", "/dashboard/agent"),
        ("/dashboard/providers/openai", "/dashboard/providers"),
        ("/dashboard/endpoint", "/dashboard/providers"),
        ("/dashboard/mitm", "/dashboard/providers"),
        ("/dashboard/pxpipe", "/dashboard/usage"),
        ("/dashboard/media-providers/tts/openai", "/dashboard/combos"),
    ] {
        assert_eq!(active(&dock(path, &look)), place, "{path}");
    }
    assert_eq!(active(&tabs("/dashboard/quota")), "/dashboard/quota");
    assert_eq!(active(&tabs("/dashboard/mitm")), "/dashboard/cli-tools");
    assert_eq!(tabs("/dashboard/profile"), "");
    let media = |path: &str| active(tabs(path).rsplit("<nav").next().unwrap());
    assert_eq!(media("/dashboard/media-providers/tts/openai"), "/dashboard/media-providers/tts");
    assert_eq!(media("/dashboard/media-providers/webSearch/jina-reader"), "/dashboard/media-providers/web");
    let crumbs = heading("/dashboard/media-providers/tts/openai", "OpenAI", "");
    assert!(crumbs.contains("Media Providers") && crumbs.contains("/dashboard/media-providers/tts"));
    let changes = include_str!("../../../../CHANGELOG.md").to_lowercase();
    assert!(changes.contains("v0.6") && changes.contains("fork of [9router]"));
}
