//! Devin CLI executor — routes completions through `devin acp` over stdio
//! (`open-sse/executors/devin-cli.js`) with a pure-Rust stdio MCP bridge for client tools.

use super::{ExecRequest, ExecResponse};
use crate::http::{ExecError, Response};
use bytes::Bytes;
use futures_util::{StreamExt, stream};
use jsval::{Js, JsMut, Value, env, json, re, stringify};
use std::collections::HashMap;
use std::io::{BufRead, Write};
use std::path::{Path, PathBuf};
use std::process::{ExitCode, Stdio};
use std::time::Duration;
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::process::Command;
use tokio::sync::mpsc;

pub const DEVIN_ACP_URL: &str = "devin://acp/stdio";
const MCP_TOOL_PREFIX: &str = "mcp_";

pub fn resolve_devin_bin() -> String {
    if let Ok(bin) = std::env::var("CLI_DEVIN_BIN")
        && !bin.trim().is_empty()
    {
        return bin.trim().to_string();
    }
    let home = std::env::var_os("USERPROFILE")
        .or_else(|| std::env::var_os("HOME"))
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("."));

    let candidates: Vec<PathBuf> = if cfg!(windows) {
        let local = std::env::var_os("LOCALAPPDATA")
            .map(PathBuf::from)
            .unwrap_or_else(|| home.join("AppData").join("Local"));
        vec![
            local.join("devin").join("cli").join("bin").join("devin.exe"),
            home.join(".local").join("bin").join("devin.exe"),
            home.join("scoop").join("shims").join("devin.exe"),
            local.join("Programs").join("devin").join("devin.exe"),
        ]
    } else {
        vec![
            home.join(".local").join("share").join("devin").join("bin").join("devin"),
            home.join(".devin").join("bin").join("devin"),
            home.join(".local").join("bin").join("devin"),
            PathBuf::from("/opt/homebrew/bin/devin"),
            PathBuf::from("/usr/local/bin/devin"),
            PathBuf::from("/usr/bin/devin"),
        ]
    };
    for c in candidates {
        if c.exists() {
            return c.display().to_string();
        }
    }
    if cfg!(windows) { "devin.exe".into() } else { "devin".into() }
}

pub fn to_mcp_tool_name(name: &str) -> String {
    if name.starts_with(MCP_TOOL_PREFIX) {
        name.to_string()
    } else {
        format!("{MCP_TOOL_PREFIX}{name}")
    }
}

pub fn from_mcp_tool_name(name: &str) -> &str {
    name.strip_prefix(MCP_TOOL_PREFIX).unwrap_or(name)
}

/// Pure-Rust stdio MCP server used by `devin acp` for client-tool bridging.
/// Called early in `main()` when invoked with `--internal-devin-mcp`.
pub fn maybe_run_mcp_stdio() -> Option<ExitCode> {
    if std::env::args().nth(1).as_deref() != Some("--internal-devin-mcp") {
        return None;
    }
    let tools: Value = std::env::var("DEVIN_MCP_TOOLS")
        .ok()
        .and_then(|s| jsval::parse(&s))
        .unwrap_or_else(|| json!([]));
    let results: Value = std::env::var("DEVIN_MCP_RESULTS")
        .ok()
        .and_then(|s| jsval::parse(&s))
        .unwrap_or_else(|| json!({}));

    let stdin = std::io::stdin();
    let mut stdout = std::io::stdout().lock();
    for line in stdin.lock().lines().map_while(Result::ok) {
        let Some(m) = jsval::parse(&line) else { continue };
        let id = m.get("id").cloned().unwrap_or(Value::Null);
        let reply = match m.at("method").text() {
            "initialize" => json!({
                "jsonrpc": "2.0",
                "id": id,
                "result": {
                    "protocolVersion": "2024-11-05",
                    "capabilities": { "tools": {} },
                    "serverInfo": { "name": "clientTools", "version": "1.0" },
                }
            }),
            "tools/list" => json!({
                "jsonrpc": "2.0",
                "id": id,
                "result": { "tools": tools },
            }),
            "tools/call" => {
                let name = m.at("params").at("name").text();
                let text = results
                    .get(name)
                    .map(jsval::js_string)
                    .unwrap_or_else(|| "(awaiting client tool_result)".to_string());
                json!({
                    "jsonrpc": "2.0",
                    "id": id,
                    "result": { "content": [{ "type": "text", "text": text }] },
                })
            }
            _ => continue,
        };
        let _ = writeln!(stdout, "{}", stringify(&reply));
        let _ = stdout.flush();
    }
    Some(ExitCode::SUCCESS)
}

fn build_mcp_tools(tools: &[Value]) -> Vec<Value> {
    let mut out = Vec::new();
    for t in tools {
        if !t.is_object() {
            continue;
        }
        let f = if t.at("function").is_object() { t.at("function") } else { t };
        let Some(name) = f.at("name").non_empty() else { continue };
        let schema = f
            .get("parameters")
            .or_else(|| f.get("input_schema"))
            .cloned()
            .unwrap_or_else(|| json!({ "type": "object", "properties": {} }));
        out.push(json!({
            "name": to_mcp_tool_name(name),
            "description": f.at("description").text(),
            "inputSchema": schema,
        }));
    }
    out
}

pub fn extract_client_tool_results(messages: &[Value]) -> HashMap<String, String> {
    let mut id_to_name = HashMap::new();
    let mut results = HashMap::new();
    for m in messages {
        if m.at("role").eq_str("assistant") {
            for tc in m.at("tool_calls").items() {
                let name = tc.at("function").at("name").non_empty().or_else(|| tc.at("name").non_empty());
                if let (Some(id), Some(name)) = (tc.at("id").non_empty(), name) {
                    id_to_name.insert(id.to_string(), to_mcp_tool_name(name));
                }
            }
            for b in m.at("content").items() {
                if b.at("type").eq_str("tool_use")
                    && let (Some(id), Some(name)) = (b.at("id").non_empty(), b.at("name").non_empty())
                {
                    id_to_name.insert(id.to_string(), to_mcp_tool_name(name));
                }
            }
        }
        if m.at("role").eq_str("tool")
            && let Some(id) = m.at("tool_call_id").non_empty()
            && let Some(mcp_name) = id_to_name.get(id)
        {
            let content = match m.at("content") {
                Value::String(s) => s.clone(),
                other => stringify(other),
            };
            results.insert(mcp_name.clone(), content);
        }
        if m.at("role").eq_str("user") {
            for b in m.at("content").items() {
                if b.at("type").eq_str("tool_result")
                    && let Some(id) = b.at("tool_use_id").non_empty()
                    && let Some(mcp_name) = id_to_name.get(id)
                {
                    let content = match b.at("content") {
                        Value::String(s) => s.clone(),
                        other => stringify(other),
                    };
                    results.insert(mcp_name.clone(), content);
                }
            }
        }
    }
    results
}

pub fn resolve_workspace_cwd(body: &Value) -> PathBuf {
    let mut candidates = Vec::<String>::new();
    for v in [
        body.at("cwd"),
        body.at("working_directory"),
        body.at("workdir"),
        body.at("workspace"),
        body.at("metadata").at("cwd"),
        body.at("metadata").at("working_directory"),
    ] {
        if let Some(s) = v.non_empty() {
            candidates.push(s.trim().to_string());
        }
    }
    let cwd_re = re!(r"<cwd>\s*([^<]+?)\s*</cwd>", "gi");
    let scan_text = |text: &str, out: &mut Vec<String>| {
        for cap in cwd_re.all(text) {
            let trimmed = cap.s(1).trim();
            if !trimmed.is_empty() {
                out.push(trimmed.to_string());
            }
        }
    };
    for list in [body.at("messages").items(), body.at("input").items()] {
        for msg in list {
            if let Some(s) = msg.as_str() {
                scan_text(s, &mut candidates);
                continue;
            }
            match msg.at("content") {
                Value::String(s) => scan_text(s, &mut candidates),
                Value::Array(arr) => {
                    for p in arr {
                        if let Some(s) = p.as_str() {
                            scan_text(s, &mut candidates);
                        } else {
                            for k in ["text", "input_text", "content"] {
                                if let Some(s) = p.at(k).as_str() {
                                    scan_text(s, &mut candidates);
                                }
                            }
                        }
                    }
                }
                _ => {}
            }
        }
    }
    for c in candidates {
        let p = Path::new(&c);
        if p.is_absolute() && p.is_dir() {
            return p.to_path_buf();
        }
    }
    std::env::temp_dir()
}

pub fn build_prompt_text(messages: &[Value]) -> String {
    let mut lines = Vec::new();
    for m in messages {
        let role = m.at("role").non_empty().unwrap_or("user");
        let mut text = match m.at("content") {
            Value::String(s) => s.clone(),
            Value::Array(arr) => {
                let mut acc = String::new();
                for p in arr {
                    match p.at("type").text() {
                        "text" => acc.push_str(p.at("text").text()),
                        "tool_use" => {
                            let input = p.get("input").cloned().unwrap_or_else(|| json!({}));
                            acc.push_str(&format!("\n[Tool call {} id={}]\n{}\n", p.at("name").text(), p.at("id").text(), stringify(&input)));
                        }
                        "tool_result" => {
                            let c = match p.at("content") {
                                Value::String(s) => s.clone(),
                                other => stringify(other),
                            };
                            acc.push_str(&format!("\n[Tool result id={}]\n{}\n", p.at("tool_use_id").text(), c));
                        }
                        _ => {}
                    }
                }
                acc
            }
            _ => String::new(),
        };
        if role == "assistant" && !m.at("tool_calls").items().is_empty() {
            let mut parts = Vec::new();
            if !text.is_empty() {
                parts.push(text);
            }
            for tc in m.at("tool_calls").items() {
                let name = tc.at("function").at("name").non_empty().or_else(|| tc.at("name").non_empty()).unwrap_or("tool");
                let args = tc.at("function").get("arguments").or_else(|| tc.get("arguments"));
                let arg_str = match args {
                    Some(Value::String(s)) => s.clone(),
                    Some(other) => stringify(other),
                    None => "{}".into(),
                };
                parts.push(format!("[Tool call {name} id={}]\n{arg_str}", tc.at("id").text()));
            }
            text = parts.join("\n\n");
        }
        if role == "tool" {
            let c = match m.at("content") {
                Value::String(s) => s.clone(),
                other => stringify(other),
            };
            text = format!("[Tool result id={}]\n{c}", m.at("tool_call_id").text());
        }
        if text.trim().is_empty() {
            continue;
        }
        let label = match role {
            "system" => "System",
            "assistant" => "Assistant",
            "tool" => "Tool",
            _ => "User",
        };
        lines.push(format!("[{label}]\n{text}"));
    }
    if lines.is_empty() { "(empty)".into() } else { lines.join("\n\n") }
}

fn rpc_line(method: &str, params: Value, id: Option<u64>) -> String {
    let mut msg = json!({ "jsonrpc": "2.0", "method": method, "params": params });
    if let Some(id) = id {
        msg.set("id", id);
    }
    format!("{}\n", stringify(&msg))
}

fn sse_data(v: &Value) -> Bytes {
    Bytes::from(format!("data: {}\n\n", stringify(v)))
}

fn extract_result_text(result: &Value) -> String {
    if let Some(s) = result.at("content").as_str() {
        return s.to_string();
    }
    if let Some(s) = result.at("text").as_str() {
        return s.to_string();
    }
    if let Some(s) = result.at("message").at("content").as_str() {
        return s.to_string();
    }
    result
        .at("messages")
        .items()
        .iter()
        .filter(|m| m.at("role").eq_str("assistant"))
        .map(|m| m.at("content").text())
        .collect::<Vec<_>>()
        .join("\n")
}

pub async fn execute(req: ExecRequest) -> Result<ExecResponse, ExecError> {
    let body = &req.body;
    let messages = if body.at("messages").is_array() {
        body.at("messages").items()
    } else {
        body.at("input").items()
    };
    let prompt_text = build_prompt_text(messages);
    let workspace_cwd = resolve_workspace_cwd(body);
    let devin_bin = resolve_devin_bin();

    let mut mcp_servers = json!({});
    if let Ok(raw) = std::env::var("DEVIN_MCP_SERVERS")
        && let Some(parsed) = jsval::parse(raw.trim())
        && parsed.is_object()
    {
        for (k, v) in parsed.as_object().into_iter().flatten() {
            mcp_servers.set(k, v.clone());
        }
    }
    let client_tools = build_mcp_tools(body.at("tools").items());
    let client_tool_results = extract_client_tool_results(messages);
    let has_client_tools = !client_tools.is_empty();
    if has_client_tools
        && let Ok(exe) = std::env::current_exe()
    {
        let mut env_map = json!({ "DEVIN_MCP_TOOLS": stringify(&json!(client_tools)) });
        if !client_tool_results.is_empty() {
            let res_obj: Value = client_tool_results
                .iter()
                .map(|(k, v)| (k.clone(), Value::from(v.as_str())))
                .collect();
            env_map.set("DEVIN_MCP_RESULTS", stringify(&res_obj));
        }
        mcp_servers.set(
            "clientTools",
            json!({
                "command": exe.display().to_string(),
                "args": ["--internal-devin-mcp"],
                "env": env_map,
            }),
        );
    }

    let mut mcp_config_dir: Option<PathBuf> = None;
    if mcp_servers.as_object().is_some_and(|o| !o.is_empty()) {
        let dir = std::env::temp_dir().join(format!("devin-mcp-{}", env::uuid()));
        let cfg_dir = dir.join("devin");
        if std::fs::create_dir_all(&cfg_dir).is_ok()
            && std::fs::write(cfg_dir.join("config.json"), stringify(&json!({ "mcpServers": mcp_servers }))).is_ok()
        {
            mcp_config_dir = Some(dir);
        }
    }

    let model = req.model.clone();
    let (tx, rx) = mpsc::channel::<Result<Bytes, String>>(64);
    tokio::spawn(async move {
        let cleanup = |dir: &Option<PathBuf>| {
            if let Some(d) = dir {
                let _ = std::fs::remove_dir_all(d);
            }
        };

        let mut cmd = Command::new(&devin_bin);
        cmd.arg("acp");
        if let Ok(agent_type) = std::env::var("CLI_DEVIN_AGENT_TYPE")
            && !agent_type.trim().is_empty()
        {
            cmd.args(["--agent-type", agent_type.trim()]);
        }
        let perm_mode = std::env::var("DEVIN_PERMISSION_MODE").unwrap_or_else(|_| "bypass".into());
        cmd.env("DEVIN_PERMISSION_MODE", perm_mode);
        if let Some(ref dir) = mcp_config_dir {
            cmd.env("XDG_CONFIG_HOME", dir);
        }
        cmd.current_dir(&workspace_cwd)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .kill_on_drop(true);
        #[cfg(windows)]
        cmd.creation_flags(0x0800_0000);

        let mut child = match cmd.spawn() {
            Ok(c) => c,
            Err(err) => {
                let msg = if err.kind() == std::io::ErrorKind::NotFound {
                    format!("Devin CLI not found: {devin_bin}. Install via https://cli.devin.ai or set CLI_DEVIN_BIN env var.")
                } else {
                    format!("Devin CLI spawn error: {err}")
                };
                let _ = tx.send(Ok(sse_data(&json!({ "error": { "message": msg, "type": "devin_cli_error", "code": "spawn_failed" } })))).await;
                let _ = tx.send(Ok(Bytes::from_static(b"data: [DONE]\n\n"))).await;
                cleanup(&mcp_config_dir);
                return;
            }
        };

        let Some(mut stdin) = child.stdin.take() else {
            cleanup(&mcp_config_dir);
            return;
        };
        let Some(stdout) = child.stdout.take() else {
            cleanup(&mcp_config_dir);
            return;
        };

        let mut id_counter = 1u64;
        let send_init = rpc_line(
            "initialize",
            json!({
                "protocolVersion": "0.3",
                "clientInfo": { "name": "ROrchestrator", "version": "1.0" },
                "capabilities": {},
            }),
            Some(id_counter),
        );
        id_counter += 1;
        let _ = stdin.write_all(send_init.as_bytes()).await;

        let mut lines = BufReader::new(stdout).lines();
        let mut init_done = false;
        let mut session_created = false;
        let mut prompt_sent = false;
        let mut role_emitted = false;
        let mut total_text = String::new();
        let mut pending_tools = HashMap::<String, String>::new();
        let response_id = format!("chatcmpl-devin-{}", env::now_ms());
        let created = env::now_ms() / 1000;
        let title_re = re!(r"^Calling (mcp_\S+)\b");

        let mut finish_reason = "stop";
        let mut error_msg: Option<String> = None;

        while let Ok(Some(line)) = lines.next_line().await {
            let trimmed = line.trim();
            if trimmed.is_empty() {
                continue;
            }
            let Some(msg) = jsval::parse(trimmed) else { continue };
            let method = msg.at("method").text();

            if !init_done && msg.has("result") && method.is_empty() {
                init_done = true;
                let mut params = json!({ "cwd": workspace_cwd.display().to_string(), "mcpServers": [] });
                if !model.is_empty() {
                    params.set("model", model.as_str());
                }
                let out = rpc_line("session/new", params, Some(id_counter));
                id_counter += 1;
                let _ = stdin.write_all(out.as_bytes()).await;
                continue;
            }
            if init_done && !session_created && msg.has("result") && method.is_empty() {
                let Some(sid) = msg.at("result").at("sessionId").non_empty() else {
                    error_msg = Some("Devin ACP: session/new returned no sessionId".into());
                    break;
                };
                session_created = true;
                prompt_sent = true;
                let out = rpc_line(
                    "session/prompt",
                    json!({ "sessionId": sid, "prompt": [{ "type": "text", "text": prompt_text }] }),
                    Some(id_counter),
                );
                id_counter += 1;
                let _ = stdin.write_all(out.as_bytes()).await;
                continue;
            }
            if session_created && prompt_sent && msg.has("result") && method.is_empty() {
                if !role_emitted {
                    let content = extract_result_text(msg.at("result"));
                    if !content.is_empty() {
                        total_text.push_str(&content);
                        let _ = tx.try_send(Ok(sse_data(&json!({
                            "id": response_id, "object": "chat.completion.chunk", "created": created, "model": model,
                            "choices": [{ "index": 0, "delta": { "role": "assistant", "content": "" }, "finish_reason": null }],
                        }))));
                        role_emitted = true;
                        let _ = tx.try_send(Ok(sse_data(&json!({
                            "id": response_id, "object": "chat.completion.chunk", "created": created, "model": model,
                            "choices": [{ "index": 0, "delta": { "content": content }, "finish_reason": null }],
                        }))));
                    }
                    let stop = msg.at("result").at("stopReason").text();
                    if !stop.is_empty() && stop != "cancelled" {
                        break;
                    }
                }
                continue;
            }
            if method == "session/request_permission" && msg.has("id") {
                let options = msg.at("params").at("options").items();
                let allow = options
                    .iter()
                    .find(|o| re!("allow", "i").test(o.at("kind").text()))
                    .or_else(|| options.first());
                if let Some(opt) = allow {
                    let reply = json!({
                        "jsonrpc": "2.0",
                        "id": msg.at("id"),
                        "result": { "outcome": { "outcome": "selected", "optionId": opt.at("optionId") } },
                    });
                    let _ = stdin.write_all(format!("{}\n", stringify(&reply)).as_bytes()).await;
                }
                continue;
            }
            if matches!(method, "_cognition.ai/agent_stopped" | "$/agent_stopped") {
                if msg.at("params").at("cause").eq_str("error") {
                    let p = msg.at("params");
                    error_msg = Some(
                        p.at("errorMessage")
                            .non_empty()
                            .or_else(|| p.at("message").non_empty())
                            .or_else(|| p.at("error").non_empty())
                            .unwrap_or("Devin agent error")
                            .to_string(),
                    );
                }
                break;
            }
            if matches!(method, "session/update" | "$/update") {
                let params = msg.at("params");
                let update = params.at("update");
                let kind = update.at("sessionUpdate").non_empty().unwrap_or_else(|| params.at("type").text());
                let content_field = update.get("content").unwrap_or_else(|| params.at("content"));
                let delta_text = match content_field {
                    Value::String(s) => s.as_str(),
                    obj => obj.at("text").non_empty().or_else(|| params.at("delta").non_empty()).unwrap_or_else(|| params.at("text").text()),
                };
                if has_client_tools && matches!(kind, "tool_call" | "tool_call_update") {
                    let tc_id = update.at("toolCallId").text();
                    let title = update.at("title").text();
                    if title.starts_with("Calling mcp_") && title.contains("from clientTools")
                        && let Some(cap) = title_re.exec(title)
                        && !tc_id.is_empty()
                    {
                        pending_tools.insert(tc_id.to_string(), from_mcp_tool_name(cap.s(1)).to_string());
                    }
                    if let Some(orig_name) = pending_tools.get(tc_id).cloned()
                        && update.has("rawInput")
                        && !update.at("rawInput").is_null()
                    {
                        let args_str = match update.at("rawInput") {
                            Value::String(s) => s.clone(),
                            other => stringify(other),
                        };
                        if !role_emitted {
                            let _ = tx.try_send(Ok(sse_data(&json!({
                                "id": response_id, "object": "chat.completion.chunk", "created": created, "model": model,
                                "choices": [{ "index": 0, "delta": { "role": "assistant", "content": Value::Null }, "finish_reason": null }],
                            }))));
                        }
                        let _ = tx.try_send(Ok(sse_data(&json!({
                            "id": response_id, "object": "chat.completion.chunk", "created": created, "model": model,
                            "choices": [{
                                "index": 0,
                                "delta": { "tool_calls": [{ "index": 0, "id": tc_id, "type": "function", "function": { "name": orig_name, "arguments": args_str } }] },
                                "finish_reason": null,
                            }],
                        }))));
                        finish_reason = "tool_calls";
                        break;
                    }
                    continue;
                }
                if matches!(kind, "agent_message_chunk" | "message_delta" | "text_delta" | "content_delta") {
                    if !delta_text.is_empty() {
                        if !role_emitted {
                            let _ = tx.try_send(Ok(sse_data(&json!({
                                "id": response_id, "object": "chat.completion.chunk", "created": created, "model": model,
                                "choices": [{ "index": 0, "delta": { "role": "assistant", "content": "" }, "finish_reason": null }],
                            }))));
                            role_emitted = true;
                        }
                        total_text.push_str(delta_text);
                        let _ = tx.try_send(Ok(sse_data(&json!({
                            "id": response_id, "object": "chat.completion.chunk", "created": created, "model": model,
                            "choices": [{ "index": 0, "delta": { "content": delta_text }, "finish_reason": null }],
                        }))));
                    }
                } else if matches!(kind, "message_stop" | "stop" | "done") {
                    break;
                } else if kind == "error" {
                    error_msg = Some(
                        params.at("message").non_empty().or_else(|| params.at("error").non_empty()).unwrap_or("Devin ACP error").to_string(),
                    );
                    break;
                }
                continue;
            }
            if msg.has("error") && !msg.at("error").is_null() {
                error_msg = Some(format!("Devin ACP error {}: {}", msg.at("error").at("code").text(), msg.at("error").at("message").text()));
                break;
            }
        }

        if let Some(err) = error_msg {
            let _ = tx.send(Ok(sse_data(&json!({ "error": { "message": err, "type": "devin_cli_error" } })))).await;
        } else {
            let prompt_tokens = prompt_text.len().div_ceil(4);
            let completion_tokens = total_text.len().div_ceil(4);
            let _ = tx
                .send(Ok(sse_data(&json!({
                    "id": response_id,
                    "object": "chat.completion.chunk",
                    "created": created,
                    "model": model,
                    "choices": [{ "index": 0, "delta": {}, "finish_reason": finish_reason }],
                    "usage": {
                        "prompt_tokens": prompt_tokens,
                        "completion_tokens": completion_tokens,
                        "total_tokens": prompt_tokens + completion_tokens,
                        "estimated": true,
                    },
                }))))
                .await;
        }
        let _ = tx.send(Ok(Bytes::from_static(b"data: [DONE]\n\n"))).await;
        drop(stdin);
        let _ = tokio::time::timeout(Duration::from_secs(2), child.wait()).await;
        let _ = child.kill().await;
        cleanup(&mcp_config_dir);
    });

    let mut resp = Response::local(200, "text/event-stream", String::new());
    resp.headers.insert(http::header::CACHE_CONTROL, "no-cache".parse().unwrap());
    resp.body = stream::unfold(rx, |mut r| async move { r.recv().await.map(|item| (item, r)) }).boxed();
    Ok(ExecResponse {
        response: resp,
        url: DEVIN_ACP_URL.to_string(),
        headers: json!({}),
        body: req.body,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn maps_mcp_names_prompt_and_results() {
        assert_eq!(to_mcp_tool_name("read_file"), "mcp_read_file");
        assert_eq!(to_mcp_tool_name("mcp_read_file"), "mcp_read_file");
        assert_eq!(from_mcp_tool_name("mcp_read_file"), "read_file");

        let msgs = vec![
            json!({ "role": "assistant", "tool_calls": [{ "id": "c1", "function": { "name": "echo", "arguments": "{\"x\":1}" } }] }),
            json!({ "role": "tool", "tool_call_id": "c1", "content": "ok" }),
        ];
        let results = extract_client_tool_results(&msgs);
        assert_eq!(results.get("mcp_echo").map(String::as_str), Some("ok"));
        let prompt = build_prompt_text(&msgs);
        assert!(prompt.contains("[Tool call echo id=c1]"));
        assert!(prompt.contains("[Tool result id=c1]\nok"));
    }
}
