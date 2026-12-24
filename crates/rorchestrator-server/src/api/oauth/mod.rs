//! Account login and import routes.

mod callback;
mod chatgpt;
mod codes;
mod cursor;
mod devices;
mod direct;
mod flow;
mod glm;
mod google_ai_plan;
mod iflow_cookie;
mod imports;
mod js;
mod kiro;
mod lease;
mod mimo;
mod mimo_login;
mod route;
mod zed;

use axum::Router;
use axum::extract::DefaultBodyLimit;
use axum::routing::{get, post};
use jsval::{Js, JsMut, Value, date, env, js_string, json, obj, to_number};
use rorchestrator_exec::http::{ExecError, Request, Response, fetch};
use std::time::Duration;

const JSON: &str = "application/json";
const FORM: &str = "application/x-www-form-urlencoded";

pub(crate) fn has_login(provider: &str) -> bool {
    provider == "xiaomi-mimo" || flow::is_device_flow(provider).is_ok()
}

pub(crate) fn supports_token(provider: &str) -> bool {
    matches!(
        provider,
        "kiro"
            | "antigravity"
            | "claude"
            | "codebuddy-cn"
            | "codebuddy-intl"
            | "grok-cli"
            | "google-ai-plan"
    )
}

/// Whether the answer of the browser goes to an address of its own, not to the dashboard.
pub(crate) fn listens(provider: &str) -> bool {
    route::listening(provider).is_some()
}

pub(crate) fn device_login(provider: &str) -> bool {
    flow::is_device_flow(provider).unwrap_or(false)
}

pub fn routes() -> Router {
    Router::new()
        .route(
            "/api/oauth/{provider}/{action}",
            get(route::get).post(route::post),
        )
        .route("/api/oauth/import-access/{provider}", post(imports::access))
        .route("/api/oauth/codex/bulk-import", post(imports::codex_bulk))
        .route("/api/oauth/codex/import-token", post(imports::codex_token))
        .route("/api/oauth/grok-cli/bulk-import", post(imports::grok_bulk))
        .route("/api/oauth/gitlab/pat", post(imports::gitlab_pat))
        .route(
            "/api/oauth/commandcode/auto-import",
            get(imports::commandcode),
        )
        .route("/api/oauth/zed/auto-import", get(zed::auto_import))
        .route("/api/oauth/zed/import", post(zed::import))
        .route("/api/oauth/xiaomi-mimo/api-key", post(mimo::api_key))
        .route("/api/oauth/xiaomi-mimo/auto-import", get(mimo::auto_import))
        .route("/api/oauth/xiaomi-mimo/login/start", post(mimo_login::start))
        .route("/api/oauth/xiaomi-mimo/login/status", get(mimo_login::status))
        .route("/api/oauth/cursor/import", get(cursor::instructions).post(cursor::import))
        .route("/api/oauth/cursor/auto-import", get(cursor::auto_import))
        .route("/api/oauth/kiro/import", post(kiro::import))
        .route("/api/oauth/kiro/auto-import", get(kiro::auto_import))
        .route("/api/oauth/kiro/api-key", post(kiro::api_key))
        .route("/api/oauth/kiro/import-cli-proxy", post(kiro::import_cli_proxy))
        .route("/api/oauth/iflow/cookie", post(iflow_cookie::import))
        .layer(DefaultBodyLimit::max(*crate::MAX_BODY))
}

pub(crate) use mimo::with_session as with_mimo_session;

/// A thrown `Error`: its message, and the `code` some callers look at.
#[derive(Debug, Clone)]
struct Fail {
    message: String,
    code: &'static str,
}

type Result<T> = std::result::Result<T, Fail>;

impl From<String> for Fail {
    fn from(message: String) -> Self {
        Fail { message, code: "" }
    }
}

impl From<&str> for Fail {
    fn from(message: &str) -> Self {
        message.to_string().into()
    }
}

impl From<ExecError> for Fail {
    fn from(e: ExecError) -> Self {
        e.message.into()
    }
}

impl From<rorchestrator_db::Error> for Fail {
    fn from(e: rorchestrator_db::Error) -> Self {
        e.to_string().into()
    }
}

/// An object literal. On a stored account a member that JavaScript holds as
/// `undefined` removes the old value, so those names are kept.
struct Literal {
    set: Value,
    undefined: Vec<&'static str>,
}

fn literal<const N: usize>(pairs: [(&'static str, Option<Value>); N]) -> Literal {
    let undefined = pairs
        .iter()
        .filter(|(_, v)| v.is_none())
        .map(|(k, _)| *k)
        .collect();
    Literal {
        set: obj(pairs),
        undefined,
    }
}

/// What a provider's `mapTokens` returns.
struct Tokens {
    account: Literal,
    /// `providerSpecificData`
    extra: Option<Literal>,
}

/// The members of a new or renewed connection.
fn connection_data(provider: &str, auth_type: &str, tokens: &Tokens) -> Result<Value> {
    let mut data = json!({"provider": provider, "authType": auth_type});
    assign(&mut data, &tokens.account.set);
    if let Some(extra) = &tokens.extra {
        data.set("providerSpecificData", extra.set.clone());
    }
    data.set("expiresAt", expiry(tokens.account.set.at("expiresIn"))?);
    data.set("testStatus", "active");
    Ok(data)
}

fn create(data: &Value, tokens: &Tokens) -> Result<Value> {
    Ok(rorchestrator_db::connections::create_provider_connection_with(
        data,
        &tokens.account.undefined,
    )?)
}

/// `saveOAuthConnection`: a reconnect renews the stored account in place, so
/// its id, name, priority and settings survive.
fn save(provider: &str, data: &Value, tokens: &Tokens, reconnect: &Value) -> Result<Value> {
    if !reconnect.truthy() {
        return create(data, tokens);
    }
    let gone = || Fail {
        message: "Connection to reconnect not found for this provider".into(),
        code: "RECONNECT_NOT_FOUND",
    };
    let existing = rorchestrator_db::connections::get_provider_connection_by_id(&js_string(reconnect))?
        .filter(|c| c.at("provider").eq_str(provider))
        .ok_or_else(gone)?;
    let patch = renewal(&existing, data, tokens);
    rorchestrator_db::connections::update_provider_connection(existing.at("id").text(), &patch)?
        .ok_or_else(gone)
}

/// The fresh tokens without empty values, which must not blank the stored ones.
fn renewal(existing: &Value, data: &Value, tokens: &Tokens) -> Value {
    let mut patch = json!({});
    for (k, v) in data.as_object().into_iter().flatten() {
        let kept = matches!(
            k.as_str(),
            "name" | "priority" | "isActive" | "providerSpecificData" | "expiresAt"
        );
        if !kept && !v.is_null() {
            patch.set(k, v.clone());
        }
    }
    patch.set("expiresAt", data.at("expiresAt").clone());
    if let Some(extra) = &tokens.extra {
        let mut merged = json!({});
        assign(&mut merged, existing.at("providerSpecificData"));
        assign(&mut merged, &extra.set);
        for k in &extra.undefined {
            merged.del(k);
        }
        patch.set("providerSpecificData", merged);
    }
    patch
}

/// `Object.assign(target, source)`
fn assign(target: &mut Value, source: &Value) {
    for (k, v) in source.as_object().into_iter().flatten() {
        target.set(k, v.clone());
    }
}

/// The parts of a connection the dashboard gets back.
fn summary(c: &Value) -> Value {
    obj(["id", "provider", "email", "displayName"].map(|k| (k, c.get(k).cloned())))
}

/// `expiresIn ? new Date(Date.now() + expiresIn * 1000).toISOString() : null`
fn expiry(expires_in: &Value) -> Result<Value> {
    if !expires_in.truthy() {
        return Ok(Value::Null);
    }
    let ms = env::now_ms() as f64 + to_number(expires_in) * 1000.0;
    if ms.is_nan() || ms.abs() > 8.64e15 {
        return Err("Invalid time value".into());
    }
    Ok(date::iso(ms as i64).into())
}

async fn call(request: Request) -> Result<Response> {
    Ok(fetch(request, &Value::Null).await?)
}

/// `signal: AbortSignal.timeout(ms)`, over the request and what reads its answer.
async fn within<T>(secs: u64, work: impl Future<Output = Result<T>>) -> Result<T> {
    tokio::time::timeout(Duration::from_secs(secs), work)
        .await
        .unwrap_or_else(|_| Err("The operation was aborted due to timeout".into()))
}

/// `await response.json()`
async fn any_json(response: Response) -> Result<Value> {
    let bytes = response.bytes().await?;
    jsval::parse_body(&bytes).ok_or_else(|| crate::api::web::parse_error(&bytes).into())
}

/// The same, when its member `reads` is used next.
async fn answer(response: Response, reads: &str) -> Result<Value> {
    object(any_json(response).await?, reads)
}

/// Reading a member of `null` throws.
fn object(v: Value, reads: &str) -> Result<Value> {
    if v.is_null() {
        Err(null_read(reads))
    } else {
        Ok(v)
    }
}

fn null_read(member: &str) -> Fail {
    format!("Cannot read properties of null (reading '{member}')").into()
}

/// `a || b`, where either may be `undefined`.
fn either(a: Option<&Value>, b: Option<&Value>) -> Option<Value> {
    a.filter(|v| v.truthy()).or(b).cloned()
}

/// `v || null`
fn or_null(v: &Value) -> Value {
    if v.truthy() { v.clone() } else { Value::Null }
}

/// `v || undefined`
fn filled(v: &Value) -> Option<Value> {
    v.truthy().then(|| v.clone())
}

/// `${v}` of a member that may be `undefined`.
fn shown(v: Option<&Value>) -> String {
    v.map_or("undefined".into(), js_string)
}

/// A string with something in it besides white space, trimmed.
fn word(v: &Value) -> Option<&str> {
    Some(jsval::trim(v.text())).filter(|s| !s.is_empty())
}

/// `Buffer.from(s, "base64")`: either alphabet, stray characters skipped, up to `=`.
fn from_base64(s: &str) -> Vec<u8> {
    let (mut out, mut acc, mut bits) = (Vec::new(), 0u32, 0);
    for c in s.bytes() {
        let v = match c {
            b'A'..=b'Z' => c - b'A',
            b'a'..=b'z' => c - b'a' + 26,
            b'0'..=b'9' => c - b'0' + 52,
            b'+' | b'-' => 62,
            b'/' | b'_' => 63,
            b'=' => break,
            _ => continue,
        };
        acc = acc << 6 | u32::from(v);
        bits += 6;
        if bits >= 8 {
            bits -= 8;
            out.push((acc >> bits) as u8);
        }
    }
    out
}

/// `decodeJwtPayload`: unverified, as it comes from the user's own login.
fn jwt_payload(jwt: &Value) -> Option<Value> {
    let parts: Vec<&str> = jwt.text().split('.').collect();
    let [_, payload, _] = parts[..] else {
        return None;
    };
    jsval::parse(&String::from_utf8_lossy(&from_base64(payload)))
}

/// `extractEmailFromAccessToken`, `decodeXaiIdTokenEmail`
fn jwt_email(jwt: &Value) -> Option<Value> {
    let claims = jwt_payload(jwt)?;
    ["email", "preferred_username", "sub"]
        .iter()
        .find_map(|k| filled(claims.at(k)))
}

/// `extractCodexAccountInfo`
#[derive(Default)]
struct CodexAccount {
    email: Option<Value>,
    account_id: Option<Value>,
    plan: Option<Value>,
}

fn codex_account(token: &Value) -> CodexAccount {
    let Some(claims) = jwt_payload(token) else {
        return CodexAccount::default();
    };
    let auth = claims.at("https://api.openai.com/auth");
    CodexAccount {
        email: claims.get("email").cloned(),
        account_id: either(auth.get("chatgpt_account_id"), claims.get("account_id")),
        plan: either(auth.get("chatgpt_plan_type"), claims.get("plan_type")),
    }
}
