//! `api/health`, `api/version`, `api/locale`, `api/init`

use super::parse;
use crate::{json, json_error};
use axum::response::{IntoResponse, Response};
use bytes::Bytes;
use http::{HeaderValue, StatusCode, header};
use jsval::{Js, json, to_number};
use std::sync::Mutex;
use std::time::Duration;

const CORS: [(&str, &str); 3] = [
    ("Access-Control-Allow-Origin", "*"),
    ("Access-Control-Allow-Methods", "GET, OPTIONS"),
    ("Access-Control-Allow-Headers", "*"),
];

pub async fn health() -> Response {
    (CORS, json(StatusCode::OK, &json!({"ok": true}))).into_response()
}

pub async fn health_preflight() -> Response {
    (StatusCode::NO_CONTENT, CORS).into_response()
}

pub async fn init() -> Response {
    ([(header::CONTENT_TYPE, "text/plain;charset=UTF-8")], "Initialized").into_response()
}

const LATEST_TTL_MS: i64 = 3_600_000;
/// The latest published version and when it was read.
static LATEST: Mutex<Option<(String, i64)>> = Mutex::new(None);

async fn latest_version() -> Option<String> {
    let now = jsval::env::now_ms();
    let cached = LATEST.lock().unwrap_or_else(|e| e.into_inner()).clone();
    if let Some((version, at)) = cached
        && now - at < LATEST_TTL_MS
    {
        return Some(version);
    }
    let release = tokio::time::timeout(Duration::from_secs(4), crate::update::latest()).await.ok()?;
    let version = release.ok()?.version;
    *LATEST.lock().unwrap_or_else(|e| e.into_inner()) = Some((version.clone(), now));
    Some(version)
}

/// `compareVersions(a, b) > 0`
pub(crate) fn is_newer(a: &str, b: &str) -> bool {
    let part = |v: &str, i: usize| v.split('.').nth(i).map_or(f64::NAN, |p| to_number(&p.into()));
    for i in 0..3 {
        let (a, b) = (part(a, i), part(b, i));
        if a > b {
            return true;
        }
        if a < b {
            return false;
        }
    }
    false
}

pub async fn version() -> Response {
    let current = env!("CARGO_PKG_VERSION");
    let latest = latest_version().await;
    let has_update = latest.as_deref().is_some_and(|l| is_newer(l, current));
    json(StatusCode::OK, &json!({"currentVersion": current, "latestVersion": latest, "hasUpdate": has_update}))
}

/// `LOCALES` (`src/i18n/config.js`)
const LOCALES: [&str; 35] = [
    "en", "vi", "zh-CN", "zh-TW", "ja", "pt-BR", "pt-PT", "ko", "es", "de", "fr", "he", "ar", "ru", "pl", "cs", "nl",
    "tr", "uk", "tl", "id", "km", "th", "hi", "bn", "ur", "ro", "sv", "it", "el", "hu", "fi", "da", "no", "fa",
];
const YEAR_SECS: i64 = 60 * 60 * 24 * 365;

pub async fn set_locale(body: Bytes) -> Response {
    let Ok(body) = parse(&body) else {
        return json_error(StatusCode::INTERNAL_SERVER_ERROR, "Failed to set locale");
    };
    let Some(locale) = LOCALES.into_iter().find(|l| body.at("locale").eq_str(l)) else {
        return json_error(StatusCode::BAD_REQUEST, "Invalid locale");
    };
    let expires = chrono::DateTime::from_timestamp_millis(jsval::env::now_ms() + YEAR_SECS * 1000).unwrap_or_default();
    let expires = expires.format("%a, %d %b %Y %H:%M:%S GMT");
    let cookie = format!("locale={locale}; Path=/; Expires={expires}; Max-Age={YEAR_SECS}");
    let mut res = json(StatusCode::OK, &json!({"success": true, "locale": locale}));
    if let Ok(v) = HeaderValue::from_str(&cookie) {
        res.headers_mut().append(header::SET_COOKIE, v);
    }
    res
}

#[cfg(test)]
mod tests {
    #[test]
    fn newer_versions() {
        for (a, b, newer) in [
            ("1.2.10", "1.2.9", true),
            ("1.2.9", "1.2.9", false),
            ("1.1.99", "1.2.0", false),
            ("2.0.0", "1.9.9", true),
            ("1.2", "1.2.9", false),
            ("1.3.0-beta", "1.2.9", true),
        ] {
            assert_eq!(super::is_newer(a, b), newer, "{a} over {b}");
        }
    }
}
