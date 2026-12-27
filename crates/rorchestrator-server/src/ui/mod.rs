//! Native dashboard. Render HTML on the server and submit ordinary forms.
//! Actions re-enter the guarded API with the original TCP peer and session.
mod actions;
mod agent;
mod locale;
pub(crate) use locale::wanted;
mod look;
pub(crate) mod pages;
mod shell;

use crate::{auth, client_ip::Client};
use axum::{
    Router,
    body::{Body, to_bytes},
    extract::{ConnectInfo, Request, State},
    response::{Html, IntoResponse, Redirect, Response},
};
use futures_util::StreamExt;
use http::{HeaderMap, HeaderValue, Method, StatusCode, header};
use jsval::{Js, JsMut, Value, json};
use std::{collections::HashMap, net::SocketAddr};

/// The desktop program opens its window without the graphics card unless this says so: the
/// dashboard is still for most of the time, and the card takes more memory than all the rest.
pub fn wants_graphics() -> bool {
    look::Look::load().wants_graphics()
}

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
    /// A phone that was paired asks for Agent Chat, see `crate::agent::remote`.
    device: Option<crate::agent::remote::Device>,
}
/// The body of a form, or `None` when it is larger than `most`. The rest of it is still read
/// and dropped: a browser that cannot finish sending reports a broken connection, not our answer.
async fn read_form(body: Body, most: usize) -> Option<Vec<u8>> {
    let mut parts = body.into_data_stream();
    let (mut data, mut size) = (Vec::new(), 0);
    while let Some(part) = parts.next().await {
        let part = part.ok()?;
        size += part.len();
        if size <= most {
            data.extend_from_slice(&part);
        } else if size > crate::MAX_BODY.saturating_mul(3).max(most) {
            return None;
        } else {
            data = Vec::new();
        }
    }
    (size <= most).then_some(data)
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

/// A file of the dashboard, made by `build.rs`.
struct Asset {
    mime: &'static str,
    /// `bytes` are compressed with gzip.
    packed: bool,
    bytes: &'static [u8],
}

fn asset(path: &str) -> Option<Asset> {
    let path = if path == "/favicon.ico" { "/ui/logo.svg" } else { path };
    if let Some(bytes) = locale::dictionary(path) {
        return Some(Asset { mime: "application/json", packed: true, bytes });
    }
    include!(concat!(env!("OUT_DIR"), "/assets.rs"))
}

fn unpack(bytes: &[u8]) -> Vec<u8> {
    let mut plain = Vec::new();
    // Written by the build, so it cannot be broken.
    let _ = std::io::Read::read_to_end(&mut flate2::read::GzDecoder::new(bytes), &mut plain);
    plain
}

/// Sends it as it is stored to everybody who can unpack it. An address with the version in it
/// never changes its content, so nobody has to ask for it twice.
fn send_asset(asset: &Asset, headers: &HeaderMap, versioned: bool) -> Response {
    let cache = if versioned { "public, max-age=31536000, immutable" } else { "public, max-age=3600" };
    let mut res = [(header::CONTENT_TYPE, asset.mime), (header::CACHE_CONTROL, cache)].into_response();
    if !asset.packed {
        *res.body_mut() = Body::from(asset.bytes);
        return res;
    }
    res.headers_mut().insert(header::VARY, HeaderValue::from_static("accept-encoding"));
    let accepted = headers.get(header::ACCEPT_ENCODING).and_then(|v| v.to_str().ok()).unwrap_or_default();
    if accepted.split(',').any(|e| matches!(e.split(';').next().map(str::trim), Some("gzip" | "*")) && !e.contains("q=0")) {
        res.headers_mut().insert(header::CONTENT_ENCODING, HeaderValue::from_static("gzip"));
        *res.body_mut() = Body::from(asset.bytes);
    } else {
        *res.body_mut() = Body::from(unpack(asset.bytes));
    }
    res
}

fn data_page(title: &str, body: &str, dark: bool) -> Response {
    document(title, body, if dark { "dark" } else { "light" }, "en")
}

/// With the version, so that a new program does not wait for old drawings to leave the browser.
const SPRITE: &str = concat!("/ui/icons.svg?v=", env!("UI_VERSION"));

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
        out += &format!(r##"<svg{attributes}{hidden}><use href="{SPRITE}#{}"/></svg>"##, name.trim());
        rest = &rest[close + 1 + name.len() + "</span>".len()..];
    }
    out + rest
}

#[test]
fn icons_come_from_the_sprite() {
    let icon = |name: &str| format!(r#"<b><span class="material-symbols-outlined">{name}</span></b>"#);
    assert_eq!(
        icons(&icon("add")),
        format!(r##"<b><svg class="material-symbols-outlined" aria-hidden="true"><use href="{SPRITE}#add"/></svg></b>"##)
    );
    for same in [icon("a b"), icon("<i>x</i>"), "<span>material-symbols-outlined</span>".into()] {
        assert_eq!(icons(&same), same);
    }
}

/// `theme` is `light`, `dark` or `system`. `ui/first.js` resolves the last one, and how much
/// this computer should draw, before the page appears.
fn document(title: &str, body: &str, theme: &str, lang: &str) -> Response {
    let scheme = if theme == "dark" { "dark" } else { "" };
    let look = look::Look::load().attributes();
    let desktop = if crate::ON_CALLBACK.get().is_some() { " data-desktop" } else { "" };
    let connect = if body.contains(r#"id="connect-root""#) {
        format!(r#"<link rel="stylesheet" href="/ui/connect.css?v={v}"><script src="/ui/connect.js?v={v}" defer></script>"#, v = env!("UI_VERSION"))
    } else {
        String::new()
    };
    let body = icons(body);
    let mut r=Html(format!(r#"<!doctype html><html lang="{lang}" class="{scheme}" data-theme="{theme}"{look}{desktop}><head>
<meta charset="utf-8"><meta name="viewport" content="width=device-width,initial-scale=1">
<title>{} | ROrchestrator</title><link rel="icon" href="/ui/logo.svg?v={v}"><script src="/ui/first.js?v={v}"></script><link rel="stylesheet" href="/ui/app.css?v={v}">{connect}<script src="/ui/app.js?v={v}" defer></script>
</head><body class="lg-stage antialiased">{body}</body></html>"#,esc(title),v=env!("UI_VERSION")).replace(DATA, "")).into_response();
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
    /// Light, dark or as the system: a matter of the screen in front of a person, so of the browser.
    fn remember_mode(&self, res: &mut Response, mode: &str) {
        let secure = auth::wants_secure_cookie(&self.headers);
        auth::set_cookie(res, "dashboard_theme", mode, 31_536_000, jsval::env::now_ms(), secure);
    }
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

    /// A message, which scripts show in a corner of the page. After a good one they draw the
    /// page again, with what has changed.
    fn notice(&self, message: &str, ok: bool) -> Response {
        self.tell(&esc(message), ok, ok)
    }
    /// The same with a message in HTML. Without `renew` the page stays as it is, with
    /// everything that was typed into its forms.
    fn tell(&self, message: &str, ok: bool, renew: bool) -> Response {
        let back = if self.path.starts_with("/dashboard/") {
            &self.path
        } else {
            "/dashboard"
        };
        let mut res=self.page("ROrchestrator","",format!(r#"<section class="lg-surface" data-notice="{}"{}><p role="status">{message}</p><a class="action primary" href="{}">Back to dashboard</a></section>"#,if ok{"ok"}else{"error"},if renew{" data-renew"}else{""},esc(back)));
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
    if let Some(asset) = asset(&path) {
        let versioned = req.uri().query() == Some(concat!("v=", env!("UI_VERSION")));
        return send_asset(&asset, req.headers(), versioned);
    }
    if !matches!(
        path.as_str(),
        "/login" | "/callback" | "/landing" | "/dashboard" | "/remote"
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
        device: req.extensions().get().cloned(),
    };
    let post = req.method() == Method::POST;
    if post && c.path == "/remote" {
        return StatusCode::METHOD_NOT_ALLOWED.into_response();
    }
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
        // A backup or a recorded conversation may be as large as the API allows. A form writes
        // up to three bytes for one of them.
        let (most, sent) = match c.path.as_str() {
            "/dashboard/profile" | "/dashboard/translator" => (*crate::MAX_BODY, crate::MAX_BODY.saturating_mul(3)),
            _ => (4 << 20, 4 << 20),
        };
        let Some(bytes) = read_form(req.into_body(), sent).await else {
            let text = format!("<span>{}</span> {} MB", lit("This is too large to send. The limit is"), most >> 20);
            let mut res = c.tell(&text, false, false);
            *res.status_mut() = StatusCode::PAYLOAD_TOO_LARGE;
            return res;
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
        c.remember_mode(&mut res, theme);
        return res;
    }
    match c.path.as_str() {
        "/login" => c.gate(),
        "/callback" => actions::callback(&c)
            .await
            .unwrap_or_else(|e| c.notice(&e, false)),
        "/landing" => pages::landing(&c),
        "/remote" => agent::entrance(&c),
        _ => pages::render(&c)
            .await
            .unwrap_or_else(|e| c.notice(&e, false)),
    }
}

#[test]
fn styles_hold_what_pages_use_and_nothing_else() {
    let css = String::from_utf8(unpack(asset("/ui/app.css").unwrap().bytes)).unwrap();
    for class in [".dock", ".flex{", ".hidden{", r".sm\:flex-row", ".agent-app", "[data-look=ember]", "@keyframes spin"] {
        assert!(css.contains(class), "{class}");
    }
    assert!(!css.contains("@font-face") && !css.contains(".traffic-light"));
    // An open dialog must outweigh the rule that hides it, so both name the same elements.
    let named = ":is(.shell-dialog,#app-menu,.picker)";
    assert!(css.contains(&format!("{named}{{transition")) && css.contains(&format!("{named}:is(:popover-open,[open]){{opacity:1")));
    assert_eq!(css.matches('{').count(), css.matches('}').count());
}

#[test]
fn files_are_sent_packed_to_those_who_can_unpack_them() {
    let ask = |accept: &'static str, versioned| {
        let mut headers = HeaderMap::new();
        headers.insert(header::ACCEPT_ENCODING, HeaderValue::from_static(accept));
        let res = send_asset(&asset("/ui/app.js").unwrap(), &headers, versioned);
        let get = |name: header::HeaderName| res.headers().get(name).map(|v| v.to_str().unwrap().to_owned());
        (get(header::CONTENT_ENCODING), get(header::CACHE_CONTROL).unwrap())
    };
    assert_eq!(ask("br, gzip", true), (Some("gzip".into()), "public, max-age=31536000, immutable".into()));
    assert_eq!(ask("br", false), (None, "public, max-age=3600".into()));
    assert_eq!(ask("gzip;q=0", false).0, None);
    assert!(asset("/ui/unknown.js").is_none() && asset("/favicon.ico").is_some());
}
