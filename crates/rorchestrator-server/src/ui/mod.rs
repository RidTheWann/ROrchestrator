//! Native dashboard. Render HTML on the server and submit ordinary forms.
//! Actions re-enter the guarded API with the original TCP peer and session.
mod actions;
mod agent;
mod locale;
mod pages;
mod shell;

use crate::{auth, client_ip::Client};
use axum::{
    Router,
    body::{Body, to_bytes},
    extract::{ConnectInfo, Request, State},
    response::{Html, IntoResponse, Redirect, Response},
};
use http::{HeaderMap, HeaderValue, Method, StatusCode, header};
use jsval::{Js, JsMut, Value, json};
use std::{collections::HashMap, net::SocketAddr};

type Form = HashMap<String, String>;
type Result<T> = std::result::Result<T, String>;

#[derive(Clone)]
struct Context {
    api: Router,
    headers: HeaderMap,
    peer: ConnectInfo<SocketAddr>,
    dark: bool,
    path: String,
    query: Form,
    /// The user sits at this computer.
    local: bool,
}
fn parse_form(data: &[u8]) -> Form {
    form_urlencoded::parse(data).into_owned().collect()
}
/// In front of every value from [`esc`] until the page is sent, so that names, keys
/// and messages are not taken for text of the dashboard and translated.
const DATA: char = '\u{FDD0}';

/// Escapes a value.
fn esc(text: &str) -> String {
    format!("{DATA}{}", lit(text))
}
/// Escapes text of the dashboard itself, which may be translated.
fn lit(text: &str) -> String {
    text.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
        .replace('\'', "&#39;")
        .replace(DATA, "")
}

fn id(s: &str) -> bool {
    !s.is_empty()
        && s.len() <= 180
        && !matches!(s, "." | "..")
        && s.bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"._-".contains(&b))
}

fn asset(path: &str) -> Option<(&'static str, &'static [u8])> {
    match path {
        "/ui/source.css" => Some(("text/css", include_bytes!("../../ui/source.css"))),
        "/ui/agent.css" => Some(("text/css", include_bytes!("../../ui/agent.css"))),
        "/ui/forms.css" => Some(("text/css", include_bytes!("../../ui/forms.css"))),
        "/ui/license.txt" => Some(("text/plain; charset=utf-8", include_bytes!("../../../../LICENSE"))),
        "/ui/pxpipe-licenses.txt" => Some(("text/plain; charset=utf-8", concat!(
            include_str!("../../assets/pxpipe/LICENSE"), "\n",
            include_str!("../../assets/pxpipe/LICENSE-Spleen"), "\n",
            include_str!("../../assets/pxpipe/LICENSE-Unifont")
        ).as_bytes())),
        "/ui/icons.svg" => Some(("image/svg+xml", include_bytes!("../../ui/icons.svg"))),
        "/ui/changelog.md" => Some(("text/markdown; charset=utf-8", shell::changelog())),
        "/ui/theme.js" => Some(("text/javascript", include_bytes!("../../ui/theme.js"))),
        "/favicon.ico" | "/ui/logo.svg" => Some((
            "image/svg+xml",
            include_bytes!("../../ui/favicon.svg"),
        )),
        _ if path.starts_with("/ui/i18n/") => locale::dictionary(path).map(|text| ("application/json", text)),
        _ => include!(concat!(env!("OUT_DIR"), "/assets.rs")),
    }
}

fn data_page(title: &str, body: &str, dark: bool) -> Response {
    document(title, body, if dark { "dark" } else { "light" }, "en")
}

/// Icons are written as `<span class="material-symbols-outlined">name</span>`, the markup of
/// the original. Draws them from the sprite in `ui/icons.svg` instead of a font.
fn icons(html: &str) -> String {
    const CLASS: &str = "material-symbols-outlined";
    let mut out = String::with_capacity(html.len() + html.len() / 8);
    let mut rest = html;
    while let Some(at) = rest.find(CLASS) {
        let end = at + CLASS.len();
        let found = rest[..at].rfind("<span ").and_then(|start| {
            let close = start + rest[start..].find('>')?;
            let (name, _) = rest[close + 1..].split_once("</span>")?;
            let known = !name.trim().is_empty() && name.trim().bytes().all(|b| b.is_ascii_lowercase() || b == b'_');
            (close > at && known).then_some((start, close, name))
        });
        let Some((start, close, name)) = found else {
            out += &rest[..end];
            rest = &rest[end..];
            continue;
        };
        let attributes = &rest[start + "<span".len()..close];
        let hidden = if attributes.contains("aria-hidden") { "" } else { r#" aria-hidden="true""# };
        out += &rest[..start];
        out += &format!(r##"<svg{attributes}{hidden}><use href="/ui/icons.svg#{}"/></svg>"##, name.trim());
        rest = &rest[close + 1 + name.len() + "</span>".len()..];
    }
    out + rest
}

#[test]
fn icons_come_from_the_sprite() {
    let icon = |name: &str| format!(r#"<b><span class="material-symbols-outlined">{name}</span></b>"#);
    assert_eq!(
        icons(&icon("add")),
        r##"<b><svg class="material-symbols-outlined" aria-hidden="true"><use href="/ui/icons.svg#add"/></svg></b>"##
    );
    for same in [icon("a b"), icon("<i>x</i>"), "<span>material-symbols-outlined</span>".into()] {
        assert_eq!(icons(&same), same);
    }
}

/// `theme` is `light`, `dark` or `system`, which a script resolves before the page is drawn.
fn document(title: &str, body: &str, theme: &str, lang: &str) -> Response {
    let scheme = if theme == "dark" { "dark" } else { "" };
    let follow = if theme == "system" {
        concat!(r#"<script src="/ui/theme.js?v="#, env!("UI_VERSION"), r#""></script>"#)
    } else {
        ""
    };
    let desktop = if crate::ON_CALLBACK.get().is_some() { " data-desktop" } else { "" };
    let body = icons(body);
    let mut r=Html(format!(r#"<!doctype html><html lang="{lang}" class="fonts-loaded {scheme}" data-theme="{theme}"{desktop}><head>
<meta charset="utf-8"><meta name="viewport" content="width=device-width,initial-scale=1">
<title>{} | ROrchestrator</title>{follow}<link rel="stylesheet" href="/ui/source.css?v={v}"><link rel="stylesheet" href="/ui/forms.css?v={v}"><link rel="stylesheet" href="/ui/agent.css?v={v}"><link rel="stylesheet" href="/ui/app.css?v={v}"><script src="/ui/app.js?v={v}" defer></script>
</head><body class="__variable_7c7bf3 font-sans antialiased">{body}</body></html>"#,esc(title),v=env!("UI_VERSION")).replace(DATA, "")).into_response();
    let h = r.headers_mut();
    h.insert(
        header::CACHE_CONTROL,
        HeaderValue::from_static("private, no-store"),
    );
    h.insert(
        header::REFERRER_POLICY,
        HeaderValue::from_static("same-origin"),
    );
    h.insert(header::CONTENT_SECURITY_POLICY,HeaderValue::from_static("default-src 'none'; base-uri 'none'; frame-ancestors 'none'; form-action 'self'; script-src 'self'; connect-src 'self'; style-src 'self' 'unsafe-inline'; img-src 'self' data: blob:; media-src 'self' blob: data:; font-src 'self'"));
    r
}

impl Context {
    fn origin(&self) -> String {
        let scheme = if auth::wants_secure_cookie(&self.headers) {
            "https"
        } else {
            "http"
        };
        let host = self
            .headers
            .get(header::HOST)
            .and_then(|h| h.to_str().ok())
            .unwrap_or_default();
        format!("{scheme}://{host}")
    }
    fn request(&self, method: &str, path: &str) -> http::request::Builder {
        let mut req = Request::builder().method(method).uri(path);
        for k in [
            "host",
            "cookie",
            "origin",
            "x-real-ip",
            "x-forwarded-proto",
            "x-9r-cli-token",
            "x-9r-password",
        ] {
            if let Some(v) = self.headers.get(k) {
                req = req.header(k, v)
            }
        }
        req.extension(self.peer)
    }
    async fn dispatch(&self, req: http::Result<Request>) -> Response {
        let Ok(req) = req else {
            return StatusCode::BAD_REQUEST.into_response();
        };
        crate::entry(State(self.api.clone()), self.peer, req).await
    }
    async fn call(&self, method: &str, path: &str, body: Value) -> Response {
        let body = if body.is_null() { Body::empty() } else { Body::from(jsval::stringify(&body)) };
        self.dispatch(self.request(method, path).header(header::CONTENT_TYPE, "application/json").body(body)).await
    }
    async fn json(&self, method: &str, path: &str, body: Value) -> Result<Value> {
        let res = self.call(method, path, body).await;
        let status = res.status();
        let bytes = to_bytes(res.into_body(), 16 << 20)
            .await
            .map_err(|_| "Response too large")?;
        let v = jsval::parse_body(&bytes).unwrap_or_default();
        if status.is_success() {
            Ok(v)
        } else {
            Err(v
                .at("error")
                .non_empty()
                .or_else(|| v.at("error").at("message").non_empty())
                .or_else(|| v.at("message").non_empty())
                .map(str::to_owned)
                .unwrap_or_else(|| status.to_string()))
        }
    }
    async fn get(&self, path: &str) -> Result<Value> {
        self.json("GET", path, Value::Null).await
    }

    fn notice(&self, message: &str, ok: bool) -> Response {
        let back = if self.path.starts_with("/dashboard/") {
            &self.path
        } else {
            "/dashboard"
        };
        let mut res=self.page("ROrchestrator",if ok{"check_circle"}else{"error"},"",format!(r#"<section class="lg-surface" data-notice="{}"><p role="status">{}</p><a class="action primary" href="{}">Back to dashboard</a></section>"#,if ok{"ok"}else{"error"},esc(message),esc(back)));
        if !ok {
            *res.status_mut() = StatusCode::BAD_REQUEST
        }
        res
    }
}

pub(super) async fn serve(api: Router, req: Request) -> Response {
    let path = req.uri().path().to_owned();
    if path.starts_with("/api/") {
        return crate::json_error(StatusCode::NOT_FOUND,"Unknown API route");
    }
    if let Some((mime, bytes)) = asset(&path) {
        return (
            [
                (header::CONTENT_TYPE, mime),
                (header::CACHE_CONTROL, "public, max-age=3600"),
            ],
            bytes,
        )
            .into_response();
    }
    if !matches!(
        path.as_str(),
        "/login" | "/callback" | "/landing" | "/dashboard"
    ) && !path.starts_with("/dashboard/")
    {
        return StatusCode::NOT_FOUND.into_response();
    }
    if path.split('/').skip(1).any(|segment| !id(segment)) {
        return StatusCode::NOT_FOUND.into_response();
    }
    let Some(peer) = req.extensions().get::<ConnectInfo<SocketAddr>>().copied() else {
        return StatusCode::FORBIDDEN.into_response();
    };
    let local = req.extensions().get::<Client>().is_some_and(|c| crate::agent::is_here(c, req.headers()));
    let mut headers = req.headers().clone();
    if let Some(client) = req.extensions().get::<Client>() {
        client.stamp(&mut headers)
    }
    let query = parse_form(req.uri().query().unwrap_or_default().as_bytes());
    let dark = auth::cookie(&headers, "dashboard_theme").as_deref() == Some("dark");
    let c = Context {
        api,
        peer,
        headers,
        query,
        path,
        dark,
        local,
    };
    let post = req.method() == Method::POST;
    if post {
        let origin = c.headers.get(header::ORIGIN).and_then(|v| v.to_str().ok());
        let form = c.headers.get(header::CONTENT_TYPE).is_some_and(|v| {
            v.as_bytes()
                .starts_with(b"application/x-www-form-urlencoded")
        });
        if !origin.is_some_and(|v| v == c.origin()) {
            return StatusCode::FORBIDDEN.into_response();
        }
        if c.path.starts_with("/dashboard/media-providers/stt/")
            && c.headers.get(header::CONTENT_TYPE).is_some_and(|v| v.as_bytes().starts_with(b"multipart/form-data;"))
        {
            return pages::media::transcribe(&c, req.into_body()).await.unwrap_or_else(|e| c.notice(&e, false));
        }
        if !form {
            return StatusCode::FORBIDDEN.into_response();
        }
        let Ok(bytes) = to_bytes(req.into_body(), 4 << 20).await else {
            return StatusCode::PAYLOAD_TOO_LARGE.into_response();
        };
        let fields = parse_form(&bytes);
        return actions::submit(&c, fields)
            .await
            .unwrap_or_else(|e| c.notice(&e, false));
    }
    if !matches!(*req.method(), Method::HEAD | Method::GET) {
        return StatusCode::METHOD_NOT_ALLOWED.into_response();
    }
    if let Some(theme) = c
        .query
        .get("theme")
        .filter(|s| matches!(s.as_str(), "dark" | "light" | "system"))
    {
        // Stay in the open chat.
        let to = match c.query.get("thread").filter(|v| id(v)) {
            Some(thread) => format!("{}?thread={thread}", c.path),
            None => c.path.clone(),
        };
        let mut res = Redirect::to(&to).into_response();
        auth::set_cookie(
            &mut res,
            "dashboard_theme",
            theme,
            31_536_000,
            jsval::env::now_ms(),
            auth::wants_secure_cookie(&c.headers),
        );
        return res;
    }
    match c.path.as_str() {
        "/login" => c.login(c.query.get("error").map(String::as_str).unwrap_or_default()),
        "/callback" => actions::callback(&c)
            .await
            .unwrap_or_else(|e| c.notice(&e, false)),
        "/landing" => pages::landing(&c),
        _ => pages::render(&c)
            .await
            .unwrap_or_else(|e| c.notice(&e, false)),
    }
}
