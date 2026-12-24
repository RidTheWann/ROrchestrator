//! One turn: the model answers or uses tools, until it has nothing more to do.

use super::chats::{Answer, Chat, Input, Undo};
use super::extensions::{self, Catalog};
use super::mcp::{self, Connection};
use super::rgecosystem::{self, Help};
use super::tools::{self, Done, Permit};
use super::{enhance, files};
use crate::api::system::process::{command, output, which};
use crate::chat::handler;
use bytes::Bytes;
use futures_util::{StreamExt, future::join_all};
use http::{HeaderValue, header};
use jsval::{Js, JsMut, Value, env::now_ms, json, re, stringify};
use rorchestrator_providers::capabilities::capabilities_for;
use std::path::Path;
use std::sync::Arc;
use std::time::Duration;
use tokio::sync::oneshot;

const MAX_STEPS: usize = 200;
const MAX_ITEM: usize = 12_000;
const SYSTEM: &str = include_str!("system.md");

/// Sends a request to a model through the gateway, with its accounts, combos and savers.
async fn send(body: &Value, key: Option<&str>) -> Result<axum::response::Response, String> {
    let mut req = http::Request::post("/v1/chat/completions").header(header::CONTENT_TYPE, "application/json").header(header::USER_AGENT, "ROrchestrator Agent");
    if let Some(key) = key {
        req = req.header(header::AUTHORIZATION, HeaderValue::from_str(&format!("Bearer {key}")).map_err(|_| "Invalid API key")?);
    }
    let (parts, ()) = req.body(()).map_err(|e| e.to_string())?.into_parts();
    Ok(handler::handle(parts, Bytes::from(stringify(body)), "/v1/chat/completions".into()).await)
}

/// The key that the user picked. Only its id is ever in a page.
pub fn key(id: &str) -> Result<Option<String>, String> {
    if id.is_empty() {
        return Ok(None);
    }
    let found = rorchestrator_db::api_keys::get_api_key_by_id(id).ok().flatten().filter(|k| k.at("isActive").truthy());
    found.map(|k| Some(k.at("key").text().to_string())).ok_or_else(|| "Select an active API key".into())
}

/// Why a request failed, in words for the user.
fn problem(status: u16, bytes: &[u8]) -> String {
    let v = jsval::parse_body(bytes).unwrap_or_default();
    let said = v.at("error").at("message").non_empty().or(v.at("error").non_empty()).or(v.at("message").non_empty());
    let said: String = said.unwrap_or_default().chars().take(600).collect();
    if said.is_empty() { format!("The model could not be reached (HTTP {status}).") } else { said }
}

/// The text of a short request.
pub async fn ask(model: &str, messages: Value, key: Option<&str>) -> Result<String, String> {
    let mut turn = Reply::default();
    stream(&json!({"model": model, "messages": messages, "stream": true}), key, &mut turn, &mut |_| {}).await?;
    if turn.text.trim().is_empty() { Err("The model returned no text. Try another model.".into()) } else { Ok(turn.text) }
}

/// What a model answered.
#[derive(Default)]
struct Reply {
    text: String,
    thought: String,
    /// `{id, name, arguments}`
    calls: Vec<(String, String, String)>,
    usage: Value,
    finish: String,
}

enum Part<'a> {
    Text(&'a str),
    Thought(&'a str),
}

async fn stream(body: &Value, key: Option<&str>, reply: &mut Reply, show: &mut (dyn FnMut(Part) + Send)) -> Result<(), String> {
    let res = send(body, key).await?;
    let status = res.status().as_u16();
    let sse = res.headers().get(header::CONTENT_TYPE).is_some_and(|v| v.to_str().is_ok_and(|v| v.contains("event-stream")));
    if status >= 400 || !sse {
        let bytes = axum::body::to_bytes(res.into_body(), 64 << 20).await.map_err(|e| e.to_string())?;
        if status >= 400 {
            return Err(problem(status, &bytes));
        }
        // Some providers do not stream.
        let v = jsval::parse_body(&bytes).ok_or("The model did not answer with JSON")?;
        let choice = v.at("choices").nth(0);
        return take(reply, choice.at("message"), choice.at("finish_reason"), v.at("usage"), show);
    }
    let (mut chunks, mut buffer) = (res.into_body().into_data_stream(), Vec::new());
    while let Some(chunk) = chunks.next().await {
        buffer.extend_from_slice(&chunk.map_err(|e| format!("The connection to the model broke: {e}"))?);
        while let Some(end) = buffer.iter().position(|b| *b == b'\n') {
            let line: Vec<u8> = buffer.drain(..=end).collect();
            let line = String::from_utf8_lossy(&line);
            let Some(v) = line.trim_end().strip_prefix("data:").and_then(|d| jsval::parse(d.trim_start())) else { continue };
            if v.at("error").truthy() {
                return Err(problem(500, stringify(&v).as_bytes()));
            }
            let choice = v.at("choices").nth(0);
            take(reply, choice.at("delta"), choice.at("finish_reason"), v.at("usage"), show)?;
        }
    }
    // Some providers cannot stream, and nothing of their answer gets through then.
    if reply.text.is_empty() && reply.thought.is_empty() && reply.calls.is_empty() && body.at("stream").truthy() {
        let mut whole = body.clone();
        whole.set("stream", false);
        return Box::pin(stream(&whole, key, reply, show)).await;
    }
    Ok(())
}

fn take(reply: &mut Reply, delta: &Value, finish: &Value, usage: &Value, show: &mut (dyn FnMut(Part) + Send)) -> Result<(), String> {
    let thought = [delta.at("reasoning_content"), delta.at("reasoning")].into_iter().find_map(Js::non_empty);
    if let Some(t) = thought {
        reply.thought += t;
        show(Part::Thought(t));
    }
    if let Some(t) = delta.at("content").non_empty() {
        reply.text += t;
        show(Part::Text(t));
    }
    for (n, call) in delta.at("tool_calls").items().iter().enumerate() {
        let i = call.at("index").as_u64().map_or(n, |i| i as usize);
        if i > 255 {
            return Err("The model sent an invalid tool call".into());
        }
        while reply.calls.len() <= i {
            reply.calls.push(Default::default());
        }
        let slot = &mut reply.calls[i];
        if let Some(id) = call.at("id").non_empty() {
            slot.0 = id.into();
        }
        slot.1 += call.at("function").at("name").text();
        let args = call.at("function").at("arguments");
        slot.2 += &if args.is_object() { stringify(args) } else { args.text().to_string() };
    }
    if let Some(f) = finish.non_empty() {
        reply.finish = f.into();
    }
    if usage.is_object() {
        reply.usage = usage.clone();
    }
    Ok(())
}

/// What the model is told before the conversation.
async fn system(folder: Option<&Path>, mode: &str, catalog: &Catalog, help: Option<&Help>, local: bool) -> String {
    let mut out = SYSTEM.to_string();
    out += "\n# Where you are\n\n";
    out += &format!("- Date: {}\n", jsval::date::now_iso().chars().take(10).collect::<String>());
    match folder {
        Some(folder) => {
            out += &format!("- Working folder: {}\n- System: {}. Commands run with {}.\n", folder.display(), std::env::consts::OS, tools::shell_name());
            if let Some(git) = which("git", &std::env::var("PATH").unwrap_or_default()) {
                let mut c = command(git);
                c.args(["-c", "core.fsmonitor=false", "branch", "--show-current"]).current_dir(folder);
                if let Some(branch) = output(c, Duration::from_secs(3)).await {
                    out += &format!("- Git branch: {}\n", branch.trim());
                }
            }
            if let Some(help) = help {
                out += &format!("\n# This computer\n\n{}", help.card);
            }
            let mut used = 0;
            for name in enhance::GUIDES {
                let Some(text) = files::read_here(folder, name) else { continue };
                if used < 2 && !text.trim().is_empty() {
                    let text: String = text.chars().take(24_000).collect();
                    out += &format!("\n# From {name}, how the user wants work done in this project\n\n{}\n", text.trim());
                    used += 1;
                }
            }
        }
        None if local => out += "- There is no working folder. You cannot read or change files or run commands. If the request needs that, say that a folder can be chosen below the message field.\n",
        None => out += "- The user is on another computer than the server. You have no files and no commands here. Give code and steps to carry out.\n",
    }
    out += match mode {
        "plan" => "\n# Plan mode\n\nOnly read. Find out what is needed, then present a plan: the outcome, the files to change and how, how it will be checked, and open decisions. Do not write the whole code. The user switches the mode to have it carried out.\n",
        _ => "",
    };
    let skills: Vec<_> = catalog.skills.iter().filter(|s| s.on && s.auto).collect();
    if !skills.is_empty() {
        out += "\n# Skills\n\nInstructions for special kinds of work, installed by the user. If one clearly fits the request, load it with use_skill before you start. Most requests need none.\n\n";
        let line = |s: &extensions::Skill, most: usize| {
            let about: String = s.description.chars().take(most).collect();
            if most == 0 || about.is_empty() { format!("- {}\n", s.name) } else { format!("- {}: {about}\n", s.name) }
        };
        // Long lists crowd out the conversation.
        let list = [260, 120, 0].into_iter().map(|most| skills.iter().map(|s| line(s, most)).collect::<String>()).find(|l| l.len() < 16_000);
        out += &list.unwrap_or_else(|| skills.iter().map(|s| line(s, 0)).collect::<String>().chars().take(16_000).collect());
    }
    out
}

/// Characters of the text in a conversation, without the data of pictures.
fn size(messages: &[Value]) -> usize {
    let one = |m: &Value| {
        let content = m.at("content");
        let parts: usize = content.items().iter().map(|p| if p.at("type").eq_str("text") { p.at("text").text().len() } else { 4000 }).sum();
        content.text().len() + parts + m.at("tool_calls").items().iter().map(|c| c.at("function").at("arguments").text().len() + 60).sum::<usize>() + 20
    };
    messages.iter().map(one).sum()
}

/// Every tool call needs a result, also when the user stopped in between.
fn complete(messages: &mut Vec<Value>) {
    let mut out: Vec<Value> = Vec::with_capacity(messages.len());
    let mut open: Vec<String> = Vec::new();
    let close = |open: &mut Vec<String>, out: &mut Vec<Value>| {
        out.extend(open.drain(..).map(|id| json!({"role": "tool", "tool_call_id": id, "content": "The user stopped this."})));
    };
    for m in messages.drain(..) {
        if m.at("role").eq_str("tool") {
            open.retain(|id| !m.at("tool_call_id").eq_str(id));
        } else {
            close(&mut open, &mut out);
            open = m.at("tool_calls").items().iter().map(|c| c.at("id").text().to_string()).collect();
        }
        out.push(m);
    }
    close(&mut open, &mut out);
    *messages = out;
}

fn window(model: &str) -> f64 {
    let (provider, name) = model.split_once('/').map_or((None, model), |(p, m)| (Some(p), m));
    let own = provider.map(|_| capabilities_for(provider, name).at("contextWindow").as_f64().unwrap_or(0.0)).unwrap_or(0.0);
    if own > 0.0 { own } else { 128_000.0 }
}

/// Makes room: first old results of tools, then a summary of all but the last request.
pub async fn compact(chat: &Chat, model: &str, key: Option<&str>, extra: usize, now: bool) -> Result<(), String> {
    // About four characters are a token. A quarter stays free for the answer.
    let most = (window(model) * 0.75 * 3.6) as usize;
    let mut messages = chat.with(|l| l.thread.messages.clone());
    if !now && size(&messages) + extra < most {
        return Ok(());
    }
    let results: Vec<usize> = messages.iter().enumerate().filter(|(_, m)| m.at("role").eq_str("tool")).map(|(i, _)| i).collect();
    for i in results.iter().take(results.len().saturating_sub(8)) {
        if messages[*i].at("content").text().len() > 400 {
            messages[*i].set("content", "[Removed to save space. Use the tool again if you need it.]");
        }
    }
    if now || size(&messages) + extra >= most * 8 / 10 {
        let i = chat.push(json!({"type": "note", "text": "Summarizing the earlier conversation…", "state": "running"}));
        complete(&mut messages);
        let last = messages.iter().rposition(|m| m.at("role").eq_str("user") && m.at("content").is_string());
        let last = last.map(|i| messages[i].clone());
        let mut question = messages;
        question.push(json!({"role": "user", "content": "Write a handover for a colleague who continues this conversation without seeing it. Include: what the user wants, in their own words where they matter; decisions and preferences; what was done, with file paths; the state of the work, including checks and failures; what is next. Facts only, no introduction."}));
        // It must fit itself.
        while size(&question) > most && question.len() > 3 {
            question.remove(0);
        }
        complete(&mut question);
        while question.first().is_some_and(|m| m.at("role").eq_str("tool")) {
            question.remove(0);
        }
        let summary = match ask(model, Value::Array(question), key).await {
            Ok(s) => s,
            Err(e) => {
                chat.update(i, |item| *item = json!({"type": "note", "text": "The conversation could not be summarized."}));
                return Err(e);
            }
        };
        messages = vec![json!({"role": "user", "content": format!("[Summary of the conversation so far]\n{summary}")})];
        if !now {
            messages.extend(last);
        }
        chat.update(i, |item| *item = json!({"type": "note", "text": "The earlier conversation was summarized to make room."}));
    }
    chat.with(|l| l.thread.messages = messages);
    Ok(())
}

/// Puts waiting messages of the user into the chat.
fn take_queue(chat: &Chat) -> bool {
    let queue = chat.with(|l| std::mem::take(&mut l.queue));
    let any = !queue.is_empty();
    for input in queue {
        let Input { text, shown, draft, images, files } = input;
        let mut item = json!({"type": "user", "text": shown, "at": now_ms()});
        if !images.is_empty() {
            item.set("images", images.clone());
        }
        if !files.is_empty() {
            item.set("files", files);
        }
        if !draft.is_empty() && draft != item.at("text").text() {
            item.set("draft", draft);
        }
        chat.push(item);
        let content = if images.is_empty() {
            Value::from(text)
        } else {
            let mut parts = vec![json!({"type": "text", "text": text})];
            parts.extend(images.iter().map(|i| json!({"type": "image_url", "image_url": {"url": i}})));
            parts.into()
        };
        chat.with(|l| l.thread.messages.push(json!({"role": "user", "content": content})));
    }
    any
}

/// Starts work on what is in the queue, unless it is going on already.
pub fn start(chat: &Chat, local: bool) {
    let stop = chat.with(|l| {
        if l.busy {
            return None;
        }
        l.busy = true;
        l.started = now_ms();
        l.stop = Arc::default();
        Some(l.stop.clone())
    });
    let Some(stop) = stop else { return chat.tell() };
    chat.tell();
    let chat = chat.clone();
    tokio::spawn(async move {
        let work = std::panic::AssertUnwindSafe(work(&chat, local));
        let stopped = stop.notified();
        let end = tokio::select! {
            r = futures_util::FutureExt::catch_unwind(work) => r.unwrap_or_else(|_| Err("Something went wrong inside ROrchestrator.".into())),
            () = stopped => {
                chat.push(json!({"type": "note", "text": "Stopped"}));
                Ok(())
            }
        };
        if let Err(e) = end {
            chat.push(json!({"type": "error", "text": e}));
        }
        let again = chat.with(|l| {
            l.waiting.clear();
            for item in l.thread.items.iter_mut().filter(|i| matches!(i.at("state").text(), "running" | "waiting")) {
                item.set("state", "stopped");
            }
            complete(&mut l.thread.messages);
            l.busy = false;
            !l.queue.is_empty()
        });
        chat.save();
        // The changed states above.
        chat.refresh();
        if again {
            start(&chat, local);
        }
    });
}

async fn work(chat: &Chat, local: bool) -> Result<(), String> {
    take_queue(chat);
    chat.save();
    let (folder, model, key_id) = chat.with(|l| (l.thread.folder.clone().filter(|_| local), l.thread.model.clone(), l.thread.key_id.clone()));
    if let Some(f) = folder.as_ref().filter(|f| !f.is_dir()) {
        return Err(format!("The working folder is not there any more: {}", f.display()));
    }
    let key = key(&key_id)?;
    let catalog = if local { extensions::scan(folder.clone()).await } else { Catalog::default() };
    let help = match &folder {
        Some(f) if rgecosystem::is_on(&crate::settings().unwrap_or_default()) => Some(Help::new(f).await),
        _ => None,
    };
    let wanted: Vec<_> = catalog.servers.iter().filter(|s| s.on).collect();
    let servers: Vec<Arc<Connection>> = join_all(wanted.iter().map(|s| async move { (s, mcp::connect(s, false).await) }))
        .await
        .into_iter()
        .filter_map(|(s, made)| made.inspect_err(|e| { chat.push(json!({"type": "note", "text": format!("MCP server {} is not available: {e}", s.name)})); }).ok())
        .collect();

    for _ in 0..MAX_STEPS {
        take_queue(chat);
        let mode = chat.with(|l| l.thread.mode.clone());
        let intro = system(folder.as_deref(), &mode, &catalog, help.as_ref(), local).await;
        let (mut list, remote) = tools::list(folder.is_some(), &mode, &catalog, &servers);
        if help.is_some() && mode != "plan" {
            list.push(rgecosystem::tool());
        }
        let extra = intro.len() + stringify(&Value::Array(list.clone())).len();
        compact(chat, &model, key.as_deref(), extra, false).await?;

        let messages = chat.with(|l| {
            complete(&mut l.thread.messages);
            let mut all = vec![json!({"role": "system", "content": intro})];
            all.extend(l.thread.messages.iter().cloned());
            all
        });
        let mut body = json!({"model": model, "messages": messages, "stream": true});
        // A remote user gets plain chat, which also models without tools can do.
        if local {
            body.set("tools", list);
        }
        let reply = match answer(chat, &body, key.as_deref()).await {
            // Some models have no tools. An answer without them is better than none.
            Err(e) if body.has("tools") && re!(r"\b(tools?|function[ _-]?call\w*)\b", "i").test(&e) && !chat.with(|l| l.thread.messages.iter().any(|m| m.at("role").eq_str("tool"))) => {
                chat.push(json!({"type": "note", "text": "This model cannot use tools, so it only answers. Choose another model to work on files."}));
                body.del("tools");
                answer(chat, &body, key.as_deref()).await?
            }
            other => other?,
        };

        let used = reply.usage.at("prompt_tokens").as_f64().unwrap_or(0.0) + reply.usage.at("completion_tokens").as_f64().unwrap_or(0.0);
        let used = if used > 0.0 { used } else { (size(&messages) + extra) as f64 / 3.6 };
        chat.with(|l| {
            let add = |k: &str, from: &str| l.thread.tokens.at(k).as_f64().unwrap_or(0.0) + reply.usage.at(from).as_f64().unwrap_or(0.0);
            l.thread.tokens = json!({"in": add("in", "prompt_tokens"), "out": add("out", "completion_tokens"), "context": used.round(), "window": window(&model)});
        });
        chat.tell();

        let mut message = json!({"role": "assistant", "content": if reply.text.is_empty() { Value::Null } else { reply.text.clone().into() }});
        let calls: Vec<(String, String, String)> = reply.calls.into_iter().filter(|c| !c.1.is_empty()).map(|(id, name, args)| {
            (if id.is_empty() { format!("call_{}", jsval::env::uuid().replace('-', "")) } else { id }, name, args)
        }).collect();
        if !calls.is_empty() {
            message.set("tool_calls", calls.iter().map(|(id, name, args)| json!({"id": id, "type": "function", "function": {
                "name": name, "arguments": if args.trim().is_empty() { "{}" } else { args }}})).collect::<Vec<_>>());
            if !reply.thought.is_empty() {
                // Some models want their own thoughts back while they use tools.
                message.set("reasoning_content", reply.thought);
            }
        }
        if calls.is_empty() && reply.text.trim().is_empty() {
            return Err("The model returned nothing. Try again or choose another model.".into());
        }
        chat.with(|l| l.thread.messages.push(message));
        if calls.is_empty() {
            if reply.finish == "length" {
                chat.push(json!({"type": "note", "text": "The answer was cut off at the limit of the model. Send “continue” to go on."}));
            }
            chat.save();
            if chat.with(|l| l.queue.is_empty()) {
                return Ok(());
            }
            continue;
        }

        let mut pictures = Vec::new();
        for (id, name, args) in &calls {
            let done = call(chat, folder.as_deref(), &mode, &catalog, help.as_ref(), &remote, id, name, args).await;
            pictures.extend(done.images.iter().map(|i| json!({"type": "image_url", "image_url": {"url": i}})));
            chat.with(|l| l.thread.messages.push(json!({"role": "tool", "tool_call_id": id, "content": tools::shorten(&done.text, 60_000)})));
        }
        if !pictures.is_empty() {
            let mut parts = vec![json!({"type": "text", "text": "[Pictures that the tools returned]"})];
            parts.extend(pictures);
            chat.with(|l| l.thread.messages.push(json!({"role": "user", "content": parts})));
        }
        chat.save();
    }
    Err(format!("Paused after {MAX_STEPS} steps. Send “continue” to go on."))
}

/// Asks the model and shows the answer as it comes. Tries again when nothing had come yet.
async fn answer(chat: &Chat, body: &Value, key: Option<&str>) -> Result<Reply, String> {
    let mut tries = 0;
    loop {
        let mut reply = Reply::default();
        let (mut text, mut thought): (Option<usize>, Option<usize>) = (None, None);
        let started = now_ms();
        let end_thought = |i: Option<usize>| {
            if let Some(i) = i {
                chat.update(i, |item| {
                    item.set("state", "done");
                    item.set("ms", now_ms() - started);
                });
            }
        };
        let done = stream(body, key, &mut reply, &mut |part| match part {
            Part::Thought(t) => {
                let i = *thought.get_or_insert_with(|| chat.push(json!({"type": "think", "text": "", "state": "running"})));
                chat.append(i, "text", t);
            }
            Part::Text(t) => {
                if text.is_none() {
                    end_thought(thought);
                }
                let i = *text.get_or_insert_with(|| chat.push(json!({"type": "text", "text": "", "model": body.at("model")})));
                chat.append(i, "text", t);
            }
        })
        .await;
        if text.is_none() {
            end_thought(thought);
        }
        match done {
            Ok(()) => return Ok(reply),
            Err(e) => {
                let broken = e.contains("could not be reached (HTTP 5") || e.starts_with("The connection to the model broke");
                if !broken || tries == 2 || text.is_some() || thought.is_some() || !reply.calls.is_empty() {
                    return Err(e);
                }
                tries += 1;
                tokio::time::sleep(Duration::from_secs(2 * tries)).await;
            }
        }
    }
}

/// The arguments as the user sees them. Contents of files are in the diff.
fn shown(name: &str, args: &Value) -> Value {
    let mut out = args.clone();
    for key in ["content", "old_text", "new_text"] {
        if matches!(name, "write_file" | "edit_file") {
            out.del(key);
        }
    }
    if stringify(&out).len() > MAX_ITEM { json!({"arguments": tools::shorten(&stringify(&out), 4000)}) } else { out }
}

#[allow(clippy::too_many_arguments)]
async fn call(chat: &Chat, folder: Option<&Path>, mode: &str, catalog: &Catalog, help: Option<&Help>, remote: &tools::Remote, id: &str, name: &str, args: &str) -> Done {
    let mut started = now_ms();
    let parsed = if args.trim().is_empty() { Some(json!({})) } else { jsval::parse(args).filter(Value::is_object) };
    let Some(args) = parsed else {
        chat.push(json!({"type": "tool", "id": id, "name": name, "args": {}, "state": "failed", "output": "The model sent invalid arguments"}));
        return Done::error("The arguments are not valid JSON. Call the tool again with a JSON object.");
    };
    if name == "update_plan" {
        let steps: Vec<Value> = args.at("steps").items().iter().take(30).map(|s| json!({"text": s.at("text"), "status": s.at("status")})).collect();
        // One plan for each request, always the latest.
        let old = chat.with(|l| {
            let from = l.thread.items.iter().rposition(|i| i.at("type").eq_str("user")).unwrap_or(0);
            (from..l.thread.items.len()).find(|i| l.thread.items[*i].at("type").eq_str("plan"))
        });
        match old {
            Some(i) => chat.update(i, |item| item.set("steps", steps)),
            None => {
                chat.push(json!({"type": "plan", "steps": steps}));
            }
        }
        return Done::ok("Shown to the user");
    }
    let server = remote.get(name);
    let mut item = json!({"type": "tool", "id": id, "name": name, "args": shown(name, &args), "state": "running"});
    if let Some((connection, tool)) = server {
        item.set("server", connection.name.clone());
        item.set("tool", tool.clone());
    }

    // What the user has to agree to is shown before.
    let always = chat.with(|l| l.always.clone());
    let permit = if name == "ask_user" { Permit::Ask { key: None, why: "" } } else { tools::permit(folder, mode, name, &args, &always) };
    if let (Some(folder), "edit_file" | "write_file", Permit::Ask { .. }) = (folder, name, &permit) {
        match tools::preview(folder, name, &args) {
            Ok(diff) => item.set("diff", diff),
            // It cannot work, so there is nothing to ask.
            Err(e) => {
                item.set("state", "failed");
                item.set("output", e.clone());
                chat.push(item);
                return Done::error(e);
            }
        }
    }
    if let Permit::Refuse(why) = permit {
        item.set("state", "denied");
        item.set("output", why);
        chat.push(item);
        return Done::error(why);
    }
    // It would only fail, so nobody has to be asked.
    if let Some(why) = help.filter(|_| name == "run_command").and_then(|h| h.refusal(args.at("command").text())) {
        item.set("state", "denied");
        item.set("unfit", true);
        item.set("output", why.clone());
        chat.push(item);
        return Done::error(why);
    }
    let i = if let Permit::Ask { key, why } = permit {
        item.set("state", "waiting");
        item.set("why", why);
        item.set("always", key.is_some());
        let (tx, rx) = oneshot::channel::<Answer>();
        chat.with(|l| l.waiting.insert(id.to_string(), tx));
        let i = chat.push(item);
        chat.save();
        let Ok(answer) = rx.await else { return Done::error("The user stopped this.") };
        if name == "ask_user" {
            let text = if answer.text.trim().is_empty() { "The user has no preference. Decide yourself.".to_string() } else { answer.text };
            chat.update(i, |item| {
                item.set("state", "done");
                item.set("output", text.clone());
            });
            return Done::ok(text);
        }
        if answer.decision != "once" && answer.decision != "always" {
            let said = if answer.text.trim().is_empty() { String::new() } else { format!(" They said: {}", answer.text) };
            chat.update(i, |item| {
                item.set("state", "denied");
                item.set("output", answer.text.clone());
            });
            return Done::error(format!("The user said no to this.{said}"));
        }
        if let Some(key) = key.filter(|_| answer.decision == "always") {
            chat.with(|l| l.always.push(key));
        }
        chat.update(i, |item| item.set("state", "running"));
        started = now_ms();
        i
    } else {
        chat.push(item)
    };

    let mut seen = chat.with(|l| std::mem::take(&mut l.seen));
    let roots = chat.with(|l| l.roots.clone());
    let none = || Done::error("Choose a working folder first");
    let mut done = match (name, folder) {
        ("read_file", _) => tools::read_file(folder, &roots, &args, &mut seen),
        ("find_files", Some(f)) => tools::find_files(f, &args).await,
        ("search", Some(f)) => tools::search(f, &args).await,
        ("edit_file" | "write_file", Some(f)) => tools::change(f, name, &args, &mut seen),
        ("run_command", Some(f)) => {
            let mut size = 0;
            tools::run_command(f, &chat.id, &args, |text| {
                // The rest is in the result.
                size += text.len();
                if size < 200_000 {
                    chat.append(i, "output", text);
                }
            })
            .await
        }
        ("command_output", Some(_)) => {
            tokio::time::sleep(Duration::from_millis(500)).await;
            match tools::background_output(args.at("id").text(), &chat.id, args.at("stop").truthy()) {
                Some((new, ended)) => Done::ok(format!("{}\n({})", if new.is_empty() { "No new output" } else { new.trim_end() }, ended.as_deref().unwrap_or("Still running"))),
                None => Done::error("There is no such command"),
            }
        }
        ("find_files" | "search" | "edit_file" | "write_file" | "run_command" | "command_output", None) => none(),
        (rgecosystem::GUIDE, Some(_)) if help.is_some() => {
            rgecosystem::guide(args.at("topic").text()).map_or_else(|| Done::error("There is no guide for that"), Done::ok)
        }
        ("use_skill", _) => match catalog.skills.iter().find(|s| s.on && s.name == args.at("name").text()) {
            Some(skill) => use_skill(chat, skill),
            None => Done::error("There is no such skill"),
        },
        _ => match server {
            Some((connection, tool)) => match connection.call(tool, args.clone()).await {
                Ok((text, images, failed)) => Done { text: if text.is_empty() && images.is_empty() { "(Empty result)".into() } else { text }, images, failed, ..Default::default() },
                Err(e) => Done::error(e),
            },
            None => Done::error(format!("There is no tool {name}")),
        },
    };
    let broke = match name {
        "run_command" => done.failed,
        "command_output" => re!(r"\(Ended with exit code (?!0\))").test(&done.text),
        _ => false,
    };
    if let Some(why) = help.filter(|_| broke).and_then(|h| h.explain(&done.text)) {
        done.text += &format!("\n\n{why}");
    }
    chat.with(|l| {
        l.seen = seen;
        if let Some((path, before)) = &done.before {
            let turn = l.thread.items.iter().rposition(|i| i.at("type").eq_str("user")).unwrap_or(0);
            let after = std::fs::read_to_string(path).unwrap_or_default();
            l.thread.undo.push(Undo { turn, path: path.clone(), before: before.clone(), after });
            // Old ones take a lot of room.
            while l.thread.undo.iter().map(|u| u.after.len() + u.before.as_ref().map_or(0, String::len)).sum::<usize>() > 8 << 20 {
                l.thread.undo.remove(0);
            }
        }
    });
    chat.update(i, |item| {
        item.set("state", if done.failed { "failed" } else { "done" });
        item.set("ms", now_ms() - started);
        let text = if name == "use_skill" || (name == rgecosystem::GUIDE && !done.failed) { "" } else { &done.text };
        item.set("output", tools::shorten(text, MAX_ITEM));
        if let Some(diff) = &done.diff {
            item.set("diff", diff.clone());
        }
        if !done.images.is_empty() {
            item.set("images", done.images.clone());
        }
        if let Some(id) = &done.background {
            item.set("background", id.clone());
        }
    });
    done
}

/// Its instructions, and from now on the right to read its folder.
pub fn use_skill(chat: &Chat, skill: &extensions::Skill) -> Done {
    let Some(text) = skill.load() else { return Done::error("The skill cannot be read") };
    if let Some(dir) = skill.file.parent() {
        chat.with(|l| {
            if !l.roots.iter().any(|r| r == dir) {
                l.roots.push(dir.into());
            }
        });
    }
    Done::ok(text)
}

/// Puts back the files that the agent changed for the request at `turn`.
pub fn undo(chat: &Chat, turn: usize) -> Result<usize, String> {
    let (changes, folder) = chat.with(|l| (l.thread.undo.iter().filter(|u| u.turn == turn).cloned().collect::<Vec<_>>(), l.thread.folder.clone()));
    let folder = folder.ok_or("There is no working folder")?;
    let mut paths: Vec<_> = changes.iter().map(|u| u.path.clone()).collect();
    paths.sort();
    paths.dedup();
    if paths.is_empty() {
        return Err("There is nothing to undo".into());
    }
    let steps: Vec<(&Undo, &Undo)> = paths.iter().filter_map(|p| {
        let mut of = changes.iter().filter(|u| u.path == *p);
        let first = of.next()?;
        Some((first, of.next_back().unwrap_or(first)))
    }).collect();
    for (first, last) in &steps {
        files::inside(&folder, &first.path.to_string_lossy())?;
        let now = std::fs::read_to_string(&first.path).unwrap_or_default();
        if now != last.after {
            return Err(format!("{} has changed since. Nothing was undone.", files::shown(&folder, &first.path)));
        }
    }
    for (first, _) in &steps {
        match &first.before {
            Some(text) => files::write_text(&first.path, text)?,
            None => std::fs::remove_file(&first.path).map_err(|e| e.to_string())?,
        }
    }
    chat.with(|l| {
        l.thread.undo.retain(|u| u.turn != turn);
        l.seen.clear();
        l.thread.messages.push(json!({"role": "user", "content": "[The user has undone the file changes you made for this request. The files are as they were before it.]"}));
    });
    chat.update(turn, |item| item.set("undone", true));
    chat.save();
    Ok(paths.len())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_call_gets_a_result() {
        let call = |id: &str| json!({"role": "assistant", "tool_calls": [{"id": id, "function": {"name": "x", "arguments": "{}"}}, {"id": "b"}]});
        let mut all = vec![call("a"), json!({"role": "tool", "tool_call_id": "a", "content": "ok"}), json!({"role": "user", "content": "hi"}), call("c")];
        complete(&mut all);
        let shape: Vec<String> = all.iter().map(|m| format!("{}{}", m.at("role").text(), m.at("tool_call_id").text())).collect();
        assert_eq!(shape, ["assistant", "toola", "toolb", "user", "assistant", "toolc", "toolb"]);
        let before = all.clone();
        complete(&mut all);
        assert_eq!(all, before);
    }

    #[test]
    fn puts_streamed_calls_together() {
        let mut reply = Reply::default();
        let mut text = String::new();
        let mut show = |p: Part| if let Part::Text(t) = p { text += t };
        for delta in [
            json!({"content": "Hi"}), json!({"tool_calls": [{"index": 0, "id": "1", "function": {"name": "search", "arguments": ""}}]}),
            json!({"tool_calls": [{"index": 0, "function": {"arguments": "{\"pattern\":"}}]}), json!({"tool_calls": [{"index": 0, "function": {"arguments": "\"x\"}"}}, {"index": 1, "id": "2", "function": {"name": "find_files"}}]}),
        ] {
            take(&mut reply, &delta, &Value::Null, &Value::Null, &mut show).unwrap();
        }
        assert_eq!(text, "Hi");
        assert_eq!(reply.calls, [("1".into(), "search".into(), "{\"pattern\":\"x\"}".into()), ("2".into(), "find_files".into(), String::new())]);
    }
}
