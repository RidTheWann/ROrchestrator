//! `open-sse/services/webLogin.js`: the user signs in by hand in a window of their own
//! browser, and the cookies of that site become a connection. Only for the sites that this
//! program can use.

use crate::browser::Browser;
use crate::http::ExecError;
use jsval::Js;
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{LazyLock, Mutex};
use std::time::Duration;
use tokio::time::{Instant, sleep};

struct Site {
    provider: &'static str,
    url: &'static str,
    domain: &'static str,
    /// Cookie that proves the user has signed in (empty when `local_storage` is set).
    cookie: &'static str,
    /// Optional `localStorage` key used instead of cookies (e.g. `deepseek-web`).
    local_storage: Option<&'static str>,
    /// Optional extra cookie whose value must parse as a positive integer (`uc-web`: `__client_uat > 0`).
    extra_cookie_positive: Option<&'static str>,
}
const SITES: [Site; 7] = [
    Site {
        provider: "chatgpt-web",
        url: "https://chatgpt.com/",
        domain: "chatgpt.com",
        cookie: "__Secure-next-auth.session-token",
        local_storage: None,
        extra_cookie_positive: None,
    },
    Site {
        provider: "deepseek-web",
        url: "https://chat.deepseek.com/",
        domain: "deepseek.com",
        cookie: "",
        local_storage: Some("userToken"),
        extra_cookie_positive: None,
    },
    Site {
        provider: "gemini-web",
        url: "https://gemini.google.com/",
        domain: "google.com",
        cookie: "__Secure-1PSID",
        local_storage: None,
        extra_cookie_positive: None,
    },
    Site {
        provider: "grok-web",
        url: "https://grok.com/",
        domain: "grok.com",
        cookie: "sso",
        local_storage: None,
        extra_cookie_positive: None,
    },
    Site {
        provider: "muse-web",
        url: "https://muse.ai/",
        domain: "muse.ai",
        cookie: "hatch_sess",
        local_storage: None,
        extra_cookie_positive: None,
    },
    Site {
        provider: "perplexity-web",
        url: "https://www.perplexity.ai/",
        domain: "perplexity.ai",
        cookie: "__Secure-next-auth.session-token",
        local_storage: None,
        extra_cookie_positive: None,
    },
    Site {
        provider: "uc-web",
        url: "https://uncensored.com/",
        domain: "uncensored.com",
        cookie: "__client",
        local_storage: None,
        extra_cookie_positive: Some("__client_uat"),
    },
];
const LIMIT: Duration = Duration::from_secs(300);

#[derive(Clone, Default)]
pub struct Session {
    pub profile: String,
    /// `running`, `success`, `error`, `timeout` or `cancelled`
    pub status: &'static str,
    pub error: Option<String>,
    pub email: Option<String>,
    /// Never leaves the server.
    pub credential: Option<String>,
    pub connection: Option<String>,
}

pub fn is_local_storage(provider: &str) -> bool {
    SITES.iter().any(|s| s.provider == provider && s.local_storage.is_some())
}

static SESSIONS: LazyLock<Mutex<HashMap<&'static str, Session>>> = LazyLock::new(Default::default);

fn sessions() -> std::sync::MutexGuard<'static, HashMap<&'static str, Session>> {
    SESSIONS.lock().unwrap_or_else(|e| e.into_inner())
}

pub fn providers() -> Vec<&'static str> {
    SITES.iter().map(|s| s.provider).collect()
}

fn root() -> PathBuf {
    rorchestrator_db::data_dir::data_dir().join("browser-profiles")
}

pub fn profiles() -> Vec<String> {
    let entries = std::fs::read_dir(root()).into_iter().flatten().flatten();
    let dirs = entries.filter(|e| e.file_type().is_ok_and(|t| t.is_dir()));
    let mut names: Vec<_> = dirs.map(|e| e.file_name().to_string_lossy().into_owned()).collect();
    names.sort();
    names
}

pub fn status(provider: &str) -> Option<Session> {
    sessions().get(provider).cloned()
}

/// Changes the session after its cookies were stored or refused.
pub fn finish(provider: &str, change: impl FnOnce(&mut Session)) {
    if let Some(session) = sessions().get_mut(provider) {
        change(session);
        session.credential = None;
    }
}

pub fn cancel(provider: &str) -> bool {
    match sessions().get_mut(provider) {
        Some(session) if session.status == "running" => {
            session.status = "cancelled";
            true
        }
        _ => false,
    }
}

/// Opens the window; [`status`] tells how it goes.
pub fn start(provider: &str, profile: &str) -> Result<Session, String> {
    let site = SITES.iter().find(|s| s.provider == provider).ok_or_else(|| format!("Web login not supported for \"{provider}\""))?;
    let clean: String = profile.trim().chars().take(40).map(|c| if c.is_ascii_alphanumeric() || c == '_' { c } else { '-' }).collect();
    let profile = if clean.is_empty() { "default".to_owned() } else { clean };
    let mut sessions = sessions();
    if let Some(open) = sessions.get(provider).filter(|s| s.status == "running") {
        return Ok(open.clone());
    }
    if let Some((other, _)) = sessions.iter().find(|(_, s)| s.status == "running" && s.profile == profile) {
        return Err(format!("Profile \"{profile}\" is already open for {other} — finish that login first or pick another profile"));
    }
    let session = Session { profile: profile.clone(), status: "running", ..Default::default() };
    sessions.insert(site.provider, session.clone());
    tokio::spawn(async move {
        let result = run(site, &root().join(profile)).await;
        if let Some(session) = SESSIONS.lock().unwrap_or_else(|e| e.into_inner()).get_mut(site.provider).filter(|s| s.status == "running") {
            match result {
                Ok(Some(credential)) => (session.status, session.credential) = ("success", Some(credential)),
                Ok(None) => (session.status, session.error) = ("timeout", Some("Login window timed out after 5 minutes — try again".into())),
                Err(e) => (session.status, session.error) = ("error", Some(e.message)),
            }
        }
    });
    Ok(session)
}

async fn run(site: &Site, dir: &Path) -> Result<Option<String>, ExecError> {
    let browser = Browser::launch(Some(dir)).await?;
    let result = watch(site, &browser).await;
    browser.close().await;
    // They grow large, and only the sign-in has to stay.
    for cache in ["Cache", "Code Cache", "GPUCache", "Service Worker/CacheStorage", "DawnGraphiteCache", "DawnWebGPUCache"] {
        let _ = std::fs::remove_dir_all(dir.join("Default").join(cache));
    }
    result
}

async fn watch(site: &Site, browser: &std::sync::Arc<Browser>) -> Result<Option<String>, ExecError> {
    let window = browser.window().await?;
    window.goto(site.url, Duration::from_secs(60)).await?;
    let end = Instant::now() + LIMIT;
    while Instant::now() < end && status(site.provider).is_some_and(|s| s.status == "running") {
        sleep(Duration::from_millis(1500)).await;
        if let Some(key) = site.local_storage {
            let script = format!("localStorage.getItem({})", crate::browser::quote(key));
            if let Ok(val) = window.eval(&script).await
                && let Some(raw) = val.non_empty()
            {
                let token = jsval::parse(raw)
                    .and_then(|v| v.at("value").non_empty().map(str::to_owned))
                    .unwrap_or_else(|| raw.to_owned());
                if token.len() >= 20 {
                    return Ok(Some(token));
                }
            }
            continue;
        }
        let mut found: Vec<(String, String)> = Vec::new();
        for cookie in browser.cookies().await? {
            let host = cookie.at("domain").text().trim_start_matches('.').to_lowercase();
            let own = host == site.domain || host.ends_with(&format!(".{}", site.domain));
            if (own || crate::browser::test_site().is_some()) && !cookie.at("value").text().is_empty() {
                found.push((cookie.at("name").text().to_owned(), cookie.at("value").text().to_owned()));
            }
        }
        // Long values are split into `name.0`, `name.1` and so on.
        let mut signed_in = found.iter().any(|(name, _)| name == site.cookie || name.strip_prefix(site.cookie) == Some(".0"));
        if signed_in && let Some(extra) = site.extra_cookie_positive {
            signed_in = found.iter().any(|(name, val)| name == extra && val.parse::<i64>().is_ok_and(|n| n > 0));
        }
        if signed_in {
            found.sort();
            found.dedup_by(|a, b| a.0 == b.0);
            return Ok(Some(found.into_iter().map(|(n, v)| format!("{n}={v}")).collect::<Vec<_>>().join("; ")));
        }
    }
    Ok(None)
}
