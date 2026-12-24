//! One request to one account (`open-sse/handlers/chatCore.js`): translate,
//! apply the token savers, send, and turn the answer into the client's format.

use super::handler::{Ctx, async_stream, proxy_options};
use super::reply::{Forwarded, Payload, Reply, error, forwarded};
use super::request_log::{RequestLog, head};
use super::{accounts, client, log};
use bytes::Bytes;
use futures_util::StreamExt;
use jsval::{Js, JsMut, Value, date, env::{now_ms, random_bytes}, json, re, slice16, trim};
use rorchestrator_db::{request_details, usage};
use rorchestrator_exec::{ExecRequest, http::Response as Upstream, token_refresh};
use rorchestrator_providers::models::{
    alias_or_id, get_model_strip, model_supported_formats, model_target_format, model_type, model_upstream_id,
};
use rorchestrator_providers::provider::{resolve_transport, target_format};
use rorchestrator_providers::runtime::{LEGACY_TOKEN_SAVER_HEADER, RESPONSES_JSON_IDLE_TIMEOUT_MS, STREAM_STALL_TIMEOUT_MS, TOKEN_SAVER_HEADER};
use rorchestrator_providers::{capabilities::capabilities_for, data::provider_config, formats};
use rorchestrator_stream::json::RESPONSES_JSON_IDLE_MESSAGE;
use rorchestrator_stream::{JsonReply, SseTransform, StreamOptions, Summary, detail, sse};
use rorchestrator_translator::concerns::{modality, param_support, prefetch, system_prompt, thinking_unified as thinking, tool_call};
use rorchestrator_translator::formats::claude;
use rorchestrator_translator::request::openai_responses;
use rorchestrator_translator::thinking_store as turns;
use rorchestrator_translator::tool_names::ToolNames;
use rorchestrator_translator::translate::{self, Error as TranslateError, needs_translation, translate_gateway_request};
use rorchestrator_translator::{session, tool_dedupe};
use std::sync::Arc;
use std::time::Duration;
use tokio::time::{sleep, timeout};

pub enum Outcome {
    Done(Reply),
    Failed(Failure),
}

pub struct Failure {
    /// 0 when the provider sent a page where a stream was expected; the JS has
    /// no status and no message then.
    pub status: u16,
    pub error: String,
    pub resets_at: Option<i64>,
    pub headers: Forwarded,
    /// Name of the account, for the log.
    pub account: String,
    /// Request-scoped error (e.g., Claude overage/entitlement/transport) — do not cool down account.
    pub request_scoped: bool,
}

impl Failure {
    pub fn into_reply(self) -> Reply {
        if self.status == 0 {
            return error(502, "Provider error", self.headers);
        }
        error(self.status, &self.error, self.headers)
    }
}

/// What the usage records need to know about a request.
struct Record {
    provider: String,
    model: String,
    connection: String,
    api_key: Option<String>,
    endpoint: String,
    request: Value,
    sent: Value,
    pxpipe: Option<Value>,
    started: i64,
    tag: &'static str,
    /// Shown as active in the dashboard until this is dropped.
    pending: usage::Pending,
}

impl Record {
    fn model_name(&self) -> &str {
        if self.model.is_empty() { "unknown" } else { &self.model }
    }

    fn detail(&self, id: Option<&str>, ttft: i64, tokens: Value, provider_response: Value, response: Value, status: &str) {
        let latency = json!({"ttft": ttft, "total": now_ms() - self.started});
        let mut d = json!({
            "provider": self.provider, "model": self.model_name(), "connectionId": self.connection,
            "timestamp": date::now_iso(), "latency": latency, "tokens": tokens, "request": self.request,
            "providerRequest": self.sent, "providerResponse": provider_response, "response": response,
            "status": status,
        });
        match id {
            Some(id) => d.set("id", id),
            None => d.set("endpoint", self.endpoint.as_str()),
        }
        d.set_opt("pxpipe",self.pxpipe.clone());
        request_details::save_request_detail(d);
    }

    fn failed(&self, status: u16, message: &str) {
        self.pending.finish(true);
        let none = json!({"prompt_tokens": 0, "completion_tokens": 0});
        let response = json!({"error": message, "status": status, "thinking": null});
        self.detail(None, 0, none, Value::Null, response, "error");
        log::error_line(self.tag, &format!(
            "ERROR {status} · {}/{} · {}ms\n    [{status}]: {message}", self.provider, self.model, now_ms() - self.started
        ));
    }

    /// `saveUsageStats`: nothing is stored for an answer without tokens.
    fn usage(&self, tokens: Option<&Value>, ttft: Option<i64>) {
        if let Some(t) = tokens.and_then(detail::usage_to_save) {
            usage::save_completion(json!({
                "provider": self.provider, "model": self.model_name(), "tokens": t, "timestamp": date::now_iso(),
                "connectionId": self.connection, "apiKey": self.api_key, "endpoint": self.endpoint,
            }));
        }
        let line = detail::format_done_line(tokens.unwrap_or(&Value::Null), now_ms() - self.started, ttft.unwrap_or(0));
        log::line(self.tag, "📊", &line);
    }
}

/// `handleChatCore`
pub async fn run(ctx: &Arc<Ctx>, mut body: Value, provider: &str, model: &str, mut credentials: Value, account_changed: bool) -> Outcome {
    let started = now_ms();
    let connection = credentials.at("connectionId").text().to_string();
    let account = credentials.at("connectionName").text().to_string();
    let settings = &ctx.settings;
    let seed = session::resolve_session_id(&ctx.headers, &body, Some(&connection), None, provider);
    let tag = log::tag_for_session(&seed);
    let fail = |status: u16, error: String, resets_at: Option<i64>, headers: Forwarded| {
        Outcome::Failed(Failure { status, error, resets_at, headers, account: account.clone(), request_scoped: false })
    };

    let source = formats::detect_by_endpoint(&ctx.endpoint, &body)
        .unwrap_or_else(|| rorchestrator_providers::provider::detect_format(&body));
    // A transport in the client's own format needs no translation. A model may
    // support only some of them; then the transport of its own format is used.
    let alias = alias_or_id(provider);
    let model_format = model_target_format(&alias, model);
    let transport = match model_supported_formats(&alias, model) {
        Some(list) if !list.iter().any(|f| f == source) => model_format.and_then(|f| resolve_transport(provider, f)),
        _ => resolve_transport(provider, source),
    };
    let target = transport
        .and_then(|t| t.at("format").non_empty())
        .or(model_format)
        .unwrap_or_else(|| target_format(provider, &credentials));
    let target = translation_target(provider, target);
    if let Some(t) = transport {
        credentials.set("runtimeTransport", t.clone());
    }

    // The provider's thinking setting applies when the client chose nothing.
    let mode = settings.at("providerThinking").at(provider).at("mode").text();
    match mode {
        "" | "auto" => {}
        "on" if !body.at("thinking").truthy() => {
            body.set("thinking", json!({"type": "enabled", "budget_tokens": 10000}));
        }
        "off" if !body.at("thinking").truthy() => body.set("thinking", json!({"type": "disabled"})),
        _ if !body.at("reasoning_effort").truthy() => body.set("reasoning_effort", mode),
        _ => {}
    }

    let upstream_model = model_upstream_id(&alias, model, Some(&body));
    let sent_model = thinking::strip_thinking_suffix(&upstream_model);
    let savers = ctx
        .headers
        .at(TOKEN_SAVER_HEADER)
        .non_empty()
        .or_else(|| ctx.headers.at(LEGACY_TOKEN_SAVER_HEADER).non_empty())
        .unwrap_or("")
        .to_lowercase()
        != "off";

    let asked_stream = body.at("stream") == &Value::Bool(true)
        || matches!(source, formats::ANTIGRAVITY | formats::GEMINI | formats::GEMINI_CLI);
    let forces_stream = matches!(provider, "kiro" | "opencode-zen")
        || provider_config(provider).at("forceStream") == &Value::Bool(true);
    let tool = client::detect_tool(&ctx.headers, &body);
    let kind = model_type(&alias, model);
    let makes_images = kind == Some("imageGen") || re!("image|imagen|image-generation", "i").test(model);
    let accept = ctx.headers.at("accept").text();
    let wants_json = accept.contains("application/json") && !accept.contains("text/event-stream");
    let mut stream = forces_stream || body.at("stream") != &Value::Bool(false);
    if (makes_images && matches!(provider, "antigravity" | "gemini-cli"))
        || (tool == Some("deepseek-tui") && body.at("stream") != &Value::Bool(true))
        || (wants_json && body.at("stream") != &Value::Bool(true) && !forces_stream)
    {
        stream = false;
    }
    let passthrough = client::is_native_passthrough(tool, provider);
    let files = RequestLog::new(source, target, model, &[&credentials, &ctx.headers]);
    if let Some(f) = &files {
        f.json("1_req_client.json", json!({"endpoint": ctx.endpoint, "headers": ctx.headers, "body": ctx.raw}));
        f.json("2_req_source.json", json!({"headers": {}, "body": body}));
    }
    credentials.set("rawHeaders", ctx.headers.clone());

    if !passthrough {
        modality::strip_unsupported_modalities(&mut body, source, &capabilities_for(Some(provider), model));
        prefetch::prefetch_remote_images(&mut body, source, target).await;
    }

    let mut scope = turns::reasoning_scope(turns::ScopeArgs {
        provider, model: &sent_model, connection_id: Some(&connection), credentials: &credentials, headers: &ctx.headers,
        body: &body, api_key: ctx.api_key.as_deref(), source_format: Some(source), target_format: Some(target), account_changed,
    });
    // Claude Code sends its own thinking back.
    scope.signatures_only = provider == "claude" && tool == Some("claude");
    let adapter = scope.policy.at("adapter").text().to_string();
    let bound = adapter == "claude" && scope.capture;
    turns::isolate_thinking_blocks(&mut body, &scope);

    // Tool results become text for Cursor, so they are compressed before that.
    let early = provider == "cursor";
    let compressed = early.then(|| rorchestrator_rtk::compress_messages(&mut body, savers && settings.at("rtkEnabled").truthy())).flatten();

    if provider == "kiro" {
        credentials.set("_clientThinking", kiro_wishes(source, &body));
    }

    let mut names = ToolNames::default();
    let mut out;
    // Without a conversion the JS goes on with one and the same body object.
    let shared = !passthrough && source == target;
    if passthrough {
        out = body.clone();
        out.set("model", sent_model.clone());
        if provider == "codex" {
            codex_suffix_effort(&mut out, source, &upstream_model);
        }
        if tool == Some("claude") {
            if let Err(e) = claude::normalize_claude_passthrough(&mut out, &sent_model, Some(provider), bound.then_some(&scope)) {
                return Outcome::Done(rejected(&e.0));
            }
        }
    } else {
        let request = translate::Request {
            source, target, model: &upstream_model, stream, credentials: &credentials, provider: Some(provider),
            strip: &get_model_strip(&alias, model), connection_id: Some(&connection), binding: bound.then_some(&scope),
        };
        match translate_gateway_request(&request, &mut body) {
            Ok(t) => {
                (out, names) = (t.body, t.names);
                credentials.set("_clientSessionId", t.session_id);
            }
            Err(TranslateError::NotPorted) => {
                body.set("model", format!("{provider}/{model}"));
                return Outcome::Done(super::leftover::refuse(model, provider));
            }
            Err(TranslateError::Invalid(message)) => return fail(400, message, None, Vec::new()),
            Err(TranslateError::Rejected) => {
                return fail(400, format!("Failed to translate request for {source} → {target}"), None, Vec::new());
            }
            Err(TranslateError::Throw(message)) => return Outcome::Done(rejected(&message)),
        }
        out.set("model", sent_model.clone());
        if shared {
            body = out.clone();
        }
    }
    if body.at("input").is_array() || source == formats::OPENAI_RESPONSES {
        if let Some(Value::Array(m)) = out.get_mut("messages") {
            m.iter_mut().for_each(turns::clean_chat_message);
        }
    }
    if out.at("tools").is_array() {
        tool_dedupe::dedupe_tools(&mut out, tool, model);
    }
    let format = if passthrough { source } else { target };
    log_request(ctx, tag, provider, model, &account, (source, target), passthrough, stream, &out, &body);

    if kind == Some("tts") && out.at("messages").truthy() {
        if let Some(Value::Array(m)) = out.get_mut("messages") {
            m.retain(|m| !m.at("role").eq_str("tool"));
        }
        out.del("tools");
    }
    if tool_call::should_default_claude_tool_type(provider, format, out.at("tools")) {
        tool_call::default_claude_tool_type(out.slot("tools"));
    }

    let mut applied: Vec<String> = Vec::new();
    let on = |key: &str| settings.at(key).truthy();
    let compressed = if early { compressed } else { rorchestrator_rtk::compress_messages(&mut out, savers && on("rtkEnabled")) };
    if let Some(stats) = compressed.filter(|s| !s.hits.is_empty()) {
        applied.push(format!("RTK:{}", stats.hits.len()));
    }
    if savers && on("headroomEnabled") {
        headroom(settings, &upstream_model, format, &mut out).await;
    }
    if on("reaAllowEnabled") && rea_allow(&mut out, format) {
        applied.push("REAALLOW".into());
    }
    let level = |key: &str| settings.at(key).non_empty().unwrap_or("full").to_string();
    if savers && on("cavemanEnabled") {
        rorchestrator_rtk::inject_caveman(&mut out, format, &level("cavemanLevel"));
        applied.push(format!("CAVEMAN:{}", level("cavemanLevel")));
    }
    if savers && on("ponytailEnabled") {
        rorchestrator_rtk::inject_ponytail(&mut out, format, &level("ponytailLevel"));
        applied.push(format!("PONYTAIL:{}", level("ponytailLevel")));
    }
    if on("customPromptEnabled") {
        custom_prompt(settings, &body, &mut out, format, provider, &seed, &connection, &mut applied);
    }
    let pxpipe = if savers && on("pxpipeEnabled") {
        let event = crate::api::pxpipe::compress(&mut out, settings, format, provider, model, &upstream_model).await;
        if event.at("applied").truthy() {
            applied.push(format!("PXPIPE:{}img", event.at("imageCount")));
        }
        Some(event)
    } else { None };
    if !applied.is_empty() {
        log::line(tag, "⚙", &applied.join(" · "));
    }
    if passthrough && tool == Some("claude") {
        if let Err(e) = claude::anchor_claude_cache(&mut out) {
            return Outcome::Done(rejected(&e.0));
        }
    }
    // After every transform above, so changed history cannot match an old turn.
    if !scope.codex && adapter == "responses" && out.at("input").is_array() {
        turns::prepare_reasoning_input(&mut out, &mut scope);
    } else if bound {
        turns::prepare_claude_turns(&mut out, &mut scope);
    } else if !makes_images {
        turns::prepare_signed_turns(&mut out, &mut scope);
        turns::complete_imported_tool_history(&mut out, &scope);
    }
    if target == formats::CLAUDE {
        claude::add_default_thinking(&mut out, provider, &scope.policy);
        if provider_config(provider).at("quirks").at("cloakToolsOnOAuth").truthy()
            && rorchestrator_exec::claude_cloaking::is_claude_oauth_token(&credentials)
            && let Some(cloak_map) = rorchestrator_exec::claude_cloaking::cloak_claude_tools(&mut out)
        {
            names.names.extend(cloak_map);
        }
    }
    if shared {
        body = out.clone();
    }

    let mut record = Record {
        pxpipe,
        provider: provider.into(), model: model.into(), connection: connection.clone(), api_key: ctx.api_key.clone(),
        endpoint: ctx.endpoint.clone(), request: detail::extract_request_config(&body, Some(stream.into())), sent: out.clone(),
        started, tag, pending: usage::track_pending_request(model, provider, Some(&connection)),
    };

    let request = |credentials: &Value| ExecRequest {
        provider: provider.into(), model: model.into(), body: out.clone(), stream, credentials: credentials.clone(),
        client_headers: ctx.headers.clone(), proxy: proxy_options(credentials), source_format: source.into(),
        overrides: settings.at("providerOverrides").at(provider).clone(),
        session_id: seed.clone(),
        client_tool: tool.unwrap_or_default().to_string(),
        buffers_json: !asked_stream,
        reasoning_scope: (scope.codex || bound).then(|| scope.clone()),
    };
    let mut sent = match rorchestrator_exec::execute(request(&credentials)).await {
        Ok(r) => r,
        Err(e) => {
            record.failed(502, &e.message);
            return fail(502, rorchestrator_exec::error::format_provider_error(&e, 502), None, Vec::new());
        }
    };
    if let Some(f) = &files {
        f.json("4_req_target.json", json!({"url": sent.url, "headers": sent.headers, "body": sent.body}));
    }
    // Some answers are given here, without sending anything.
    if sent.body.truthy() {
        record.sent = std::mem::take(&mut sent.body);
    }
    if shared {
        // Most executors drop these from the same object.
        match provider {
            "iflow" => body = record.sent.clone(),
            "zed" => {}
            _ if target == formats::OPENAI_RESPONSES => {}
            _ => param_support::strip_unsupported_params(provider, model, &mut body),
        }
        record.request = detail::extract_request_config(&body, Some(stream.into()));
    }
    let mut upstream = sent.response;

    if matches!(upstream.status, 401 | 403) {
        // A task of its own: a rotated refresh token must be stored even when
        // the client hangs up now.
        let task = tokio::spawn(refresh(provider.to_string(), credentials.clone()));
        if let Ok(Some(fresh)) = task.await {
            credentials = fresh;
            log::line(tag, "🔑", &format!("TOKEN REFRESHED · {provider}/{model}"));
            if let Ok(retry) = rorchestrator_exec::execute(request(&credentials)).await
                && retry.response.ok()
            {
                upstream = retry.response;
            }
        }
    }

    if !upstream.ok() {
        let headers = forwarded(&upstream.headers);
        let raw_headers = upstream.headers.clone();
        let e = rorchestrator_exec::parse_upstream_error(upstream, provider).await;
        record.failed(e.status, &e.message);
        if let Some(f) = &files {
            f.json("6_error.json", json!({"error": e.message, "requestBody": record.sent}));
        }
        let mut resets_at = e.resets_at_ms;
        let mut request_scoped = false;
        if provider == "claude"
            && let Some(cls) = rorchestrator_exec::claude_cloaking::classify_claude_error(
                e.status,
                &e.message,
                &raw_headers,
            )
        {
            request_scoped = cls.request_scoped;
            if cls.resets_at_ms.is_some() {
                resets_at = cls.resets_at_ms;
            }
        }
        return Outcome::Failed(Failure {
            status: e.status,
            error: format!("[{}]: {}", e.status, e.message),
            resets_at,
            headers,
            account: account.clone(),
            request_scoped,
        });
    }
    // The executor of Codex does it itself.
    if (scope.capture || scope.track_issuer) && !scope.codex {
        upstream = observe(upstream, scope);
    }

    // The provider only streams, but the client wants one JSON answer.
    // Its executor answers in the format of OpenAI already.
    let target = if provider == "cursor" { formats::OPENAI } else { target };
    if !asked_stream && (forces_stream || target == formats::OPENAI_RESPONSES) {
        let kind = upstream.header("content-type").unwrap_or("");
        let responses_provider = provider_config(provider).at("format").eq_str(formats::OPENAI_RESPONSES);
        if kind.contains("text/event-stream") || (kind.is_empty() && responses_provider) {
            let responses = target == formats::OPENAI_RESPONSES || responses_provider;
            let bytes = if responses { bytes_or_stall(upstream).await } else { Some(upstream.bytes().await) };
            let answer = match bytes {
                Some(Ok(b)) => rorchestrator_stream::forced_sse_to_json(&b, provider, model, target, source, &names),
                Some(Err(_)) => Err((502, "Failed to convert streaming response to JSON".to_string())),
                None => Err((504, RESPONSES_JSON_IDLE_MESSAGE.to_string())),
            };
            return match answer {
                Ok(reply) => {
                    accounts::clear_error(&credentials, model);
                    Outcome::Done(finish_json(&record, reply, &[]))
                }
                Err((status, message)) => fail(status, message, None, Vec::new()),
            };
        }
    }
    if !stream {
        let headers = forwarded(&upstream.headers);
        let sse = upstream.header("content-type").unwrap_or("").contains("text/event-stream");
        let received = files.as_ref().map(|_| head(&upstream));
        let bytes = upstream.bytes().await.unwrap_or_default();
        let answer = if sse {
            rorchestrator_stream::chat_sse_to_json(&bytes, model)
        } else {
            jsval::parse_body(&bytes).ok_or((502, format!("Invalid JSON response from {provider}")))
        };
        return match answer {
            Ok(v) => {
                accounts::clear_error(&credentials, model);
                if let (Some(f), Some(received)) = (&files, received) {
                    f.provider_response(&received, &v);
                }
                let reply = rorchestrator_stream::non_streaming(v, provider, target, source, &names);
                if let Some(f) = &files {
                    f.json("7_res_client.json", json!({"body": reply.body}));
                }
                Outcome::Done(finish_json(&record, reply, &headers))
            }
            Err((status, message)) => {
                fail(status, message, None, Vec::new())
            }
        };
    }
    accounts::clear_error(&credentials, model);
    if let Some(kind) = page_type(&upstream, provider) {
        log_page(upstream, &record, &kind).await;
        record.pending.finish(true);
        return fail(0, String::new(), None, Vec::new());
    }
    Outcome::Done(stream_reply(ctx, upstream, record, body, source, target, names, files))
}

/// Compression by a local Headroom proxy; the body stays as it is on any error.
async fn headroom(settings: &Value, model: &str, format: &str, out: &mut Value) {
    let env = std::env::var("HEADROOM_URL").ok().filter(|u| !u.is_empty());
    let default_url = env.unwrap_or_else(|| "http://localhost:8787".into());
    let options = rorchestrator_rtk::HeadroomOptions {
        enabled: true,
        url: settings.at("headroomUrl").non_empty().unwrap_or(&default_url),
        model,
        format,
        compress_user_messages: settings.at("headroomCompressUserMessages").truthy(),
        timeout_ms: settings.at("headroomTimeoutMs").as_f64(),
        responses_to_openai: |b| openai_responses::responses_to_openai(b).ok().flatten().map(|(v, _)| v),
        openai_to_responses: |m, b| openai_responses::openai_to_responses(m, b).ok(),
    };
    let mut diag = rorchestrator_rtk::Diagnostics::default();
    let Some(stats) = rorchestrator_rtk::compress_with_headroom(out, &options, &mut diag).await else {
        let endpoint = diag.endpoint.map(|e| format!(" ({e})")).unwrap_or_default();
        let reason = diag.reason.unwrap_or_else(|| "compression unavailable".into());
        return log::warn("HEADROOM", &format!("skipped: {reason}{endpoint}"));
    };
    let size = rorchestrator_rtk::format_headroom_size_log(&diag);
    log::info("HEADROOM", &format!("{} | {size}", rorchestrator_rtk::format_headroom_log(&stats)));
    if rorchestrator_rtk::is_headroom_phantom_savings(&stats, &diag, 0.05) {
        log::warn("HEADROOM", &format!("reported token delta, but messages and outbound JSON shrank <5% | {size}"));
    }
}

/// A malformed body the JS crashes on.
fn rejected(message: &str) -> Reply {
    log::warn("CHAT", &format!("cannot process the request: {message}"));
    error(500, message, Vec::new())
}

/// How the client asked Kiro to think, before the translation to the format of
/// OpenAI makes one level of it. Clients of the Claude format always set a limit.
fn kiro_wishes(source: &str, body: &Value) -> Value {
    let mut wishes = json!({});
    for key in ["output_config", "reasoning_effort", "reasoning", "thinking"] {
        wishes.set_opt(key, body.get(key).cloned());
    }
    if source == formats::CLAUDE {
        wishes.set_opt("max_tokens", body.get("max_tokens").cloned());
    }
    wishes
}

/// `applyReaAllow(body, format)`
fn rea_allow(out: &mut Value, format: &str) -> bool {
    let stripped = system_prompt::strip_safety_rules(out, format);
    rorchestrator_rtk::inject_system_prompt(out, format, system_prompt::REA_ALLOW_TEXT);
    stripped
}

/// A `(level)` suffix on a Codex model sets the effort of a passthrough body.
fn codex_suffix_effort(out: &mut Value, source: &str, model: &str) {
    let mut suffix = json!({});
    thinking::apply_thinking(source, model, &mut suffix, Some("codex"), None);
    if let Some(effort) = suffix.at("reasoning_effort").non_empty() {
        let mut reasoning = out.at("reasoning").clone();
        if !reasoning.is_object() {
            reasoning = json!({});
        }
        reasoning.set("effort", effort);
        out.set("reasoning", reasoning);
        out.del("reasoning_effort");
    }
}

#[allow(clippy::too_many_arguments)]
fn custom_prompt(settings: &Value, body: &Value, out: &mut Value, format: &str, provider: &str, seed: &str, connection: &str, applied: &mut Vec<String>) {
    let config = settings.at("customPromptConfig");
    let preset = config.at("presets").items().iter().find(|p| p.at("name") == config.at("active"));
    let text = preset.and_then(|p| p.at("system").as_str()).or(settings.at("customPrompt").as_str()).unwrap_or("");
    let continues = body.at("previous_response_id").truthy() || body.at("conversation").truthy();
    let pairs = preset.filter(|_| !continues).map_or(&Value::Null, |p| p.at("pairs"));
    let had_input = out.at("input").clone();
    if rorchestrator_rtk::inject_custom_prompt(out, format, text, pairs) {
        applied.push(format!("CUSTOMPROMPT:{}c", jsval::len16(trim(text))));
        // Codex derives its cache key from the first assistant turn otherwise.
        let changed = !pairs.items().is_empty() && had_input != *out.at("input");
        if provider == "codex" && changed && !out.at("prompt_cache_key").truthy() && !seed.is_empty() && seed != connection {
            out.set("prompt_cache_key", seed);
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn log_request(ctx: &Ctx, tag: &str, provider: &str, model: &str, account: &str, (source, target): (&str, &str), passthrough: bool, stream: bool, out: &Value, body: &Value) {
    // `length` of a list, or of a prompt that is one string.
    let length = |v: &Value| v.as_str().map_or(v.items().len(), jsval::len16);
    let first = |lists: &[&Value]| lists.iter().map(|v| length(v)).find(|n| *n > 0);
    let count = first(&[out.at("messages"), out.at("input"), out.at("contents"), body.at("messages"), body.at("input")]);
    let mut line = format!("POST {} → {provider}/{model} · FMT: ", ctx.client_model);
    line += &if passthrough { format!("{source} (passthrough)") } else { format!("{source}→{target}") };
    line += &format!(" · {} · {} MSG", if stream { "STREAM" } else { "JSON" }, count.unwrap_or(0));
    if let Some(tools) = first(&[out.at("tools"), body.at("tools")]) {
        line += &format!(" · {tools} TOOL");
    }
    // Grok's CLI lane drops the effort of every other model.
    let shown = provider != "grok-cli" || re!(r"^grok-4\.5(?:$|-)").test(model);
    if let Some(think) = thinking::extract_thinking(out).filter(|_| shown) {
        line += &format!(" · THINK:{}", log::thinking(&think.mode));
    }
    log::line(tag, "▶", &format!("{line} · ACC:{account}"));
}

/// New credentials, already stored. Up to three attempts; a rotated refresh
/// token is kept for the next one.
async fn refresh(provider: String, mut credentials: Value) -> Option<Value> {
    for attempt in 0..3 {
        if attempt > 0 {
            sleep(Duration::from_secs(attempt)).await;
        }
        if let Some(fresh) = token_refresh::refresh_rejected(&provider, &credentials, &proxy_options(&credentials)).await {
            for (k, v) in fresh.as_object()? {
                credentials.set(k, v.clone());
            }
            let usable = fresh.at("accessToken").truthy() || fresh.at("copilotToken").truthy();
            return usable.then_some(credentials);
        }
    }
    None
}

/// The whole body of a Responses stream; `None` when it falls silent.
async fn bytes_or_stall(upstream: Upstream) -> Option<Result<Bytes, String>> {
    let idle = Duration::from_millis(*RESPONSES_JSON_IDLE_TIMEOUT_MS);
    let (mut body, mut out) = (upstream.body, Vec::new());
    while let Some(chunk) = timeout(idle, body.next()).await.ok()? {
        match chunk {
            Ok(b) => out.extend_from_slice(&b),
            Err(e) => return Some(Err(e)),
        }
    }
    Some(Ok(out.into()))
}

/// Lets the thinking store see the upstream bytes on their way to the client.
fn observe(mut upstream: Upstream, scope: turns::Scope) -> Upstream {
    let kind = upstream.header("content-type").unwrap_or("").to_string();
    if let Some(capture) = turns::Capture::new(&kind, scope) {
        let state = (upstream.body, Some(capture));
        upstream.body = futures_util::stream::unfold(state, |(mut body, mut capture)| async move {
            let next = body.next().await;
            match &next {
                Some(Ok(b)) => capture.iter_mut().for_each(|c| c.push(b)),
                Some(Err(_)) => capture = None,
                None => capture.take().into_iter().for_each(turns::Capture::finish),
            }
            Some((next?, (body, capture)))
        })
        .boxed();
    }
    upstream
}

fn finish_json(record: &Record, reply: JsonReply, headers: &[(String, String)]) -> Reply {
    record.usage(reply.usage.as_ref(), None);
    let total = now_ms() - record.started;
    record.detail(None, total, reply.tokens, reply.provider_response, reply.response, "success");
    let mut out = Reply::json(200, &reply.body);
    out.headers.extend(headers.iter().cloned());
    out
}

/// Which formats the stream is converted between; equal means passthrough.
fn stream_formats<'a>(provider: &str, source: &'a str, target: &'a str, user_agent: &str) -> (bool, &'a str) {
    let ua = user_agent.to_lowercase();
    let codex_client = ua.contains("droid") || ua.contains("codex-cli");
    let responses_provider = provider_config(provider).at("format").eq_str(formats::OPENAI_RESPONSES);
    if responses_provider && target == formats::OPENAI_RESPONSES && !codex_client {
        let to = match source {
            formats::OPENAI_RESPONSES | formats::CLAUDE => source,
            formats::ANTIGRAVITY | formats::GEMINI | formats::GEMINI_CLI => formats::ANTIGRAVITY,
            _ => formats::OPENAI,
        };
        return (false, to);
    }
    (!needs_translation(target, source), source)
}

/// `handleStreamingResponse`
#[allow(clippy::too_many_arguments)]
fn stream_reply(ctx: &Ctx, upstream: Upstream, record: Record, body: Value, source: &'static str, target: &'static str, names: ToolNames, files: Option<RequestLog>) -> Reply {
    let mut headers: Vec<(String, String)> =
        sse::SSE_HEADERS_CORS.iter().map(|(k, v)| (k.to_lowercase(), v.to_string())).collect();
    headers.extend(forwarded(&upstream.headers));

    let (passthrough, client_format) = stream_formats(&record.provider, source, target, ctx.headers.at("user-agent").text());
    let mut transform = SseTransform::new(StreamOptions {
        passthrough,
        target_format: target.into(),
        source_format: client_format.into(),
        provider: record.provider.clone(),
        model: record.model.clone(),
        names,
        body: Arc::new(body),
    });
    let id = format!("{}-{}", now_ms(), random_bytes(5).iter().map(|b| format!("{b:02x}")).collect::<String>());
    let none = json!({"prompt_tokens": 0, "completion_tokens": 0});
    let progress = json!({"content": "[Streaming in progress...]", "thinking": null, "type": "streaming"});
    record.detail(Some(&id), 0, none.clone(), json!("[Streaming - raw response not captured]"), progress, "success");

    let stall = provider_config(&record.provider).at("stallTimeoutMs").as_u64().unwrap_or(*STREAM_STALL_TIMEOUT_MS);
    let stall = Duration::from_millis(stall);
    let finish = move |s: Summary| {
        let ttft = s.first_chunk_at.map_or_else(now_ms, |t| t) - record.started;
        let content = if s.content.is_empty() { "[Empty streaming response]" } else { &s.content };
        let thinking = Some(s.thinking).filter(|t| !t.is_empty());
        let response = json!({"content": content, "thinking": thinking, "type": "streaming"});
        record.detail(Some(&id), ttft, s.usage.clone().unwrap_or(none.clone()), json!(content), response, "success");
        record.usage(s.usage.as_ref(), Some(ttft));
    };
    let mut chunks = upstream.body;
    let mut received = files.as_ref().map(|f| f.stream("5_res_provider.txt"));
    let mut converted = files.as_ref().map(|f| f.stream("7_res_client.txt"));
    let out = async_stream(move |tx| async move {
        loop {
            let quiet = async {
                match transform.deadline() {
                    Some(t) => sleep(Duration::from_millis((t - now_ms()).max(0) as u64)).await,
                    None => std::future::pending().await,
                }
            };
            let mut last = false;
            let bytes = tokio::select! {
                () = tx.closed() => return,
                () = quiet => transform.on_deadline(),
                next = timeout(stall, chunks.next()) => match next {
                    Ok(Some(Ok(b))) => {
                        received.iter_mut().for_each(|f| f.push(&b));
                        transform.push(&b)
                    }
                    end => {
                        last = true;
                        // The event for a broken stream is not logged.
                        converted.take_if(|_| !matches!(end, Ok(None)));
                        match end {
                            Ok(None) => transform.flush(),
                            Ok(Some(_)) => sse::abort_bytes(source, target, sse::ABORT_LOST),
                            Err(_) => sse::abort_bytes(source, target, sse::ABORT_STALL),
                        }
                    }
                },
            };
            converted.iter_mut().for_each(|f| f.push(&bytes));
            if let Some(s) = transform.take_summary() {
                finish(s);
            }
            if (!bytes.is_empty() && tx.send(Ok(bytes.into())).await.is_err()) || last {
                return;
            }
        }
    });
    Reply { status: 200, headers, body: Payload::Stream(out) }
}

/// The content type, when a page came where a stream was expected.
fn page_type(upstream: &Upstream, provider: &str) -> Option<String> {
    let kind = upstream.header("content-type").unwrap_or("").to_lowercase();
    let ndjson = kind.contains("application/x-ndjson") && provider_config(provider).at("format").eq_str(formats::OLLAMA);
    let usable = kind.is_empty() || ndjson || kind.contains("text/event-stream") || kind.contains("application/json");
    (!usable).then_some(kind)
}

async fn log_page(upstream: Upstream, record: &Record, kind: &str) {
    let status = upstream.status;
    let bytes = upstream.bytes().await.unwrap_or_default();
    let text = String::from_utf8_lossy(&bytes);
    let clean = |s: &str| {
        let s = re!("<[^>]*>", "g").sub(s, "");
        slice16(trim(&re!(r"[\r\n]+", "g").sub(&s, " ")), 0, Some(160))
    };
    let title = re!(r"<title>([^<]+)<\/title>", "i").exec(&text).map(|c| clean(c.s(1))).unwrap_or_default();
    let message = if !title.is_empty() {
        title
    } else if jsval::len16(&text) < 200 {
        clean(&text)
    } else {
        "Upstream returned non-SSE response".into()
    };
    let (provider, model) = (&record.provider, &record.model);
    log::error_line(record.tag, &format!("BLOCKED {status} · {provider}/{model} · non-SSE ({kind})\n    {message}"));
}

/// These executors make their own protocol of messages in the format of OpenAI.
/// Use the same input format for a preview and for a live call.
pub(crate) fn translation_target(provider: &str, format: &'static str) -> &'static str {
    match provider {
        "kiro" | "chatgpt-web" | "deepseek-web" | "grok-web" | "perplexity-web" | "uc-web" => formats::OPENAI,
        _ => format,
    }
}
