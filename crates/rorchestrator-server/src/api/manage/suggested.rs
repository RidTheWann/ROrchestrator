//! `api/providers/suggested-models` (`filters.js`), `api/providers/kilo/free-models`
//! and the Nous lists (`open-sse/services/nous.js`).

use super::filled_param;
use crate::api::web::ssrf::fetch_public;
use crate::{json, json_error};
use axum::extract::RawQuery;
use axum::response::Response;
use http::StatusCode;
use jsval::{Js, JsMut, Value, env::now_ms, js_string, json, to_number, trim, type_of};
use rorchestrator_exec::http::{Request, fetch};
use std::cmp::Ordering;
use std::sync::{LazyLock, Mutex, PoisonError};
use std::time::Duration;

const FILTERS: [&str; 7] =
    ["openrouter-free", "opencode-free", "opencode-go", "mimo-free", "minimax-code", "airforce-free", "nous-free"];

fn descending(a: f64, b: f64) -> Ordering {
    b.partial_cmp(&a).unwrap_or(Ordering::Equal)
}

/// `FILTERS[kind]` of the list in an answer.
pub fn filter_answer(kind: &str, data: &Value) -> Vec<Value> {
    match [data.at("data"), data.at("models")].into_iter().find(|v| !v.is_null()).unwrap_or(data) {
        Value::Array(list) => filter(kind, list),
        one @ Value::Object(_) => filter(kind, std::slice::from_ref(one)),
        _ => Vec::new(),
    }
}

/// `FILTERS[kind](models)`
pub fn filter(kind: &str, models: &[Value]) -> Vec<Value> {
    let id = |m: &Value| m.get("id").cloned();
    let name = |m: &Value| Some(m.at("name")).filter(|n| n.truthy()).cloned().or_else(|| id(m));
    match kind {
        "openrouter-free" => {
            let free = |m: &&Value| {
                m.at("pricing").at("prompt").eq_str("0")
                    && m.at("pricing").at("completion").eq_str("0")
                    && to_number(m.at("context_length")) >= 200_000.0
            };
            let mut out: Vec<Value> = models
                .iter()
                .filter(free)
                .map(|m| {
                    jsval::obj([
                        ("id", id(m)),
                        ("name", m.get("name").cloned()),
                        ("contextLength", m.get("context_length").cloned()),
                    ])
                })
                .collect();
            out.sort_by(|a, b| descending(to_number(a.at("contextLength")), to_number(b.at("contextLength"))));
            out
        }
        // "big-pickle" is free without the suffix; the other one answers "Model is unavailable".
        "opencode-free" => models
            .iter()
            .filter(|m| m.at("id").text().ends_with("-free") || m.at("id").eq_str("big-pickle"))
            .filter(|m| !m.at("id").eq_str("deepseek-v4-flash-free"))
            .map(|m| json!({"id": m.at("id"), "name": m.at("id")}))
            .collect(),
        "opencode-go" => models
            .iter()
            .filter(|m| m.at("id").is_string())
            .map(|m| json!({"id": m.at("id"), "name": m.at("id")}))
            .collect(),
        "mimo-free" => models
            .iter()
            .filter(|m| m.at("id").text().starts_with("mimo") || m.at("name").text().to_lowercase().contains("mimo"))
            .map(|m| jsval::obj([("id", id(m)), ("name", name(m))]))
            .collect(),
        "minimax-code" => {
            let providers = models.first().unwrap_or(&Value::Null).at("providers").items();
            let own = providers.iter().find(|p| p.at("providerId").eq_str("minimax"));
            let listed = own.and_then(|p| p.at("config").at("models").as_object());
            let mut out: Vec<Value> = listed
                .into_iter()
                .flatten()
                .filter(|(id, m)| !trim(id).is_empty() && (m.is_object() || m.is_array()))
                .map(|(id, m)| {
                    let context = to_number(m.at("limit").get("context").unwrap_or(&json!("NaN")));
                    let name = jsval::or_else(m.at("name").clone(), || id.as_str().into());
                    let mut out = json!({"id": id, "name": name});
                    out.set_opt("contextLength", (context != 0.0 && !context.is_nan()).then(|| jsval::num(context)));
                    out
                })
                .collect();
            let size = |m: &Value| m.get("contextLength").map_or(0.0, to_number);
            out.sort_by(|a, b| descending(size(a), size(b)));
            out
        }
        "airforce-free" => {
            let mut out: Vec<Value> = models
                .iter()
                .filter(|m| m.at("tier").eq_str("free") || m.at("id").text().ends_with(":free"))
                .filter(|m| m.at("supports_chat") == &Value::Bool(true))
                .filter(|m| !m.at("media_type").truthy() || matches!(m.at("media_type").text(), "chat" | "text"))
                .map(|m| {
                    jsval::obj([
                        ("id", id(m)),
                        ("name", name(m)),
                        ("contextLength", m.get("context_length").cloned()),
                    ])
                })
                .collect();
            out.sort_by_cached_key(|m| collation_key(&js_string(m.at("id"))));
            out
        }
        "nous-free" => nous_free_models(models),
        _ => Vec::new(),
    }
}

/// Orders ASCII like `localeCompare`: punctuation, digits, then letters
/// without regard to case; of two equal words the lower case one comes first.
fn collation_key(s: &str) -> (Vec<u32>, Vec<bool>) {
    const PUNCTUATION: &str = "_-,;:!?.'\"()[]{}@*/\\&#%`^+<=>|~$";
    let weight = |c: char| match PUNCTUATION.find(c) {
        Some(i) => i as u32 + 1,
        None => 100 + c.to_lowercase().next().map_or(0, u32::from),
    };
    (s.chars().map(weight).collect(), s.chars().map(char::is_uppercase).collect())
}

fn positive_integer(v: &Value) -> Option<f64> {
    Some(to_number(v)).filter(|n| !v.is_null() && n.is_finite() && n.fract() == 0.0 && *n > 0.0)
}

fn context_length(m: &Value) -> Option<f64> {
    let own = m.at("context_length");
    positive_integer(if own.is_null() { m.at("top_provider").at("context_length") } else { own })
}

fn is_text_capable(m: &Value) -> bool {
    let out = m.at("architecture").at("output_modalities").items();
    out.is_empty() || out.iter().any(|x| x.eq_str("text"))
}

/// `normalizeNousModels`: the chat models, those of Nous itself first.
pub fn nous_models(models: &[Value]) -> Vec<Value> {
    let entry = |m: &Value| {
        let id = trim(m.at("id").text());
        if id.is_empty() {
            return None;
        }
        let mut out = json!({"id": id, "name": jsval::or_else(m.at("name").clone(), || id.into())});
        out.set_opt("contextLength", context_length(m).map(jsval::num));
        out.set_opt("maxOutputTokens", positive_integer(m.at("top_provider").at("max_completion_tokens")).map(jsval::num));
        out.set_opt("description", Some(m.at("description")).filter(|d| d.truthy()).cloned());
        Some(out)
    };
    let mut out: Vec<Value> = models.iter().filter(|m| is_text_capable(m)).filter_map(entry).collect();
    out.sort_by_key(|m| !m.at("id").text().starts_with("nousresearch/"));
    out
}

fn nous_free_models(models: &[Value]) -> Vec<Value> {
    let zero = |v: &Value| !v.is_null() && to_number(v) == 0.0;
    let free = |m: &&Value| {
        zero(m.at("pricing").at("prompt"))
            && zero(m.at("pricing").at("completion"))
            && context_length(m).is_some_and(|n| n >= 200_000.0)
    };
    let free: Vec<Value> = models.iter().filter(free).cloned().collect();
    let mut out = nous_models(&free);
    out.sort_by(|a, b| descending(to_number(a.at("contextLength")), to_number(b.at("contextLength"))));
    out
}

/// `getRawModels(payload)` of nous.js
pub fn nous_payload(data: &Value) -> &[Value] {
    if data.is_array() {
        return data.items();
    }
    ["data", "models", "results"].iter().map(|k| data.at(k)).find(|v| v.truthy()).map_or(&[], Js::items)
}

/// `GET /api/providers/suggested-models?url=&type=`. The address comes from the
/// request, so it must be a public one; the JS asks any.
pub async fn suggested(RawQuery(query): RawQuery) -> Response {
    let (url, kind) = (filled_param(&query, "url"), filled_param(&query, "type"));
    let (Some(url), Some(kind)) = (url, kind) else {
        return json_error(StatusCode::BAD_REQUEST, "Missing url or type");
    };
    if !FILTERS.contains(&kind.as_str()) {
        return json_error(StatusCode::BAD_REQUEST, "Unknown filter type");
    }
    let data = match fetch_public(Request::get(url, json!({})), "", 20).await {
        Ok(res) if res.ok() => res.json().await.unwrap_or_default(),
        _ => Value::Null,
    };
    json(StatusCode::OK, &json!({"data": filter_answer(&kind, &data)}))
}

const KILO_MODELS_URL: &str = "https://api.kilo.ai/api/gateway/models";
const KILO_TTL_MS: i64 = 60 * 60 * 1000;
static KILO: LazyLock<Mutex<Option<(i64, Vec<Value>)>>> = LazyLock::new(Mutex::default);

async fn kilo_models() -> Result<Vec<Value>, String> {
    let call = async {
        let headers = json!({"Accept": "application/json"});
        let res = fetch(Request::get(KILO_MODELS_URL, headers), &Value::Null).await.map_err(|e| e.message)?;
        if !res.ok() {
            return Err(format!("Kilo API returned {}", res.status));
        }
        res.json().await.ok_or_else(|| "Invalid JSON in the response".to_string())
    };
    let data = tokio::time::timeout(Duration::from_secs(10), call)
        .await
        .unwrap_or_else(|_| Err("The operation was aborted due to timeout".into()))?;
    let data = match data.at("data") {
        list @ Value::Array(_) => list,
        v if !v.truthy() => &Value::Null,
        v => return Err(format!("allModels.filter is not a function ({})", type_of(v))),
    };
    let entry = |m: &Value| {
        let mut out = jsval::obj([("id", m.get("id").cloned()), ("name", m.get("name").cloned())]);
        out.set("isFree", true);
        out.set("context_length", jsval::or(m.at("context_length"), &json!(0)).clone());
        out
    };
    Ok(data.items().iter().filter(|m| m.at("isFree") == &Value::Bool(true)).map(entry).collect())
}

/// `GET /api/providers/kilo/free-models`
pub async fn kilo_free_models() -> Response {
    let now = now_ms();
    let saved = KILO.lock().unwrap_or_else(PoisonError::into_inner).clone();
    if let Some((_, models)) = saved.as_ref().filter(|(at, _)| now - at < KILO_TTL_MS) {
        return json(StatusCode::OK, &json!({"models": models, "cached": true}));
    }
    match (kilo_models().await, saved) {
        (Ok(models), _) => {
            *KILO.lock().unwrap_or_else(PoisonError::into_inner) = Some((now, models.clone()));
            json(StatusCode::OK, &json!({"models": models, "cached": false}))
        }
        (Err(e), Some((_, models))) => json(StatusCode::OK, &json!({"models": models, "cached": true, "warning": e})),
        (Err(e), None) => {
            let body = json!({"models": [], "error": format!("Failed to fetch Kilo models: {e}")});
            json(StatusCode::BAD_GATEWAY, &body)
        }
    }
}
