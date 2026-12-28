//! Remote control: a phone goes on with the chats of this computer, while all the work is done here.
//!
//! This lets somebody in from far away, so there is as little of it as possible:
//! - It is off until the user turns it on at this computer, and only when the sign-in of the
//!   dashboard is safe enough for the internet.
//! - A phone gets in with a code from the screen of this computer. It works once, for five minutes.
//!   The key that the phone gets for it is kept here only as a hash.
//! - That key opens what Agent Chat needs and nothing else, see [`may`]: no accounts, no settings, no
//!   other page of the dashboard. It works in the folders of chats that are there already and deletes
//!   no chat. In these it can choose every mode, also the one that asks for nothing: whoever holds a
//!   paired device can do with this computer what the agent can.
//! - It counts only at the address where the phone was paired, and only if the connection is encrypted.
//! - Turned off or removed means at once, also for a phone that is waiting for news.

use super::chats::{read, valid_id, write};
use super::mcp::lock;
use super::{Reply, Who, answered, bad, body, is_own, ok};
use crate::api::system::{answers, before_opening, ways_in};
use crate::client_ip::{Client, first};
use crate::{auth, json_error};
use axum::Extension;
use axum::body::Bytes;
use axum::extract::Path;
use axum::response::Response;
use base64::Engine;
use base64::prelude::BASE64_URL_SAFE_NO_PAD;
use http::{HeaderMap, Method, StatusCode, header};
use jsval::{Js, Value, env::now_ms, json};
use sha2::{Digest, Sha256};
use std::path::PathBuf;
use std::sync::{LazyLock, Mutex};
use subtle::ConstantTimeEq;
use tokio::sync::watch;

/// `<id of the device>.<its secret>`
pub const COOKIE: &str = "ror_remote";
const DAY_MS: i64 = 86_400_000;
/// A device that nobody uses for so long has to be paired again.
const FORGOTTEN_MS: i64 = 30 * DAY_MS;
const CODE_MS: i64 = 5 * 60_000;
const MAX_DEVICES: usize = 10;

/// A phone, or another computer, that the user has paired.
#[derive(Clone, Default)]
pub struct Device {
    pub id: String,
    pub name: String,
    /// Whose chats these are: the user who showed the code.
    owner: String,
    hash: String,
    host: String,
    created: i64,
    seen: i64,
}

impl Device {
    pub fn who(&self) -> Who {
        Who { owner: self.owner.clone(), local: true, device: Some(self.clone()) }
    }
}

struct Code {
    hash: String,
    until: i64,
    owner: String,
    host: String,
    lang: Option<String>,
}

#[derive(Default)]
struct State {
    on: bool,
    /// The way in was opened for this, so it is closed with it.
    opened: bool,
    devices: Vec<Device>,
    /// Never on disk: it ends with the server.
    code: Option<Code>,
    saved: i64,
}

static STATE: LazyLock<Mutex<State>> = LazyLock::new(|| Mutex::new(State::load()));
/// Changes when somebody was put out.
static PUT_OUT: LazyLock<watch::Sender<u64>> = LazyLock::new(|| watch::channel(0).0);

fn file() -> PathBuf {
    rorchestrator_db::data_dir::data_dir().join("agent").join("remote.json")
}

impl State {
    fn load() -> Self {
        let saved = read(file());
        let device = |d: &Value| Device {
            id: d.at("id").text().into(),
            name: d.at("name").text().into(),
            owner: d.at("owner").text().into(),
            hash: d.at("hash").text().into(),
            host: d.at("host").text().into(),
            created: d.at("created").as_i64().unwrap_or(0),
            seen: d.at("seen").as_i64().unwrap_or(0),
        };
        let devices = saved.at("devices").items().iter().map(device).filter(|d| !d.id.is_empty() && d.hash.len() == 64).collect();
        State { on: saved.at("on").truthy(), opened: saved.at("opened").truthy(), devices, ..Default::default() }
    }

    fn save(&mut self) {
        self.saved = now_ms();
        let device = |d: &Device| json!({
            "id": d.id, "name": d.name, "owner": d.owner, "hash": d.hash, "host": d.host, "created": d.created, "seen": d.seen,
        });
        write(file(), &json!({"on": self.on, "opened": self.opened, "devices": self.devices.iter().map(device).collect::<Vec<_>>()}));
    }

    /// Without those that were not used for a long time.
    fn tidy(&mut self) {
        let now = now_ms();
        self.devices.retain(|d| now - d.seen < FORGOTTEN_MS);
        self.code.take_if(|c| c.until < now);
    }

    fn take(&mut self, id: &str) -> Option<Device> {
        let at = self.devices.iter().position(|d| d.id == id)?;
        let gone = self.devices.remove(at);
        self.save();
        PUT_OUT.send_modify(|n| *n += 1);
        Some(gone)
    }
}

/// `N` bytes that nobody can guess, as text.
fn secret<const N: usize>() -> String {
    let mut bytes = [0; N];
    ring::rand::SecureRandom::fill(&ring::rand::SystemRandom::new(), &mut bytes).expect("the system gives random numbers");
    BASE64_URL_SAFE_NO_PAD.encode(bytes)
}

fn hash(text: &str) -> String {
    hex::encode(Sha256::digest(text))
}

fn same(a: &str, b: &str) -> bool {
    a.as_bytes().ct_eq(b.as_bytes()).into()
}

/// The name in the Host header. Both ways in keep the one that the phone asked for.
fn host(headers: &HeaderMap) -> String {
    let host = first(headers, header::HOST).unwrap_or_default().to_ascii_lowercase();
    host.strip_suffix(":443").unwrap_or(&host).to_string()
}

fn is_encrypted(headers: &HeaderMap) -> bool {
    first(headers, "x-forwarded-proto").is_some_and(|p| p.eq_ignore_ascii_case("https"))
}

/// The paired device that sends this.
pub fn device(headers: &HeaderMap) -> Option<Device> {
    let key = auth::cookie(headers, COOKIE)?;
    let (id, secret) = key.split_once('.')?;
    if !is_encrypted(headers) {
        return None;
    }
    let (now, hash, host) = (now_ms(), hash(secret), host(headers));
    let mut state = lock(&STATE);
    if !state.on {
        return None;
    }
    state.tidy();
    let device = state.devices.iter_mut().find(|d| d.id == id)?;
    if !same(&device.hash, &hash) || device.host != host {
        return None;
    }
    device.seen = now;
    let device = device.clone();
    if now - state.saved > 10 * 60_000 {
        state.save();
    }
    Some(device)
}

/// Everything that a paired device can ask for. `route` is canonical.
pub fn may(method: &Method, route: &str) -> bool {
    let get = method == Method::GET;
    if !get && method != Method::POST {
        return false;
    }
    match route {
        "/dashboard/agent" | "/remote" | "/api/agent/threads" | "/api/agent/files" | "/api/wallpaper" => get,
        "/api/agent/enhance" | "/api/remote/leave" => !get,
        _ => {
            let Some(rest) = route.strip_prefix("/api/agent/threads/") else { return false };
            let (id, what) = rest.split_once('/').unwrap_or((rest, ""));
            valid_id(id) && if get { what == "next" } else { matches!(what, "" | "send" | "answer" | "stop" | "retry" | "undo" | "rewind" | "compact") }
        }
    }
}

/// To hear that somebody was put out; then [`is_welcome`] says whether it was this one.
pub fn put_out() -> watch::Receiver<u64> {
    PUT_OUT.subscribe()
}

pub fn is_welcome(id: &str) -> bool {
    let state = lock(&STATE);
    state.on && state.devices.iter().any(|d| d.id == id)
}

pub fn is_on() -> bool {
    lock(&STATE).on
}

/// The key again, so that a phone in use is not signed out after a month.
pub fn renew(res: &mut Response, headers: &HeaderMap) {
    if let Some(key) = auth::cookie(headers, COOKIE) {
        auth::set_cookie(res, COOKIE, &key, FORGOTTEN_MS / 1000, now_ms(), true);
    }
}

// ---- for the user at this computer

const NOT_HERE: (StatusCode, &str) = (StatusCode::FORBIDDEN, "Only on the computer of the server");

fn at_home(who: &Who) -> Result<(), (StatusCode, String)> {
    if who.here() { Ok(()) } else { Err((NOT_HERE.0, NOT_HERE.1.into())) }
}

/// What it says about itself to the dialog on this computer.
async fn describe() -> Value {
    let settings = crate::settings().unwrap_or_default();
    let ways = ways_in(&settings).await;
    let hosts: Vec<&str> = ways.iter().map(|(url, _)| url.trim_start_matches("https://")).collect();
    let left: Vec<Value> = before_opening(&settings).iter().map(|(text, link)| {
        // Written for the page of the address.
        json!({"text": text, "link": if link.starts_with('#') { format!("/dashboard/endpoint{link}") } else { link.to_string() }})
    }).collect();
    let mut state = lock(&STATE);
    state.tidy();
    let devices: Vec<Value> = state.devices.iter()
        // One that was paired at an address which is gone cannot come back.
        .map(|d| json!({"id": d.id, "name": d.name, "created": d.created, "seen": d.seen, "lost": !hosts.is_empty() && !hosts.contains(&d.host.as_str())})).collect();
    json!({"on": state.on, "opened": state.opened, "left": left, "address": hosts.first().unwrap_or(&""), "steady": ways.first().is_some_and(|w| w.1), "code": state.code.is_some(), "devices": devices})
}

pub async fn show(Extension(who): Extension<Who>) -> Response {
    match at_home(&who) {
        Ok(()) => ok(&describe().await),
        no => answered(no.map(|()| ok(&Value::Null))),
    }
}

/// `{on, opened}`
pub async fn turn(Extension(who): Extension<Who>, bytes: Bytes) -> Response {
    let run = async || -> Reply {
        at_home(&who)?;
        let body = body(&bytes);
        let on = body.at("on").truthy();
        if on {
            let settings = crate::settings().ok_or((StatusCode::INTERNAL_SERVER_ERROR, "Cannot read settings".to_string()))?;
            if let Some((text, _)) = before_opening(&settings).first() {
                return Err((StatusCode::FORBIDDEN, text.to_string()));
            }
            // The default password may also have been typed in as the new one.
            let password = settings.at("password").text().to_owned();
            let known = move || !password.is_empty() && bcrypt::verify("123456", &password).unwrap_or(false);
            if tokio::task::spawn_blocking(known).await.unwrap_or(true) {
                return Err((StatusCode::FORBIDDEN, "Choose a password of your own. The default one is known to everybody.".into()));
            }
        }
        {
            let mut state = lock(&STATE);
            state.on = on;
            state.opened = on && (body.at("opened").truthy() || state.opened);
            state.code = None;
            state.save();
        }
        tracing::info!("[Remote] {}", if on { "on" } else { "off" });
        PUT_OUT.send_modify(|n| *n += 1);
        Ok(ok(&describe().await))
    };
    answered(run().await)
}

/// A new code, which ends the one before: `{thread}` is the chat that the phone opens first.
/// `{link, qr: {size, path}, until}`
pub async fn code(Extension(who): Extension<Who>, headers: HeaderMap, bytes: Bytes) -> Response {
    let run = async || -> Reply {
        at_home(&who)?;
        if !is_on() {
            return Err(bad("Turn on remote control first"));
        }
        let settings = crate::settings().unwrap_or_default();
        // The user may have changed them since this was turned on.
        if let Some((text, _)) = before_opening(&settings).first() {
            return Err((StatusCode::FORBIDDEN, text.to_string()));
        }
        let (url, _) = ways_in(&settings).await.into_iter().next().ok_or(bad("There is no way in from outside yet"))?;
        if !answers(&url).await {
            return Err((StatusCode::SERVICE_UNAVAILABLE, "The address does not answer yet. Try again in a moment.".into()));
        }
        let secret = secret::<16>();
        let until = now_ms() + CODE_MS;
        lock(&STATE).code = Some(Code {
            hash: hash(&secret),
            until,
            owner: who.owner.clone(),
            host: url.trim_start_matches("https://").into(),
            lang: auth::cookie(&headers, "locale").filter(|l| l.len() < 8 && l.bytes().all(|b| b.is_ascii_alphabetic() || b == b'-')),
        });
        // After the #, so that neither a server on the way nor a log gets to see it.
        let thread = body(&bytes).at("thread").non_empty().filter(|t| valid_id(t)).map(|t| format!(".{t}")).unwrap_or_default();
        let link = format!("{url}/remote#{secret}{thread}");
        let qr = drawing(&link).ok_or(bad("The address is too long"))?;
        Ok(ok(&json!({"link": link, "qr": qr, "until": until})))
    };
    answered(run().await)
}

/// The dark parts of a QR code as an SVG path, one unit for each.
fn drawing(text: &str) -> Option<Value> {
    let code = qrcodegen::QrCode::encode_text(text, qrcodegen::QrCodeEcc::Low).ok()?;
    let mut path = String::new();
    for y in 0..code.size() {
        let mut x = 0;
        while x < code.size() {
            let from = x;
            while x < code.size() && code.get_module(x, y) {
                x += 1;
            }
            if x > from {
                path += &format!("M{from} {y}h{}v1h-{}z", x - from, x - from);
            }
            x += 1;
        }
    }
    Some(json!({"size": code.size(), "path": path}))
}

pub async fn remove(Extension(who): Extension<Who>, Path(id): Path<String>) -> Response {
    if who.here() {
        lock(&STATE).take(&id);
    }
    show(Extension(who)).await
}

// ---- for the phone

/// `{code, name}`. Whoever has no valid code learns nothing here, not even whether this is turned on.
pub async fn pair(Extension(client): Extension<Client>, headers: HeaderMap, bytes: Bytes) -> Response {
    const WRONG: &str = "This code does not work any more. Show a new one on the computer.";
    if !is_own(&headers, &client, &Method::POST) || !is_encrypted(&headers) {
        return json_error(StatusCode::FORBIDDEN, "Scan the code again");
    }
    let body = body(&bytes);
    let (given, host, now) = (hash(body.at("code").text()), host(&headers), now_ms());
    let name: String = body.at("name").text().trim().chars().filter(|c| !c.is_control()).take(40).collect();
    let name = if name.is_empty() { "Phone".to_string() } else { name };
    let old = device(&headers);
    let secret = secret::<32>();
    let (id, lang) = {
        let mut state = lock(&STATE);
        state.tidy();
        let Some(code) = state.on.then(|| state.code.take_if(|c| c.host == host && same(&c.hash, &given))).flatten() else {
            return json_error(StatusCode::FORBIDDEN, WRONG);
        };
        // Two of the same kind have to be told apart when one of them is lost.
        let taken = |name: &str| state.devices.iter().any(|d| d.name == name && d.host == host && old.as_ref().is_none_or(|o| o.id != d.id));
        let name = std::iter::once(name.clone()).chain((2..).map(|n| format!("{name} {n}"))).find(|n| !taken(n)).unwrap_or(name);
        // The same phone once more, or one whose address is gone.
        state.devices.retain(|d| old.as_ref().is_none_or(|o| o.id != d.id) && !(d.name == name && d.host != host));
        while state.devices.len() >= MAX_DEVICES {
            let oldest = (0..state.devices.len()).min_by_key(|i| state.devices[*i].seen).unwrap_or(0);
            state.devices.remove(oldest);
        }
        let id = jsval::env::uuid();
        state.devices.push(Device { id: id.clone(), name, owner: code.owner, hash: hash(&secret), host, created: now, seen: now });
        state.save();
        (id, code.lang)
    };
    PUT_OUT.send_modify(|n| *n += 1);
    tracing::info!("[Remote] A new device was paired");
    let mut res = ok(&json!({"success": true}));
    auth::set_cookie(&mut res, COOKIE, &format!("{id}.{secret}"), FORGOTTEN_MS / 1000, now, true);
    if auth::cookie(&headers, "locale").is_none() {
        let lang = lang.unwrap_or_else(|| crate::ui::wanted(&headers).into());
        auth::set_cookie(&mut res, "locale", &lang, 365 * 86_400, now, true);
    }
    res
}

/// The phone signs itself out.
pub async fn leave(device: Option<Extension<Device>>, Extension(client): Extension<Client>, headers: HeaderMap) -> Response {
    let Some(Extension(device)) = device.filter(|_| is_own(&headers, &client, &Method::POST)) else {
        return json_error(StatusCode::FORBIDDEN, "This device is not connected any more");
    };
    lock(&STATE).take(&device.id);
    let mut res = ok(&json!({"success": true}));
    auth::delete_cookie(&mut res, COOKIE);
    res
}

#[test]
fn a_device_gets_only_what_the_chat_needs() {
    let id = "10000000-1000-4000-8000-100000000000";
    let chat = |what: &str| format!("/api/agent/threads/{id}{what}");
    for (method, route) in [("GET", "/dashboard/agent".to_string()), ("GET", "/api/agent/threads".into()), ("GET", chat("/next")), ("POST", chat("/send")), ("POST", chat("")), ("POST", chat("/answer"))] {
        assert!(may(&method.parse().unwrap(), &route), "{method} {route}");
    }
    for (method, route) in [
        ("DELETE", chat("")), ("GET", chat("/events")), ("GET", chat("")), ("GET", chat("/send")), ("POST", chat("/next")), ("POST", chat("/send/x")), ("HEAD", "/dashboard/agent".into()),
        ("POST", "/dashboard/agent".into()), ("GET", "/dashboard".into()), ("GET", "/dashboard/agent/x".into()), ("GET", "/dashboard/providers".into()), ("GET", "/api/agent/folders".into()),
        ("GET", "/api/agent/extensions".into()), ("POST", "/api/agent/browser".into()), ("GET", "/api/agent/remote".into()), ("GET", "/api/agent/voice".into()), ("POST", "/api/agent/voice/hear".into()), ("POST", "/api/version/update".into()), ("POST", "/api/agent/remote".into()), ("POST", "/api/agent/remote/code".into()),
        ("PUT", "/api/wallpaper".into()), ("GET", "/api/keys".into()), ("GET", "/api/settings".into()), ("GET", "/api/providers".into()), ("POST", "/v1/chat/completions".into()), ("POST", "/api/tunnel/enable".into()),
        ("POST", "/api/agent/threads/../../keys/send".into()), ("POST", "/api/agent/threads//send".into()),
    ] {
        assert!(!may(&method.parse().unwrap(), &route), "{method} {route}");
    }
}

#[test]
fn codes_are_drawn_whole() {
    let code = drawing("https://example.trycloudflare.com/remote#abc").unwrap();
    let (size, path) = (code.at("size").as_i64().unwrap(), code.at("path").text());
    // The corners of every code begin with seven dark parts.
    assert!(path.starts_with("M0 0h7v1h-7z") && path.contains(&format!("M{} 0h7v1h-7z", size - 7)));
    let code = qrcodegen::QrCode::encode_text("https://example.trycloudflare.com/remote#abc", qrcodegen::QrCodeEcc::Low).unwrap();
    let dark = (0..code.size()).flat_map(|y| (0..code.size()).map(move |x| (x, y))).filter(|(x, y)| code.get_module(*x, *y)).count();
    let drawn: usize = path.split('h').filter_map(|p| p.split('v').next()?.parse::<usize>().ok()).sum();
    assert_eq!(drawn, dark);
}
