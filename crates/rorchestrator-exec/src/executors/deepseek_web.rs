//! DeepSeekWebExecutor — chat.deepseek.com web API (`open-sse/executors/deepseek-web.js`).

use super::web::{Chunks, Failed, answer, completion, new_id};
use super::web_tools::{
    build_tool_conversation_prompt, has_malformed_deepseek_tool_intent,
    has_malformed_deepseek_tool_markup, parse_deepseek_tool_calls, serialize_deepseek_tool_prompt,
};
use super::{ExecRequest, ExecResponse};
use crate::deepseek_pow::solve_deepseek_pow_async;
use crate::http::{Request, Response, fetch};
use base64::Engine;
use base64::engine::general_purpose::STANDARD;
use futures_util::StreamExt;
use jsval::{Js, JsMut, Value, env, json, re, stringify, to_bytes};
use std::collections::HashMap;
use std::sync::{LazyLock, Mutex};
use std::time::Duration;

pub const DEEPSEEK_WEB_BASE: &str = "https://chat.deepseek.com";
const DEEPSEEK_API_BASE: &str = "https://chat.deepseek.com/api";
const COMPLETION_URL: &str = "https://chat.deepseek.com/api/v0/chat/completion";
const CACHE_MAX: usize = 100;
const DEFAULT_AUTO_HISTORY_WINDOW: usize = 20;
const FINISHED_DRAIN_MS: u64 = 750;

static TOKEN_CACHE: LazyLock<Mutex<HashMap<String, (String, i64)>>> = LazyLock::new(Default::default);
static SESSION_CACHE: LazyLock<Mutex<HashMap<String, String>>> = LazyLock::new(Default::default);

fn evict_oldest<V>(map: &mut HashMap<String, V>) {
    if map.len() >= CACHE_MAX
        && let Some(first) = map.keys().next().cloned()
    {
        map.remove(&first);
    }
}

fn cache_get<V: Clone>(cache: &Mutex<HashMap<String, V>>, key: &str) -> Option<V> {
    cache.lock().unwrap_or_else(|e| e.into_inner()).get(key).cloned()
}

fn cache_insert<V>(cache: &Mutex<HashMap<String, V>>, key: String, val: V) {
    let mut map = cache.lock().unwrap_or_else(|e| e.into_inner());
    evict_oldest(&mut map);
    map.insert(key, val);
}

fn cache_remove<V>(cache: &Mutex<HashMap<String, V>>, key: &str) {
    cache.lock().unwrap_or_else(|e| e.into_inner()).remove(key);
}

fn fake_headers() -> Value {
    json!({
        "Accept": "*/*",
        "Accept-Language": "en-US,en;q=0.9",
        "Origin": DEEPSEEK_WEB_BASE,
        "Referer": "https://chat.deepseek.com/",
        "User-Agent": "Mozilla/5.0 (Macintosh; Intel Mac OS X 10_15_7) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/149.0.0.0 Safari/537.36",
        "X-Client-Bundle-Id": "com.deepseek.chat",
        "X-Client-Locale": "en-US",
        "X-Client-Platform": "web",
        "X-Client-Version": "2.0.0",
    })
}

pub fn extract_user_token(credentials: &Value) -> Option<String> {
    let raw = credentials.at("apiKey").non_empty().or_else(|| credentials.at("accessToken").non_empty())?;
    if let Some(parsed) = jsval::parse(raw)
        && let Some(v) = parsed.at("value").non_empty()
    {
        return Some(v.to_string());
    }
    Some(raw.to_string())
}

fn is_thinking_model(model: &str) -> bool {
    let m = model.to_ascii_lowercase();
    m.contains("think") || m.contains("r1") || m.contains("reason")
}

fn is_search_model(model: &str) -> bool {
    let m = model.to_ascii_lowercase();
    m.contains("search") || m.contains("fold")
}

fn format_stream_content(raw: &str, model: &str) -> String {
    let cleaned = raw.replace("FINISHED", "");
    let text = re!(r"^(SEARCH|WEB_SEARCH|SEARCHING)\s*", "i").sub(&cleaned, "");
    if !is_search_model(model) {
        return text;
    }
    if model.to_ascii_lowercase().contains("search-silent") {
        re!(r"\[citation:(\d+)\]", "g").sub(&text, "")
    } else {
        re!(r"\[citation:(\d+)\]", "g").sub(&text, "[$1]")
    }
}

fn append_search_citations(results: &[Value], model: &str) -> String {
    if results.is_empty() || model.to_ascii_lowercase().contains("search-silent") {
        return String::new();
    }
    let mut items: Vec<(i64, String, String)> = results
        .iter()
        .filter_map(|r| {
            let idx = r.at("cite_index").as_i64()?;
            if idx == 0 { return None; }
            Some((idx, r.at("title").text().into(), r.at("url").text().into()))
        })
        .collect();
    items.sort_by_key(|(i, _, _)| *i);
    items.into_iter().map(|(i, t, u)| format!("[{i}]: [{t}]({u})")).collect::<Vec<_>>().join("\n")
}

fn generate_fake_cookie() -> String {
    let ts = env::now_ms();
    let h: String = env::random_bytes(9).iter().map(|b| format!("{b:02x}")).collect();
    let u1 = env::uuid();
    let u2 = env::uuid();
    format!("intercom-HWWAFSESTIME={ts}; HWWAFSESID={h}; Hm_lvt_{u1}={}; _frid={u2}", ts / 1000)
}

pub fn messages_to_prompt(messages: &[Value], history_window: usize) -> String {
    if messages.is_empty() { return String::new(); }
    let mut system_parts = Vec::new();
    let mut conversation: Vec<(&str, String)> = Vec::new();
    let mut call_names: HashMap<String, String> = HashMap::new();
    let mut last_user = String::new();
    for m in messages {
        let text = match m.at("content") {
            Value::String(s) => s.trim().to_string(),
            Value::Array(arr) => arr.iter().filter(|i| i.at("type").eq_str("text")).map(|i| i.at("text").text()).collect::<Vec<_>>().join("\n").trim().to_string(),
            _ => String::new(),
        };
        match m.at("role").text() {
            "system" => if !text.is_empty() { system_parts.push(text); },
            role @ ("user" | "assistant") => {
                if !text.is_empty() { conversation.push((role, text.clone())); }
                if role == "user" { last_user = text; }
                for c in m.at("tool_calls").items() {
                    if let (Some(id), Some(name)) = (c.at("id").non_empty(), c.at("function").at("name").non_empty()) {
                        call_names.insert(id.into(), name.into());
                    }
                }
            }
            "tool" if !text.is_empty() => {
                let name = call_names.get(m.at("tool_call_id").text()).map(String::as_str).or_else(|| m.at("name").non_empty()).unwrap_or("tool");
                conversation.push(("tool", format!("({name}) {text}")));
            }
            _ => {}
        }
    }
    let mut parts = Vec::new();
    if !system_parts.is_empty() { parts.push(system_parts.join("\n\n")); }
    let eff = if history_window > 0 { history_window } else if conversation.len() > 1 { DEFAULT_AUTO_HISTORY_WINDOW } else { 0 };
    if eff > 0 && conversation.len() > 1 {
        let start = conversation.len().saturating_sub(eff);
        let transcript = conversation[start..].iter().map(|(r, t)| match *r {
            "assistant" => format!("Assistant: {t}"),
            "tool" => format!("Tool result {t}"),
            _ => format!("User: {t}"),
        }).collect::<Vec<_>>().join("\n\n");
        parts.push(transcript);
    } else if !last_user.is_empty() {
        parts.push(last_user);
    }
    re!(r"!\[.*?\]\(.*?\)", "g").sub(&parts.join("\n\n"), "")
}

pub async fn acquire_access_token(user_token: &str) -> Result<String, Failed> {
    let now = env::now_secs();
    if let Some((tok, exp)) = cache_get(&TOKEN_CACHE, user_token)
        && exp > now
    {
        return Ok(tok);
    }
    let mut headers = fake_headers();
    headers.set("Authorization", format!("Bearer {user_token}"));
    let res = fetch(Request::get(format!("{DEEPSEEK_API_BASE}/v0/users/current"), headers), &Value::Null).await?;
    if matches!(res.status, 401 | 403) {
        return Err(Failed(401, "Token invalid or expired — get a new userToken from DeepSeek localStorage".into()));
    }
    if !res.ok() {
        return Err(Failed(res.status, format!("users/current HTTP {}", res.status)));
    }
    let json_val = res.json().await.unwrap_or_default();
    if let Some(code) = json_val.at("code").as_i64()
        && code != 0
    {
        cache_remove(&TOKEN_CACHE, user_token);
        let msg = json_val.at("msg").non_empty().unwrap_or("DeepSeek rejected token");
        return Err(Failed(401, format!("DeepSeek rejected token: {msg}")));
    }
    let biz = if json_val.at("data").at("biz_data").truthy() { json_val.at("data").at("biz_data") } else { json_val.at("biz_data") };
    let Some(token) = biz.at("token").non_empty().map(str::to_owned) else {
        return Err(Failed(401, "Failed to acquire DeepSeek token".into()));
    };
    cache_insert(&TOKEN_CACHE, user_token.into(), (token.clone(), now + 3600));
    Ok(token)
}

async fn create_session(access_token: &str) -> Result<String, Failed> {
    let mut headers = fake_headers();
    headers.set("Content-Type", "application/json");
    headers.set("Authorization", format!("Bearer {access_token}"));
    headers.set("Cookie", generate_fake_cookie());
    let res = fetch(Request::post(format!("{DEEPSEEK_API_BASE}/v0/chat_session/create"), headers, "{}"), &Value::Null).await?;
    if !res.ok() {
        return Err(Failed(res.status, format!("chat_session/create HTTP {}", res.status)));
    }
    let json_val = res.json().await.unwrap_or_default();
    let biz = if json_val.at("data").at("biz_data").truthy() { json_val.at("data").at("biz_data") } else { json_val.at("biz_data") };
    biz.at("chat_session").at("id").non_empty().map(str::to_owned).ok_or_else(|| Failed(502, "No session id from DeepSeek".into()))
}

async fn delete_session(access_token: &str, sid: &str) {
    let mut headers = fake_headers();
    headers.set("Content-Type", "application/json");
    headers.set("Authorization", format!("Bearer {access_token}"));
    let _ = fetch(Request::post(format!("{DEEPSEEK_API_BASE}/v0/chat_session/delete"), headers, to_bytes(&json!({ "chat_session_id": sid }))), &Value::Null).await;
}

async fn solve_pow_header(access_token: &str) -> Result<String, Failed> {
    let mut headers = fake_headers();
    headers.set("Content-Type", "application/json");
    headers.set("Authorization", format!("Bearer {access_token}"));
    let body = to_bytes(&json!({ "target_path": "/api/v0/chat/completion" }));
    let res = fetch(Request::post(format!("{DEEPSEEK_API_BASE}/v0/chat/create_pow_challenge"), headers, body), &Value::Null).await?;
    if !res.ok() {
        return Err(Failed(res.status, format!("create_pow_challenge HTTP {}", res.status)));
    }
    let json_val = res.json().await.unwrap_or_default();
    let ch = if json_val.at("data").at("biz_data").at("challenge").truthy() {
        json_val.at("data").at("biz_data").at("challenge")
    } else {
        json_val.at("biz_data").at("challenge")
    };
    let (alg, challenge, salt, sig) = (ch.at("algorithm").text(), ch.at("challenge").text(), ch.at("salt").text(), ch.at("signature").text());
    let (Some(difficulty), Some(expire_at)) = (ch.at("difficulty").as_u64(), ch.at("expire_at").as_u64()) else {
        return Err(Failed(502, "Invalid DeepSeek PoW challenge".into()));
    };
    let answer = solve_deepseek_pow_async(alg, challenge, salt, difficulty, expire_at, None)
        .await
        .map_err(|e| Failed(502, e))?;
    let payload = json!({
        "algorithm": alg, "challenge": challenge, "salt": salt, "answer": answer,
        "signature": sig, "target_path": "/api/v0/chat/completion",
    });
    Ok(STANDARD.encode(stringify(&payload)))
}

fn process_event(
    data: &Value,
    path: &mut String,
    search_results: &mut Vec<Value>,
    saw_finished: &mut bool,
    emit: &mut dyn FnMut(&str, &str),
) -> bool {
    let p = data.at("p").text();
    let v = data.at("v");

    if v.is_object() && v.at("response").is_object() {
        let resp = v.at("response");
        match resp.at("thinking_enabled").as_bool() {
            Some(true) => *path = "thinking".into(),
            Some(false) => *path = "content".into(),
            None => {}
        }
        for frag in resp.at("fragments").items() {
            let ft = frag.at("type").text().to_ascii_uppercase();
            if ft == "THINK" { *path = "thinking".into(); } else if matches!(ft.as_str(), "ANSWER" | "RESPONSE") { *path = "content".into(); }
            if let Some(c) = frag.at("content").non_empty() { emit(path, c); }
        }
    }
    if p == "response/fragments" {
        if v.is_array() {
            for frag in v.items() {
                let ft = frag.at("type").text().to_ascii_uppercase();
                if ft == "THINK" { *path = "thinking".into(); } else if matches!(ft.as_str(), "ANSWER" | "RESPONSE") { *path = "content".into(); }
                if let Some(c) = frag.at("content").non_empty() { emit(path, c); }
            }
        } else if v.is_object() {
            let ft = v.at("type").text().to_ascii_uppercase();
            if ft == "THINK" { *path = "thinking".into(); } else if matches!(ft.as_str(), "ANSWER" | "RESPONSE") { *path = "content".into(); }
            if let Some(c) = v.at("content").non_empty() { emit(path, c); }
        }
    }
    if p == "response" && v.is_array() {
        for entry in v.items() {
            if entry.at("p").eq_str("response") && entry.at("v").at("thinking_enabled").as_bool() == Some(true) {
                *path = "thinking".into();
            }
        }
    }
    if p == "response/search_status" { return false; }
    if p == "response/search_results" && v.is_array() {
        if !data.at("o").eq_str("BATCH") {
            search_results.clear();
            search_results.extend(v.items().iter().cloned());
        } else {
            for op in v.items() {
                if let Some(cap) = re!(r"^(\d+)/cite_index$").exec(op.at("p").text())
                    && let Ok(idx) = cap.s(1).parse::<usize>()
                    && let Some(item) = search_results.get_mut(idx)
                {
                    item.set("cite_index", op.at("v").clone());
                }
            }
        }
        return false;
    }
    if let Some(s) = v.as_str() {
        if p == "response/status" && s == "FINISHED" {
            *saw_finished = true;
            return true;
        }
        emit(path, s);
    } else if p == "response" && v.is_array() {
        for entry in v.items() {
            if entry.at("v").is_array() {
                let joined: String = entry.at("v").items().iter().map(|i| i.at("content").text()).collect();
                if !joined.is_empty() { emit(path, &joined); }
            }
        }
    }
    false
}

async fn collect_sse(resp: Response, model: &str) -> Result<(String, String), Failed> {
    let mut stream = resp.body;
    let mut buf = String::new();
    let (mut content, mut reasoning, mut path) = (String::new(), String::new(), String::new());
    let mut search_results = Vec::new();
    let mut saw_finished = false;
    let (thinking_m, search_m) = (is_thinking_model(model), is_search_model(model));

    while let Some(Ok(bytes)) = stream.next().await {
        buf.push_str(&String::from_utf8_lossy(&bytes));
        while let Some(pos) = buf.find('\n') {
            let line = buf[..pos].to_string();
            buf = buf[pos + 1..].to_string();
            if !line.starts_with("data:") { continue; }
            let payload = line.trim_start_matches("data:").trim();
            if payload == "[DONE]" { saw_finished = true; break; }
            let Some(data) = jsval::parse(payload) else { continue };
            process_event(&data, &mut path, &mut search_results, &mut saw_finished, &mut |cur, raw| {
                let text = format_stream_content(raw, model);
                if text.is_empty() { return; }
                let eff = if !cur.is_empty() { cur } else if thinking_m { "thinking" } else if search_m { "content" } else { "content" };
                if eff == "thinking" { reasoning.push_str(&text); } else { content.push_str(&text); }
            });
        }
    }
    let cites = append_search_citations(&search_results, model);
    if !cites.is_empty() { content.push_str("\n\n"); content.push_str(&cites); }
    if !saw_finished {
        return Err(Failed(502, "DeepSeek web session ended before completion (no FINISHED signal received) — likely a dropped cookie session or network interruption upstream. Retry the request.".into()));
    }
    Ok((content, reasoning))
}

pub async fn execute(req: ExecRequest) -> ExecResponse {
    answer(run(&req).await, req, COMPLETION_URL)
}

async fn run(req: &ExecRequest) -> Result<Response, Failed> {
    let Some(user_token) = extract_user_token(&req.credentials) else {
        return Err(Failed(400, "Missing userToken — paste it from DeepSeek localStorage (DevTools → Application → Local Storage → chat.deepseek.com → userToken)".into()));
    };
    let requested_tools = req.body.at("tools").items();
    let has_tools = !requested_tools.is_empty();
    let tool_sys = if has_tools { serialize_deepseek_tool_prompt(requested_tools) } else { String::new() };
    let messages = req.body.at("messages").items();
    let m = req.model.to_ascii_lowercase();
    let model_type = if m.contains("pro") || m.contains("expert") { "expert" } else { "default" };
    let thinking_enabled = m.contains("r1") || m.contains("think") || m.contains("reason")
        || req.body.at("thinking_enabled").as_bool() == Some(true)
        || req.body.at("thinking").as_bool() == Some(true)
        || req.body.at("reasoning_effort").truthy();
    let search_enabled = m.contains("search")
        || req.body.at("search_enabled").as_bool() == Some(true)
        || req.body.at("search").as_bool() == Some(true)
        || req.body.at("web_search").as_bool() == Some(true);

    let psd = req.credentials.at("providerSpecificData");
    let persist = psd.at("persistSession").as_bool() == Some(true);
    let window = psd.at("historyWindow").as_u64().unwrap_or(0) as usize;

    let access_token = acquire_access_token(&user_token).await?;
    let prompt = if has_tools {
        build_tool_conversation_prompt(messages, &tool_sys)
    } else {
        let mut all = Vec::with_capacity(messages.len() + 1);
        if !tool_sys.is_empty() { all.push(json!({ "role": "system", "content": tool_sys })); }
        all.extend(messages.iter().cloned());
        messages_to_prompt(&all, window)
    };
    let ref_ids = if req.body.at("ref_file_ids").is_array() { req.body.at("ref_file_ids").clone() } else { json!([]) };

    let send_once = |sid: String, p: String| {
        let at = access_token.clone();
        let ref_ids = ref_ids.clone();
        let proxy = req.proxy.clone();
        async move {
            let pow = solve_pow_header(&at).await?;
            let mut headers = fake_headers();
            headers.set("Content-Type", "application/json");
            headers.set("Authorization", format!("Bearer {at}"));
            headers.set("X-Ds-Pow-Response", pow);
            headers.set("X-Client-Timezone-Offset", (rorchestrator_db::local::offset_ms(env::now_ms()) / 1000).to_string());
            headers.set("Cookie", generate_fake_cookie());
            let body = json!({
                "chat_session_id": sid, "parent_message_id": null, "model_type": model_type,
                "prompt": p, "ref_file_ids": ref_ids, "thinking_enabled": thinking_enabled,
                "search_enabled": search_enabled, "preempt": false,
            });
            fetch(Request::post(COMPLETION_URL, headers, to_bytes(&body)), &proxy).await.map_err(Failed::from)
        }
    };

    let (mut sid, reused) = if persist {
        if let Some(c) = cache_get(&SESSION_CACHE, &user_token) {
            (c, true)
        } else {
            let s = create_session(&access_token).await?;
            cache_insert(&SESSION_CACHE, user_token.clone(), s.clone());
            (s, false)
        }
    } else {
        (create_session(&access_token).await?, false)
    };

    let mut resp = send_once(sid.clone(), prompt.clone()).await?;
    if !resp.ok() && persist && reused {
        cache_remove(&SESSION_CACHE, &user_token);
        sid = create_session(&access_token).await?;
        cache_insert(&SESSION_CACHE, user_token.clone(), sid.clone());
        resp = send_once(sid.clone(), prompt.clone()).await?;
    }

    if !resp.ok() {
        let status = resp.status;
        if matches!(status, 401 | 403) {
            cache_remove(&TOKEN_CACHE, &user_token);
        }
        if persist { cache_remove(&SESSION_CACHE, &user_token); }
        let (at, s_del) = (access_token.clone(), sid.clone());
        tokio::spawn(async move { delete_session(&at, &s_del).await });
        let msg = if matches!(status, 401 | 403) {
            "DeepSeek token expired — get a fresh userToken from localStorage.".into()
        } else if status == 429 {
            "DeepSeek rate limited. Wait and retry.".into()
        } else {
            format!("DeepSeek API error ({status})")
        };
        return Err(Failed(status, msg));
    }

    if resp.header("content-type").is_some_and(|ct| ct.contains("application/json")) {
        let val = resp.json().await.unwrap_or_default();
        if let Some(code) = val.at("code").as_i64()
            && code != 0
        {
            let status = if code == 40003 { cache_remove(&TOKEN_CACHE, &user_token); 401 } else if code == 40002 { 429 } else { 502 };
            if persist { cache_remove(&SESSION_CACHE, &user_token); }
            let (at, s_del) = (access_token.clone(), sid.clone());
            tokio::spawn(async move { delete_session(&at, &s_del).await });
            return Err(Failed(status, format!("DeepSeek error {code}: {}", val.at("msg").text())));
        }
        if !persist {
            let (at, s_del) = (access_token.clone(), sid.clone());
            tokio::spawn(async move { delete_session(&at, &s_del).await });
        }
        return Ok(Response::local(200, "application/json", stringify(&val)));
    }

    let client_model = if req.model.trim().is_empty() { "deepseek-web" } else { req.model.trim() }.to_string();

    if has_tools {
        let (mut content, mut reasoning) = collect_sse(resp, &client_model).await?;
        let id_seed = format!("call-{}", env::now_ms());
        let (mut stripped, mut calls) = parse_deepseek_tool_calls(&content, &id_seed, requested_tools);
        if has_malformed_deepseek_tool_intent(&stripped, requested_tools) {
            cache_remove(&SESSION_CACHE, &user_token);
            delete_session(&access_token, &sid).await;
            sid = create_session(&access_token).await?;
            let repair = format!(
                "{prompt}\n\nYour previous response used an invalid tool envelope and was rejected.\n\n\
                 Retry the requested next action from scratch. Follow the client tool contract exactly, \
                 including its _nonce binding and argument schema. Do not emit bare JSON or unbound DSML."
            );
            let r2 = send_once(sid.clone(), repair).await?;
            if !r2.ok() {
                if !persist { delete_session(&access_token, &sid).await; }
                return Err(Failed(502, "DeepSeek tool-call repair request failed.".into()));
            }
            (content, reasoning) = collect_sse(r2, &client_model).await?;
            (stripped, calls) = parse_deepseek_tool_calls(&content, &id_seed, requested_tools);
            if has_malformed_deepseek_tool_markup(&stripped) {
                if !persist { delete_session(&access_token, &sid).await; }
                return Err(Failed(502, "DeepSeek emitted an invalid tool call after repair.".into()));
            }
        }
        if !persist {
            let (at, s_del) = (access_token.clone(), sid.clone());
            tokio::spawn(async move { delete_session(&at, &s_del).await });
        }
        let has_calls = !calls.is_empty();
        let id = new_id("dsw");
        if req.stream {
            let (chunks, response) = Chunks::new(id, &client_model);
            chunks.delta(json!({ "role": "assistant", "content": "" }));
            if !reasoning.is_empty() { chunks.delta(json!({ "reasoning_content": reasoning })); }
            if !stripped.is_empty() { chunks.delta(json!({ "content": stripped })); }
            if has_calls {
                let indexed: Vec<Value> = calls.into_iter().enumerate().map(|(i, mut c)| { c.set("index", i as u64); c }).collect();
                chunks.delta(json!({ "tool_calls": indexed }));
            }
            chunks.end(None);
            return Ok(response);
        }
        let mut msg = json!({ "role": "assistant", "content": stripped });
        if !reasoning.is_empty() { msg.set("reasoning_content", reasoning); }
        let finish_reason = if has_calls {
            if stripped.is_empty() { msg.set("content", Value::Null); }
            msg.set("tool_calls", calls);
            "tool_calls"
        } else {
            "stop"
        };
        let body = json!({
            "id": id, "object": "chat.completion", "created": env::now_secs(), "model": client_model,
            "choices": [{ "index": 0, "message": msg, "finish_reason": finish_reason, "logprobs": null }],
            "usage": { "prompt_tokens": 0, "completion_tokens": 0, "total_tokens": 0 },
        });
        return Ok(Response::local(200, "application/json", stringify(&body)));
    }

    if req.stream {
        let (chunks, response) = Chunks::new(new_id("dsw"), &client_model);
        let mut byte_stream = resp.body;
        let (cleanup_at, cleanup_sid) = (access_token.clone(), sid.clone());
        tokio::spawn(async move {
            let (mut emitted_role, mut path, mut saw_finished) = (false, String::new(), false);
            let mut search_results = Vec::new();
            let mut buf = String::new();
            let (thinking_m, search_m) = (is_thinking_model(&client_model), is_search_model(&client_model));
            let mut drain_until: Option<tokio::time::Instant> = None;

            loop {
                let next = match drain_until {
                    Some(dl) => tokio::select! {
                        _ = tokio::time::sleep_until(dl) => break,
                        item = byte_stream.next() => item,
                    },
                    None => byte_stream.next().await,
                };
                let Some(Ok(bytes)) = next else { break };
                if !chunks.open() { break; }
                buf.push_str(&String::from_utf8_lossy(&bytes));
                let mut done = false;
                while let Some(pos) = buf.find('\n') {
                    let line = buf[..pos].to_string();
                    buf = buf[pos + 1..].to_string();
                    if !line.starts_with("data:") { continue; }
                    let payload = line.trim_start_matches("data:").trim();
                    if payload == "[DONE]" { done = true; break; }
                    let Some(data) = jsval::parse(payload) else { continue };
                    let fin = process_event(&data, &mut path, &mut search_results, &mut saw_finished, &mut |cur, raw| {
                        let text = format_stream_content(raw, &client_model);
                        if text.is_empty() { return; }
                        if !emitted_role {
                            emitted_role = true;
                            chunks.delta(json!({ "role": "assistant", "content": "" }));
                        }
                        let eff = if !cur.is_empty() { cur } else if thinking_m { "thinking" } else if search_m { "content" } else { "content" };
                        if eff == "thinking" {
                            chunks.delta(json!({ "reasoning_content": text }));
                        } else {
                            chunks.delta(json!({ "content": text }));
                        }
                    });
                    if fin || drain_until.is_some() {
                        drain_until = Some(tokio::time::Instant::now() + Duration::from_millis(FINISHED_DRAIN_MS));
                    }
                }
                if done { break; }
            }
            let cites = append_search_citations(&search_results, &client_model);
            if !cites.is_empty() {
                if !emitted_role {
                    emitted_role = true;
                    chunks.delta(json!({ "role": "assistant", "content": "" }));
                }
                chunks.delta(json!({ "content": format!("\n\n{cites}") }));
            }
            if !emitted_role { chunks.delta(json!({ "role": "assistant", "content": "" })); }
            chunks.end(None);
            if !persist { delete_session(&cleanup_at, &cleanup_sid).await; }
        });
        return Ok(response);
    }

    let (content, reasoning) = collect_sse(resp, &client_model).await?;
    if !persist {
        let (at, s_del) = (access_token.clone(), sid.clone());
        tokio::spawn(async move { delete_session(&at, &s_del).await });
    }
    let mut msg = json!({ "role": "assistant", "content": content });
    if !reasoning.is_empty() { msg.set("reasoning_content", reasoning); }
    Ok(completion(&new_id("dsw"), &client_model, msg, (0, 0)))
}
