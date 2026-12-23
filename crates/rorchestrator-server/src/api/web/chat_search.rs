//! Search backed by a chat model.

use crate::api::media::{Failure, key, text_or_json};
use crate::chat::log;
use jsval::{Js, JsMut, Value, date, env::now_ms, json, or, parse, parse_body, re, stringify, trim};
use rorchestrator_exec::http::{self, Request};
use rorchestrator_providers::data::provider_media;
use std::time::Duration;
use tokio::time::timeout;

const TIMEOUT: Duration = Duration::from_secs(15);
const DEFAULT_MAX_RESULTS: usize = 10;

/// Characters around the words that a page supports, for its excerpt.
const CONTEXT: (f64, f64) = (150.0, 250.0);

pub struct Answer {
    pub text: Value,
    /// `{url, title, snippet, content}`, not yet cut to the limit.
    pub citations: Vec<Value>,
    pub tokens: Value,
}

fn build_body(provider: &str, query: &str, model: &str) -> Value {
    let messages = json!([{"role": "user", "content": query}]);
    match provider {
        "gemini" => json!({
            "contents": [{"role": "user", "parts": [{"text": query}]}],
            "tools": [{"google_search": {}}],
        }),
        "xai" => json!({"model": model, "input": messages, "tools": [{"type": "web_search"}]}),
        "kimi" => json!({
            "model": model, "messages": messages,
            "tools": [{"type": "builtin_function", "function": {"name": "$web_search"}}],
        }),
        "minimax" => json!({"model": model, "messages": messages, "tools": [{"type": "web_search"}]}),
        "perplexity-agent" => json!({"model": model, "input": query, "tools": [{"type": "web_search"}]}),
        // perplexity
        _ => json!({"model": model, "messages": messages}),
    }
}

/// `normalizeCitation(c)`: a bare URL or an object with one.
fn citation(c: &Value) -> Option<Value> {
    match c {
        Value::String(s) if !s.is_empty() => Some(json!({"url": s})),
        c => c.at("url").truthy().then(|| c.clone()),
    }
}

/// Search hits inside a tool call or an answer; those without a link are dropped.
fn hits(list: &Value, summary: bool) -> Vec<Value> {
    let hit = |it: &Value| {
        let url = or(it.at("url"), it.at("link"));
        let snippet = if summary { or(it.at("snippet"), it.at("summary")) } else { it.at("snippet") };
        url.truthy().then(|| json!({"url": url, "title": it.at("title"), "snippet": snippet}))
    };
    list.items().iter().filter_map(hit).collect()
}

/// Hits in the arguments of the answer's tool calls, under the first of `keys`.
fn tool_call_hits(message: &Value, keys: &[&str], summary: bool) -> Vec<Value> {
    let mut out = Vec::new();
    for call in message.at("tool_calls").items() {
        let parsed = match call.at("function").at("arguments") {
            Value::String(s) => parse(s).unwrap_or_default(),
            other => other.clone(),
        };
        if let Some(list) = keys.iter().map(|k| parsed.at(k)).find(|l| l.truthy()) {
            out.extend(hits(list, summary));
        }
    }
    out
}

/// The `output[]` of a Responses API answer.
fn from_output(data: &Value, with_results: bool) -> (String, Vec<Value>) {
    let (mut text, mut found) = (String::new(), Vec::new());
    for item in data.at("output").items() {
        for part in item.at("content").items() {
            text.push_str(part.at("text").text());
            for a in part.at("annotations").items() {
                found.extend(citation(if a.at("url").truthy() { a } else { a.at("url_citation") }));
            }
        }
        if with_results {
            found.extend(hits(item.at("results"), false));
        }
    }
    if found.is_empty() {
        found = data.at("citations").items().iter().filter_map(citation).collect();
    }
    (text, found)
}

/// The search of Antigravity, without the client name that its IDE sends.
pub fn antigravity_body(query: &str, model: &str, credentials: &Value) -> Value {
    json!({
        "project": or(credentials.at("projectId"), credentials.at("providerSpecificData").at("projectId")),
        "model": model,
        "requestType": "search",
        "request": {
            "contents": [{"role": "user", "parts": [{"text": query}]}],
            "tools": [{"googleSearch": {}}],
            "generationConfig": {"temperature": 1, "maxOutputTokens": 8192},
        },
    })
}

/// `expandSegment(text, segment)`: the sentences around a segment. Positions count UTF-16 units.
fn expand(text: &str, segment: &Value) -> String {
    let whole = |key: &str| segment.at(key).as_f64().filter(|n| n.fract() == 0.0);
    let (Some(start), Some(end)) = (whole("startIndex"), whole("endIndex")) else { return String::new() };
    let units: Vec<u16> = text.encode_utf16().collect();
    let length = units.len() as f64;
    let (start, end) = ((start - CONTEXT.0).max(0.0), (end + CONTEXT.1).min(length));
    let from = start.min(length) as usize;
    // A negative end counts from the back, as in `slice`.
    let to = if end < 0.0 { (length + end).max(0.0) } else { end } as usize;
    let mut out = trim(&String::from_utf16_lossy(&units[from..to.max(from)])).to_string();
    // The window may have cut a word at either edge.
    if start > 0.0 {
        out = format!("...{}", re!(r"^\S+").sub(&out, ""));
    }
    if end < length {
        out = format!("{}...", re!(r"\S+$").sub(&out, ""));
    }
    trim(&out).to_string()
}

/// Every page once, with the words of the answer that it supports.
pub fn antigravity_answer(data: &Value) -> Answer {
    #[derive(Default)]
    struct Source<'a> {
        url: &'a str,
        title: &'a str,
        snippets: Vec<String>,
        contexts: Vec<String>,
    }
    let data = or(data.at("response"), data);
    let candidate = data.at("candidates").nth(0);
    let text: String = candidate.at("content").at("parts").items().iter().map(|p| p.at("text").text()).collect();
    let grounding = candidate.at("groundingMetadata");
    let mut sources: Vec<Source> = Vec::new();
    let mut by_index = Vec::new();
    for web in grounding.at("groundingChunks").items().iter().map(|c| c.at("web")) {
        let url = or(web.at("uri"), web.at("url")).text();
        let known = sources.iter().position(|s| s.url == url);
        by_index.push(if url.is_empty() { None } else { known.or(Some(sources.len())) });
        if known.is_none() && !url.is_empty() {
            sources.push(Source { url, title: web.at("title").text(), ..Default::default() });
        }
    }
    for support in grounding.at("groundingSupports").items() {
        let words = support.at("segment").at("text").text().to_string();
        let around = Some(expand(&text, support.at("segment"))).filter(|s| !s.is_empty()).unwrap_or_else(|| words.clone());
        for index in support.at("groundingChunkIndices").items() {
            let Some(source) = index.as_u64().and_then(|i| *by_index.get(i as usize)?).map(|i| &mut sources[i]) else { continue };
            for (piece, list) in [(&words, &mut source.snippets), (&around, &mut source.contexts)] {
                if !piece.is_empty() && !list.contains(piece) {
                    list.push(piece.clone());
                }
            }
        }
    }
    let citations = sources.iter().map(|s| {
        let joined = |list: &[String], between: &str, other: &str| {
            let all = list.join(between);
            if trim(&all).is_empty() { other.to_string() } else { trim(&all).to_string() }
        };
        let snippet = joined(&s.snippets, " | ", s.title);
        let content = joined(&s.contexts, "\n\n", &snippet);
        json!({"url": s.url, "title": s.title, "snippet": snippet, "content": content})
    });
    let tokens = or(data.at("usageMetadata").at("totalTokenCount"), &json!(0)).clone();
    Answer { citations: citations.collect(), text: text.into(), tokens }
}

fn extract_answer(provider: &str, data: &Value) -> Answer {
    let message = data.at("choices").nth(0).at("message");
    let tokens = data.at("usage").at("total_tokens").clone();
    match provider {
        "gemini" => {
            let candidate = data.at("candidates").nth(0);
            let parts = candidate.at("content").at("parts").items();
            let chunks = candidate.at("groundingMetadata").at("groundingChunks").items();
            let web = |c: &Value| {
                let url = or(c.at("web").at("uri"), c.at("web").at("url"));
                url.truthy().then(|| json!({"url": url, "title": c.at("web").at("title")}))
            };
            Answer {
                text: parts.iter().map(|p| p.at("text").text()).collect::<String>().into(),
                citations: chunks.iter().filter_map(web).collect(),
                tokens: data.at("usageMetadata").at("totalTokenCount").clone(),
            }
        }
        "xai" | "perplexity-agent" => {
            let (text, citations) = from_output(data, provider == "perplexity-agent");
            Answer { text: text.into(), citations, tokens }
        }
        "kimi" => {
            let citations = tool_call_hits(message, &["search_results", "results", "references"], true);
            Answer { text: message.at("content").clone(), citations, tokens }
        }
        "minimax" => {
            let mut citations = hits(data.at("web_search_results"), true);
            if citations.is_empty() {
                citations = tool_call_hits(message, &["results", "search_results"], false);
            }
            Answer { text: message.at("content").clone(), citations, tokens }
        }
        // perplexity
        _ => Answer {
            text: message.at("content").clone(),
            citations: data.at("citations").items().iter().filter_map(citation).collect(),
            tokens,
        },
    }
}

/// `handleChatSearch`
pub async fn chat_search(provider: &str, query: &str, max_results: &Value, credentials: &Value) -> Result<Value, Failure> {
    let started = now_ms();
    // OpenAI's registry entry has no endpoint: its search always fails, as in the JS.
    if !matches!(provider, "antigravity" | "gemini" | "openai" | "xai" | "kimi" | "minimax" | "perplexity" | "perplexity-agent") {
        return Err(Failure::new(400, format!("Unsupported chat-search provider: {provider}")));
    }
    let Some(token) = key(credentials) else {
        return Err(Failure::new(401, "Missing credentials (apiKey or accessToken)"));
    };
    let limit = max_results.as_f64().filter(|n| *n > 0.0).map_or(DEFAULT_MAX_RESULTS, |n| n as usize);
    let config = provider_media(provider).at("searchViaChat");
    let model = config.at("defaultModel").text();
    let url = config.at("endpoint").text().replacen("{model}", model, 1);
    let headers = if provider == "gemini" {
        json!({"Content-Type": "application/json", "x-goog-api-key": token})
    } else {
        json!({"Content-Type": "application/json", "Authorization": format!("Bearer {token}")})
    };
    let proxy = crate::chat::handler::proxy_options(credentials);
    let request = if provider == "antigravity" {
        if !rorchestrator_exec::runs_here(provider, model, credentials) {
            return Err(Failure::new(401, "Antigravity account has no projectId — reconnect the account"));
        }
        let body = antigravity_body(query, model, credentials);
        let auth = json!({"Content-Type":"application/json","Authorization":format!("Bearer {}",credentials.at("accessToken").text())});
        Request::post(url,auth,stringify(&body))
    } else {
        Request::post(url,headers,stringify(&build_body(provider,query,model)))
    };
    let response = match timeout(TIMEOUT, http::fetch(request, &proxy)).await {
        Err(_) => return Err(Failure::new(504, "Upstream timeout")),
        Ok(Err(e)) => return Err(Failure::new(502, format!("Network error: {e}"))),
        Ok(Ok(r)) => r,
    };
    let latency = now_ms() - started;
    let (status, ok) = (response.status, response.ok());
    let Some(data) = parse_body(&response.bytes().await.unwrap_or_default()) else {
        return Err(Failure::new(502, format!("Invalid upstream response (status {status})")));
    };
    if !ok {
        log::warn("SEARCH", &format!("[chatSearch] upstream error provider={provider} status={status}"));
        let found = [data.at("error").at("message"), data.at("error"), data.at("message")];
        let message = found.into_iter().find(|m| m.truthy());
        return Err(Failure::new(status, message.map_or_else(|| format!("Upstream HTTP {status}"), text_or_json)));
    }

    let answer = if provider == "antigravity" {
        antigravity_answer(&data)
    } else {
        extract_answer(provider, &data)
    };
    let now = date::now_iso();
    let text = |v: &Value| if v.truthy() { v.clone() } else { "".into() };
    let mut results = Vec::new();
    for (i, c) in answer.citations.iter().take(limit).enumerate() {
        let mut r = json!({"title": text(c.at("title")), "url": c.at("url"), "snippet": text(c.at("snippet")), "position": i + 1});
        for k in ["score", "published_at", "favicon_url"] {
            r.set(k, Value::Null);
        }
        r.set("content", or(c.at("content"), &Value::Null).clone());
        r.set("metadata", json!({}));
        r.set("citation", json!({"provider": provider, "retrieved_at": now, "rank": i + 1}));
        r.set("provider_raw", Value::Null);
        results.push(r);
    }
    Ok(json!({
        "provider": provider,
        "query": query,
        "results": results,
        "answer": {"source": provider, "text": text(&answer.text), "model": model},
        "usage": {"queries_used": 1, "search_cost_usd": 0, "llm_tokens": or(&answer.tokens, &json!(0))},
        "metrics": {
            "response_time_ms": now_ms() - started, "upstream_latency_ms": latency, "total_results_available": null,
        },
        "errors": [],
    }))
}
