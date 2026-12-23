//! One page fetched through a provider with one account
//! (`open-sse/handlers/fetch/index.js`).

use super::{clean_headers, in_time};
use crate::api::media::{Failure, text_or_json};
use jsval::{Js, JsMut, Value, env::now_ms, js_string, json, len16, or, parse_body, re, slice16, stringify, to_number, trim};
use rorchestrator_exec::http::{self, Request};
use rorchestrator_providers::data::provider_media;
use std::time::Duration;

/// `truncate(text, max)`; what is not text is passed on as it is.
fn truncate(text: &Value, max: &Value) -> Value {
    let limit = to_number(max);
    match text {
        Value::String(s) if max.truthy() && limit > 0.0 && len16(s) as f64 > limit => slice16(s, 0, Some(limit as i64)).into(),
        t if t.truthy() => t.clone(),
        _ => "".into(),
    }
}

/// `parseJinaTitle(text)`: the metadata line, else the first heading.
fn jina_title(text: &str) -> Option<String> {
    let found = re!(r"^\s*Title:\s*(.+)$", "mi").exec(text).or_else(|| re!(r"^\s*#\s+(.+)$", "m").exec(text))?;
    Some(trim(found.s(1)).to_string())
}

/// `handleFetchCore`. `body` is the client's.
pub async fn fetch(provider: &str, body: &Value, credentials: &Value) -> Result<Value, Failure> {
    let started = now_ms();
    let config = provider_media(provider).at("fetchConfig");
    let url = body.at("url").text();
    let default = Value::from("markdown");
    let format = or(body.at("format"), &default);
    let formats = config.at("formats").items();
    if !formats.is_empty() && !formats.contains(format) {
        // The format is not repeated: the cooldown rules read this text.
        let all: Vec<&str> = formats.iter().map(Value::text).collect();
        return Err(Failure::new(400, format!("Unsupported format for {provider}. Supported: {}", all.join(", "))));
    }

    let key = credentials.at("apiKey").text();
    let mut headers = json!({"content-type": "application/json"});
    match provider {
        "jina-reader" => headers.set("x-respond-with", format.clone()),
        "tinyfish" => headers.set("X-API-Key", key),
        "exa" if !key.is_empty() => headers.set("x-api-key", key),
        _ => {}
    }
    if !key.is_empty() && !matches!(provider, "tinyfish" | "exa") {
        headers.set("authorization", format!("Bearer {key}"));
    }
    let payload = match provider {
        "firecrawl" => json!({"url": url, "formats": [format]}),
        "jina-reader" | "ollama" => json!({"url": url}),
        "tavily" => json!({"urls": [url], "extract_depth": "basic", "format": format}),
        "exa" => json!({"ids": [url], "text": true}),
        "tinyfish" => json!({"urls": [url], "format": format}),
        _ => return Err(Failure::new(400, format!("Unsupported provider: {provider}"))),
    };
    let mut request = Request::post(config.at("baseUrl").text(), headers, stringify(&payload));
    clean_headers(&mut request);

    let sent = now_ms();
    let limit = Duration::from_millis(config.at("timeoutMs").as_u64().unwrap_or(15_000));
    let response = in_time(limit, http::fetch(request, &Value::Null)).await?;
    let latency = now_ms() - sent;
    let (status, ok) = (response.status, response.ok());
    let is_json = provider != "jina-reader" && response.header("content-type").unwrap_or("").contains("application/json");
    let (data, text) = if is_json {
        (parse_body(&response.bytes().await.unwrap_or_default()).unwrap_or_default(), String::new())
    } else {
        (Value::Null, response.text().await.map_err(|e| Failure::new(502, e))?)
    };

    if !ok {
        let excerpt = Value::from(slice16(&text, 0, Some(500)));
        let (label, error) = match provider {
            "firecrawl" => ("Firecrawl", data.at("error")),
            "jina-reader" => ("Jina", &excerpt),
            "tavily" => ("Tavily", data.at("error")),
            "exa" => ("Exa", data.at("error")),
            "ollama" => ("Ollama", or(or(data.at("error"), data.at("message")), &excerpt)),
            _ => ("TinyFish", data.at("error").at("message")),
        };
        let message = if error.truthy() { text_or_json(error) } else { format!("{label} error: {status}") };
        return Err(Failure::new(status, message));
    }
    let first = data.at("results").nth(0);
    let (title, content) = match provider {
        "firecrawl" => (data.at("data").at("metadata").at("title").clone(), data.at("data").at(format.text())),
        "jina-reader" => (jina_title(&text).into(), &text.into()),
        "tavily" => (Value::Null, first.at("raw_content")),
        "exa" => (first.at("title").clone(), first.at("text")),
        "ollama" => {
            if !data.at("content").is_string() {
                return Err(Failure::new(502, "Ollama returned an empty or invalid web fetch response"));
            }
            (data.at("title").clone(), data.at("content"))
        }
        // tinyfish
        _ => {
            let failure = data.at("errors").nth(0);
            if failure.truthy() {
                let status = failure.at("status").as_u64().and_then(|s| u16::try_from(s).ok()).filter(|s| (200..600).contains(s));
                let reason = if failure.at("error").truthy() { js_string(failure.at("error")) } else { "unknown error".into() };
                return Err(Failure::new(status.unwrap_or(502), format!("TinyFish fetch failed: {reason}")));
            }
            if !first.at("text").is_string() {
                return Err(Failure::new(502, "TinyFish returned no extractable content"));
            }
            (first.at("title").clone(), first.at("text"))
        }
    };

    let content = truncate(content, body.at("max_characters"));
    let mut page = json!({"format": format, "text": content});
    page.set_opt("length", match &content {
        Value::String(s) => Some(len16(s).into()),
        Value::Array(a) => Some(a.len().into()),
        _ => None,
    });
    let mut metadata = json!({"author": null, "published_at": null, "language": null});
    if provider == "tinyfish" {
        for (key, from) in [("author", "author"), ("published_at", "published_date"), ("language", "language")] {
            metadata.set(key, or(first.at(from), &Value::Null).clone());
        }
    }
    let mut out = json!({
        "provider": provider,
        "url": url,
        "title": or(&title, &Value::Null),
        "content": page,
        "metadata": metadata,
        "usage": {"fetch_cost_usd": config.at("costPerQuery")},
        "metrics": {"response_time_ms": now_ms() - started, "upstream_latency_ms": latency},
    });
    let links = match provider {
        "ollama" => data.at("links"),
        "tinyfish" => first.at("links"),
        _ => &Value::Null,
    };
    if links.is_array() {
        out.set("links", links.clone());
    }
    Ok(out)
}
