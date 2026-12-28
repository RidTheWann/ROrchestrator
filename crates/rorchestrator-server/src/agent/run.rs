//! One turn: the model answers or uses tools, until it has nothing more to do.

use super::chats::{Answer, Chat, Input, Live, Thread, Undo};
use super::extensions::{self, Catalog};
use super::mcp::{self, Connection};
use super::rgecosystem::{self, Help};
use super::room::{self, Before, Room};
use super::team::{DELEGATE, Team};
use super::tools::{self, Done, Permit};
use super::{enhance, files, first_line, proof};
use crate::api::system::process::{command, output, which};
use crate::chat::run::{Inside, Seat};
use crate::chat::{handler, window};
use bytes::Bytes;
use futures_util::{StreamExt, future::join_all};
use http::{HeaderValue, header};
use jsval::{Js, JsMut, Value, env::now_ms, json, re, stringify};
use std::path::Path;
use std::sync::Arc;
use std::time::Duration;
use tokio::sync::{Notify, oneshot};
use tokio::task::JoinHandle;

const MAX_STEPS: usize = 200;
const MAX_ITEM: usize = 12_000;
const SYSTEM: &str = include_str!("system.md");
/// What this program says to the model in the name of the user begins with one of these.
const SUMMARY: &str = "[Summary of the conversation so far]";
const PICTURES: &str = "[Pictures that the tools returned]";
const CHECKED: &str = "[Check of your answer by ROrchestrator, not by the user]";
const UNDONE: &str = "[The user has undone the file changes you made for this request. The files are as they were before it.]";
/// What the user sees after a summary.
const SUMMARIZED: &str = "The earlier conversation was summarized to make room.";

/// Sends a request to a model through the gateway, with its accounts, combos and savers.
async fn send(body: &Value, key: Option<&str>, inside: &Inside) -> Result<axum::response::Response, String> {
    let mut req = http::Request::post("/v1/chat/completions").header(header::CONTENT_TYPE, "application/json").header(header::USER_AGENT, "ROrchestrator Agent");
    if let Some(key) = key {
        req = req.header(header::AUTHORIZATION, HeaderValue::from_str(&format!("Bearer {key}")).map_err(|_| "Invalid API key")?);
    }
    let (parts, ()) = req.extension(inside.clone()).body(()).map_err(|e| e.to_string())?.into_parts();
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
pub fn problem(status: u16, bytes: &[u8]) -> String {
    let v = jsval::parse_body(bytes).unwrap_or_default();
    let said = v.at("error").at("message").non_empty().or(v.at("error").non_empty()).or(v.at("message").non_empty());
    let said: String = said.unwrap_or_default().chars().take(600).collect();
    if said.is_empty() { format!("The model could not be reached (HTTP {status}).") } else { said }
}

/// The text of a short request.
pub async fn ask(model: &str, messages: Value, key: Option<&str>) -> Result<String, String> {
    let mut turn = Reply::default();
    // Nothing here is worth the work of a team.
    let inside = Inside { seat: Seat::Lead, ..Inside::default() };
    stream(&json!({"model": model, "messages": messages, "stream": true}), key, &inside, &mut turn, &mut |_| {}).await?;
    if turn.text.trim().is_empty() { Err("The model returned no text. Try another model.".into()) } else { Ok(turn.text) }
}

/// What a model answered.
#[derive(Default)]
pub struct Reply {
    pub text: String,
    pub thought: String,
    /// `{id, name, arguments}`
    pub calls: Vec<(String, String, String)>,
    pub usage: Value,
    pub finish: String,
}

pub enum Part<'a> {
    Text(&'a str),
    Thought(&'a str),
}

pub async fn stream(body: &Value, key: Option<&str>, inside: &Inside, reply: &mut Reply, show: &mut (dyn FnMut(Part) + Send)) -> Result<(), String> {
    let res = send(body, key, inside).await?;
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
        return Box::pin(stream(&whole, key, inside, reply, show)).await;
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

/// The rules of a project, as its people have written them down for agents.
pub fn guides(folder: &Path) -> String {
    let found = enhance::GUIDES.into_iter().filter_map(|name| Some((name, files::read_here(folder, name)?)));
    let one = |(name, text): (&str, String)| {
        let text: String = text.chars().take(24_000).collect();
        format!("\n# From {name}, how the user wants work done in this project\n\n{}\n", text.trim())
    };
    found.filter(|(_, text)| !text.trim().is_empty()).take(2).map(one).collect()
}

/// What the model is told before the conversation, and how much of it is about the project.
async fn system(folder: Option<&Path>, mode: &str, catalog: &Catalog, help: Option<&Help>, local: bool) -> (String, usize) {
    let mut project = 0;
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
            let guides = guides(folder);
            project = guides.len();
            out += &guides;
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
    (out, project)
}

/// Every tool call needs a result, also when the user stopped in between.
pub fn complete(messages: &mut Vec<Value>) {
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

/// Makes room: first the oldest results of tools, as many as needed, then a summary that leaves the
/// latest steps as they are. `before`: characters that stand before the conversation. `refused`: the
/// provider has just refused a request of so many tokens as too long. With `now` the user wants
/// all the room there is.
async fn compact(chat: &Chat, model: &str, key: Option<&str>, before: usize, refused: Option<f64>, now: bool) -> Result<(), String> {
    let (mut messages, tokens) = chat.with(|l| (l.thread.messages.clone(), l.thread.tokens.clone()));
    let room = Room::of(model, &tokens, refused);
    let tokens = |messages: &[Value]| room.tokens(room::bytes(messages) + before);
    if !now && tokens(&messages) <= room.most {
        return Ok(());
    }
    let latest = if now { messages.len() } else { room::recent(&messages, room.recent()) };
    if !now {
        room::forget(&mut messages, latest, room.goal().saturating_sub(before));
    }
    if now || tokens(&messages) > room.most * 0.8 {
        // A summary would not make this any shorter.
        if refused.is_some() && tokens(&last_request(&messages)) > room.most {
            return Err("This message is too long for the model. Send less at once, or choose a model that can hold more.".into());
        }
        let i = chat.push(json!({"type": "note", "text": "Summarizing the earlier conversation…", "state": "running"}));
        complete(&mut messages);
        let mut question = messages.clone();
        question.push(json!({"role": "user", "content": "Write a handover for a colleague who continues this conversation without seeing it. Include: what the user wants, in their own words where they matter; decisions and preferences; what was done, with file paths; the state of the work, including checks and failures; what is next. Facts only, no introduction."}));
        room::fit(&mut question, room.bytes(room.most));
        let summary = match ask(model, Value::Array(question), key).await {
            Ok(s) => s,
            Err(e) => {
                chat.update(i, |item| *item = json!({"type": "note", "text": "The conversation could not be summarized."}));
                return Err(e);
            }
        };
        let summary = json!({"role": "user", "content": format!("{SUMMARY}\n{summary}")});
        messages = if now { vec![summary] } else { room::after(summary, &messages, latest) };
        chat.update(i, |item| *item = json!({"type": "note", "text": SUMMARIZED}));
    }
    chat.with(|l| {
        room::recount(&mut l.thread.tokens, &messages);
        l.thread.messages = messages;
    });
    Ok(())
}

/// What the model still has to work on, word for word.
pub fn last_request(messages: &[Value]) -> Vec<Value> {
    let mut last: Vec<Value> = messages.iter().rfind(|m| is_from_user(m) && m.at("content").is_string()).cloned().into_iter().collect();
    // An answer that is about to be corrected.
    if let [.., answer, check] = messages
        && words(check).starts_with(CHECKED)
    {
        last.extend([answer.clone(), check.clone()]);
    }
    last
}

/// Puts waiting messages of the user into the chat.
fn take_queue(chat: &Chat) -> bool {
    let queue = chat.with(|l| {
        // Nothing may come between a message and its place later on.
        complete(&mut l.thread.messages);
        std::mem::take(&mut l.queue)
    });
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
        let more = text != item.at("text").text();
        let i = chat.push(item);
        chat.with(|l| {
            l.thread.messages.push(from_user(&text, &images));
            if more {
                l.thread.told.push((i, text));
            }
        });
    }
    if any {
        chat.tell();
    }
    any
}

/// A message of the user for the model.
fn from_user(text: &str, images: &[String]) -> Value {
    // Some providers refuse a message without words, or leave it out.
    let text = if text.trim().is_empty() { "(Attachments)" } else { text };
    if images.is_empty() {
        return json!({"role": "user", "content": text});
    }
    let mut parts = vec![json!({"type": "text", "text": text})];
    parts.extend(images.iter().map(|i| json!({"type": "image_url", "image_url": {"url": i}})));
    json!({"role": "user", "content": parts})
}

/// From here on the chat is at work, so that nothing else can change it. What stops the work.
fn begin(l: &mut Live) -> Option<Arc<Notify>> {
    if l.busy {
        return None;
    }
    l.busy = true;
    l.started = now_ms();
    l.stop = Arc::default();
    Some(l.stop.clone())
}

/// Does the work that has begun, and leaves the chat in order however it ends.
async fn carry(chat: &Chat, stop: Arc<Notify>, local: bool, work: impl Future<Output = Result<(), String>>) -> Result<(), String> {
    let work = futures_util::FutureExt::catch_unwind(std::panic::AssertUnwindSafe(work));
    let end = tokio::select! {
        r = work => r.unwrap_or_else(|_| Err("Something went wrong inside ROrchestrator.".into())),
        () = stop.notified() => {
            chat.push(json!({"type": "note", "text": "Stopped"}));
            Ok(())
        }
    };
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
        start(chat, local);
    }
    end
}

/// Starts work on what is in the queue, unless it is going on already.
pub fn start(chat: &Chat, local: bool) {
    let Some(stop) = chat.with(begin) else { return chat.tell() };
    chat.tell();
    let chat = chat.clone();
    tokio::spawn(async move {
        let all = async {
            // Also what went wrong inside is for the user to see.
            let work = futures_util::FutureExt::catch_unwind(std::panic::AssertUnwindSafe(work(&chat, local)));
            if let Err(e) = work.await.unwrap_or_else(|_| Err("Something went wrong inside ROrchestrator.".into())) {
                chat.push(json!({"type": "error", "text": e}));
            }
            Ok(())
        };
        let _ = carry(&chat, stop, local, all).await;
    });
}

/// `/compact`: the user wants room now. It goes on when nobody waits for it any more.
pub fn summarize(chat: &Chat, local: bool) -> Result<JoinHandle<Result<(), String>>, String> {
    let (model, key_id) = chat.with(|l| (l.thread.model.clone(), l.thread.key_id.clone()));
    let key = key(&key_id)?;
    let stop = chat.with(|l| {
        if l.thread.messages.len() < 3 {
            return Err("There is nothing to summarize yet");
        }
        begin(l).ok_or("Wait until the agent has finished")
    })?;
    chat.tell();
    let chat = chat.clone();
    Ok(tokio::spawn(async move { carry(&chat, stop, local, compact(&chat, &model, key.as_deref(), 0, None, true)).await }))
}

async fn work(chat: &Chat, local: bool) -> Result<(), String> {
    take_queue(chat);
    // The request that this is about, also when it is tried again.
    let request = || chat.with(|l| l.thread.items.iter().rposition(is_user).unwrap_or(0));
    let mut from = request();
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

    let known = || folder.as_deref().map(proof::packages).unwrap_or_default();
    let (mut packages, mut corrected) = (known(), false);
    let (mut refused, mut refusals) = (None::<f64>, 0);
    let team = Team::of(&model, key.as_deref()).filter(|_| local);
    let inside = Inside { seat: if team.is_some() { Seat::Lead } else { Seat::Team }, ..Inside::default() };
    for _ in 0..MAX_STEPS {
        // What was reported once is not reported again under the answer to another message.
        if take_queue(chat) && corrected {
            (from, packages, corrected) = (request(), known(), false);
        }
        let mode = chat.with(|l| l.thread.mode.clone());
        let (intro, project) = system(folder.as_deref(), &mode, &catalog, help.as_ref(), local).await;
        let (mut list, remote) = tools::list(folder.is_some(), &mode, &catalog, &servers);
        if help.is_some() && mode != "plan" {
            list.push(rgecosystem::tool());
        }
        list.extend(team.as_ref().map(|t| t.tool(folder.is_some())));
        let tools = if local { stringify(&Value::Array(list.clone())).len() } else { 0 };
        let before = Before { instructions: intro.len() - project, project, tools };
        compact(chat, &model, key.as_deref(), before.all(), refused, false).await?;

        let (sent, room) = chat.with(|l| {
            complete(&mut l.thread.messages);
            (l.thread.messages.clone(), Room::of(&model, &l.thread.tokens, refused))
        });
        let mut messages = vec![json!({"role": "system", "content": intro})];
        messages.extend(sent.iter().cloned());
        let mut body = json!({"model": model, "messages": messages, "stream": true});
        // A remote user gets plain chat, which also models without tools can do.
        if local {
            body.set("tools", list);
        }
        let mut reply = match answer(chat, &body, key.as_deref(), &inside).await {
            // The table of models can be wrong, and so can the count. Less is sent then.
            Err(e) if refusals < 3 && window::is_overflow(&e) => {
                let length = room.tokens(room::bytes(&sent) + before.all());
                // In a combo it can have been any of the members.
                if model.contains('/') {
                    window::learn(&model, length);
                }
                (refused, refusals) = (Some(refused.map_or(length, |r| r.min(length))), refusals + 1);
                continue;
            }
            // Some models have no tools. An answer without them is better than none.
            Err(e) if body.has("tools") && has_no_tools(&e) && !chat.with(|l| l.thread.messages.iter().any(|m| m.at("role").eq_str("tool"))) => {
                chat.push(json!({"type": "note", "text": "This model cannot use tools, so it only answers. Choose another model to work on files."}));
                body.del("tools");
                // Without the tool of the lead the gateway makes the plan for the team.
                let inside = Inside { asked: inside.asked.clone(), ..Inside::default() };
                answer(chat, &body, key.as_deref(), &inside).await?
            }
            other => other?,
        };

        chat.with(|l| {
            let by = inside.asked.lock().map(|m| m.clone()).unwrap_or_default();
            let by = if by.is_empty() { &model } else { &by };
            let before = if body.has("tools") { before } else { Before { tools: 0, ..before } };
            l.thread.tokens = room::counted(&l.thread.tokens, &model, by, &room, &sent, before, &reply.usage);
        });
        chat.tell();

        let calls = calls(&mut reply);
        let message = answered(&reply, &calls);
        if calls.is_empty() && reply.text.trim().is_empty() {
            return Err("The model returned nothing. Try again or choose another model.".into());
        }
        chat.with(|l| l.thread.messages.push(message));
        if calls.is_empty() {
            if reply.finish == "length" {
                chat.push(json!({"type": "note", "text": "The answer was cut off at the limit of the model. Send “continue” to go on."}));
            }
            chat.save();
            if chat.with(|l| !l.queue.is_empty()) {
                continue;
            }
            // A plan names what is not there yet, and a model without tools cannot look.
            let Some(folder) = folder.as_deref().filter(|_| mode != "plan" && body.has("tools") && reply.finish != "length") else { return Ok(()) };
            let thread = chat.with(|l| l.thread.clone());
            let found = proof::look(folder, &thread, from, &reply.text, (!corrected).then_some(&packages)).await;
            if found.is_empty() {
                return Ok(());
            }
            if !corrected {
                chat.update(thread.items.len() - 1, |item| item.set("old", true));
                chat.with(|l| l.thread.messages.push(json!({"role": "user", "content": format!("{CHECKED}\n{}", found.question())})));
            }
            chat.push(found.shown(corrected));
            chat.save();
            if corrected {
                return Ok(());
            }
            corrected = true;
            continue;
        }

        let mut pictures = Vec::new();
        for (id, name, args) in &calls {
            // The user may have chosen another mode since the last step.
            let mode = chat.with(|l| l.thread.mode.clone());
            let done = call(chat, folder.as_deref(), &mode, &catalog, help.as_ref(), &remote, team.as_ref(), id, name, args).await;
            pictures.extend(done.images.iter().map(|i| json!({"type": "image_url", "image_url": {"url": i}})));
            chat.with(|l| l.thread.messages.push(json!({"role": "tool", "tool_call_id": id, "content": tools::shorten(&done.text, if name == DELEGATE { 200_000 } else { 60_000 })})));
        }
        if !pictures.is_empty() {
            let mut parts = vec![json!({"type": "text", "text": PICTURES})];
            parts.extend(pictures);
            chat.with(|l| l.thread.messages.push(json!({"role": "user", "content": parts})));
        }
        chat.save();
    }
    Err(format!("Paused after {MAX_STEPS} steps. Send “continue” to go on."))
}

/// The tools that a model wants to use. Each call has an id then.
pub fn calls(reply: &mut Reply) -> Vec<(String, String, String)> {
    std::mem::take(&mut reply.calls).into_iter().filter(|c| !c.1.is_empty()).map(|(id, name, args)| {
        let id = if id.is_empty() { format!("call_{}", jsval::env::uuid().replace('-', "")) } else { id };
        (id, name, if args.trim().is_empty() { "{}".into() } else { args })
    }).collect()
}

/// An answer as it stands in the conversation.
pub fn answered(reply: &Reply, calls: &[(String, String, String)]) -> Value {
    let mut message = json!({"role": "assistant", "content": if reply.text.is_empty() { Value::Null } else { reply.text.clone().into() }});
    if !calls.is_empty() {
        message.set("tool_calls", calls.iter().map(|(id, name, args)| json!({"id": id, "type": "function", "function": {"name": name, "arguments": args}})).collect::<Vec<_>>());
        if !reply.thought.is_empty() {
            // Some models want their own thoughts back while they use tools.
            message.set("reasoning_content", reply.thought.clone());
        }
    }
    message
}

/// Whether a request failed because the model cannot use tools.
pub fn has_no_tools(error: &str) -> bool {
    re!(r"\b(tools?|function[ _-]?call\w*)\b", "i").test(error)
}

/// Asks the model and shows the answer as it comes. Tries again when nothing had come yet.
async fn answer(chat: &Chat, body: &Value, key: Option<&str>, inside: &Inside) -> Result<Reply, String> {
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
        let done = stream(body, key, inside, &mut reply, &mut |part| match part {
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
    // Each part has its line below.
    if name == DELEGATE {
        return json!({});
    }
    let mut out = args.clone();
    for key in ["content", "old_text", "new_text"] {
        if matches!(name, "write_file" | "edit_file") {
            out.del(key);
        }
    }
    if stringify(&out).len() > MAX_ITEM { json!({"arguments": tools::shorten(&stringify(&out), 4000)}) } else { out }
}

#[allow(clippy::too_many_arguments)]
async fn call(chat: &Chat, folder: Option<&Path>, mode: &str, catalog: &Catalog, help: Option<&Help>, remote: &tools::Remote, team: Option<&Team>, id: &str, name: &str, args: &str) -> Done {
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
        // The mode may have been changed while the question was made.
        chat.with(|l| {
            let mode = l.thread.mode.clone();
            l.set_mode(&mode);
        });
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
        (DELEGATE, _) if let Some(team) = team => team.run(chat, i, folder, &args).await,
        (super::web::SEARCH, _) => super::web::search(&args, key(&chat.with(|l| l.thread.key_id.clone())).unwrap_or_default().as_deref()).await,
        (super::web::PAGE, _) => super::web::page(&args).await,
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
            // Undone and then tried again: from now on it is each step that is undone, not the request.
            if l.thread.items.get(turn).is_some_and(|item| item.at("undone").truthy()) {
                for step in turn + 1..i {
                    if is_change(&l.thread.items[step]) {
                        l.update(step, |item| item.set("undone", true));
                    }
                }
                l.update(turn, |item| { item.del("undone"); });
            }
            // Old ones take a lot of room.
            while l.thread.undo.iter().map(|u| u.after.len() + u.before.as_ref().map_or(0, String::len)).sum::<usize>() > 8 << 20 {
                l.thread.undo.remove(0);
            }
        }
    });
    chat.update(i, |item| {
        item.set("state", if done.failed { "failed" } else { "done" });
        item.set("ms", now_ms() - started);
        let text = if name == "use_skill" || (name == DELEGATE && item.has("team")) || (name == rgecosystem::GUIDE && !done.failed) { "" } else { &done.text };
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

/// A step that changed a file.
fn is_change(item: &Value) -> bool {
    item.at("type").eq_str("tool") && item.at("state").eq_str("done") && item.has("diff")
}

/// Puts back the files that the agent changed for the request at `turn`.
pub fn undo(chat: &Chat, turn: usize) -> Result<usize, String> {
    // In one go, so that no other window can change the chat meanwhile.
    let files = chat.with(|l| {
        if l.busy {
            return Err("Wait until the agent has finished".into());
        }
        let changes: Vec<Undo> = l.thread.undo.iter().filter(|u| u.turn == turn).cloned().collect();
        let files = put_back(l.thread.folder.as_deref().ok_or("There is no working folder")?, &changes)?;
        l.thread.undo.retain(|u| u.turn != turn);
        l.seen.clear();
        l.thread.messages.push(json!({"role": "user", "content": UNDONE}));
        l.update(turn, |item| item.set("undone", true));
        Ok::<_, String>(files)
    })?;
    chat.save();
    Ok(files)
}

/// The files as they were before `changes`, which are in the order in which they were made. Nothing
/// is written unless all of it can be, and never over something that the agent did not write.
fn put_back(folder: &Path, changes: &[Undo]) -> Result<usize, String> {
    let mut paths: Vec<_> = changes.iter().map(|u| &u.path).collect();
    paths.sort();
    paths.dedup();
    if paths.is_empty() {
        return Err("There is nothing to undo".into());
    }
    let mut todo: Vec<(&Path, Option<&str>, &str)> = Vec::new();
    for path in paths {
        let of: Vec<&Undo> = changes.iter().filter(|u| u.path == *path).collect();
        let (before, after) = (of[0].before.as_deref(), of[of.len() - 1].after.as_str());
        files::inside(folder, &path.to_string_lossy())?;
        let now = match std::fs::read(path) {
            Ok(bytes) => Some(bytes),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => None,
            Err(e) => return Err(format!("{}: {e}. Nothing was undone.", files::shown(folder, path))),
        };
        // A file that was only needed for a while is gone already.
        if now.as_deref() == before.map(str::as_bytes) {
            continue;
        }
        // Somebody else may have worked on it between two changes. If it was gone then, nothing is lost.
        let foreign = of.windows(2).any(|w| w[1].before.as_ref().is_some_and(|b| *b != w[0].after));
        if now.as_deref() != Some(after.as_bytes()) || foreign {
            return Err(format!("{} has changed since. Nothing was undone.", files::shown(folder, path)));
        }
        todo.push((path, before, after));
    }
    for (n, (path, before, _)) in todo.iter().enumerate() {
        let done = match before {
            Some(text) => files::write_text(path, text),
            None => std::fs::remove_file(path).map_err(|e| e.to_string()),
        };
        if let Err(e) = done {
            for (path, _, after) in &todo[..n] {
                let _ = files::write_text(path, after);
            }
            return Err(format!("{}: {e}. Nothing was undone.", files::shown(folder, path)));
        }
    }
    Ok(todo.len())
}

/// A message that was taken out of a chat.
#[derive(Debug, Default)]
pub struct Taken {
    pub text: String,
    pub images: Vec<String>,
    /// Name and text of attached files.
    pub files: Vec<(String, String)>,
    /// Names of attached files whose text is not there any more.
    pub missing: Vec<String>,
    /// How many files were put back.
    pub restored: usize,
}

fn is_user(item: &Value) -> bool {
    item.at("type").eq_str("user")
}

fn words(message: &Value) -> &str {
    message.at("content").as_str().unwrap_or_else(|| message.at("content").nth(0).at("text").text())
}

/// Not what the program says in the place of the user.
pub fn is_from_user(message: &Value) -> bool {
    message.at("role").eq_str("user") && ![SUMMARY, PICTURES, CHECKED, UNDONE].iter().any(|p| words(message).starts_with(p))
}

/// Where the message at `turn` is among those that the model gets. `None` if they were summarized since.
fn place(thread: &Thread, turn: usize) -> Option<usize> {
    let after = &thread.items[turn..];
    if after.iter().any(|i| i.at("text").eq_str(SUMMARIZED)) {
        return None;
    }
    let from_end = after.iter().filter(|i| is_user(i)).count().checked_sub(1)?;
    let (i, message) = thread.messages.iter().enumerate().rev().filter(|(_, m)| is_from_user(m)).nth(from_end)?;
    let shown = thread.items[turn].at("text").text();
    // `/name` stands for a longer text.
    (words(message).starts_with(shown) || shown.starts_with('/')).then_some(i)
}

/// The conversation as the user sees it, for a model that has only a summary with later things in it.
fn retold(thread: &Thread) -> Vec<Value> {
    let mut out: Vec<Value> = Vec::new();
    for (i, item) in thread.items.iter().enumerate() {
        let message = match item.at("type").text() {
            "user" => {
                let told = thread.told.iter().find(|t| t.0 == i).map_or(item.at("text").text(), |t| &t.1);
                from_user(told, &item.at("images").items().iter().map(|i| i.text().to_string()).collect::<Vec<_>>())
            }
            "text" => json!({"role": "assistant", "content": item.at("text")}),
            _ => continue,
        };
        match out.last_mut().filter(|m| m.at("role") == message.at("role") && m.at("content").is_string() && message.at("content").is_string()) {
            Some(last) => {
                let all = format!("{}\n\n{}", last.at("content").text(), message.at("content").text());
                last.set("content", all);
            }
            None => out.push(message),
        }
    }
    out
}

/// The files that were attached to a message. Their text is at its end.
fn attached(text: &str, names: &[Value]) -> Vec<(String, String)> {
    let mut rest = text;
    let mut out = Vec::new();
    for (n, name) in names.iter().enumerate() {
        let head = |name: &Value| format!("\n\n<file name=\"{}\">\n", name.text());
        let Some((_, body)) = rest.split_once(&head(name)) else { break };
        let end = names.get(n + 1).and_then(|next| body.find(&head(next))).unwrap_or(body.len());
        out.push((name.text().to_string(), body[..end].trim_end_matches("\n</file>").to_string()));
        rest = &body[end..];
    }
    out
}

/// Takes the message at `turn` and all that came after it out of the chat, also for the model. With
/// `files`, what the agent changed since then is put back first; if that cannot be, nothing happens.
/// Neither does it with `whole` if an attached file could not be sent again.
pub fn rewind(chat: &Chat, turn: usize, files: bool, whole: bool) -> Result<Taken, String> {
    // In one go: what another window sends meanwhile comes after it.
    let (taken, gone) = chat.with(|l| {
        if l.busy {
            return Err("Wait until the agent has finished".into());
        }
        let t = &mut l.thread;
        let item = t.items.get(turn).filter(|i| is_user(i)).cloned().ok_or("This message is not there any more")?;
        let mut taken = Taken { text: item.at("text").text().into(), ..Taken::default() };
        taken.images = item.at("images").items().iter().map(|i| i.text().into()).collect();
        let place = place(t, turn);
        let told = t.told.iter().find(|t| t.0 == turn).map(|t| t.1.as_str()).or(place.map(|i| words(&t.messages[i]))).unwrap_or_default();
        let names = item.at("files").items();
        taken.files = attached(told, names);
        taken.missing = names.iter().skip(taken.files.len()).map(|n| n.text().to_string()).collect();
        if whole && !taken.missing.is_empty() {
            return Err("The text of an attached file is not there any more. Send a new message with the file.".into());
        }
        if files {
            let mut undone = false;
            // Undo forgets the oldest changes when there are many.
            let made = t.items[turn..].iter().filter(|i| {
                if is_user(i) {
                    undone = i.at("undone").truthy();
                }
                !undone && is_change(i) && !i.at("undone").truthy()
            }).count();
            let changes: Vec<Undo> = t.undo.iter().filter(|u| u.turn >= turn).cloned().collect();
            if changes.len() < made {
                return Err("Some of the changes are too old to be put back. Nothing was changed.".into());
            }
            if !changes.is_empty() {
                taken.restored = put_back(t.folder.as_deref().ok_or("There is no working folder")?, &changes)?;
            }
        }
        // From here on nothing can go wrong.
        let gone = t.items.split_off(turn);
        t.undo.retain(|u| u.turn < turn);
        t.told.retain(|t| t.0 < turn);
        let undone = match place {
            Some(i) => t.messages.split_off(i).iter().any(|m| words(m) == UNDONE),
            None => {
                t.messages = retold(t);
                true
            }
        };
        // That an earlier request was undone stood among what has gone.
        if undone && t.items.iter().any(|i| i.at("undone").truthy()) {
            t.messages.push(json!({"role": "user", "content": UNDONE}));
        }
        if turn == 0 && t.title == first_line(&taken.text) {
            t.title.clear();
        }
        room::recount(&mut t.tokens, &t.messages);
        // What it read then, it does not know any more.
        l.seen.clear();
        Ok::<_, String>((taken, gone))
    })?;
    // Nobody could stop these any more.
    for id in gone.iter().filter_map(|i| i.at("background").non_empty()) {
        tools::background_output(id, &chat.id, true);
    }
    chat.save();
    chat.refresh();
    Ok(taken)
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
    fn a_message_is_found_among_those_of_the_model() {
        let user = |t: &str| json!({"type": "user", "text": t});
        let says = |role: &str, t: &str| json!({"role": role, "content": t});
        let picture = json!({"role": "user", "content": [{"type": "text", "text": PICTURES}, {"type": "image_url"}]});
        let mut t = Thread {
            items: vec![user("one"), json!({"type": "text", "text": "a"}), json!({"type": "text", "text": "b"}), user("/review"), json!({"type": "tool"}), user("three")],
            messages: vec![says("user", "one"), says("assistant", "a"), says("user", UNDONE), says("user", "Review the changes"), picture, says("user", "three\n\n<file name=\"x\">\n1\n</file>")],
            ..Default::default()
        };
        assert_eq!([0, 3, 5].map(|turn| place(&t, turn)), [Some(0), Some(3), Some(5)]);
        // Only a summary is left, and it tells of what came later.
        t.items.push(json!({"type": "note", "text": SUMMARIZED}));
        t.messages = vec![says("user", &format!("{SUMMARY}\nAll of it")), says("user", "three")];
        assert_eq!(place(&t, 5), None);
        let early = Thread { items: t.items[..3].to_vec(), ..Default::default() };
        assert_eq!(retold(&early), [says("user", "one"), says("assistant", "a\n\nb")]);
        // After the summary the way back is known again.
        t.items.push(user("four"));
        t.messages.push(says("user", "four"));
        assert_eq!(place(&t, 7), Some(2));
    }

    #[test]
    fn a_summary_keeps_the_request_and_not_the_check() {
        let says = |role: &str, text: &str| json!({"role": role, "content": text});
        let check = format!("{CHECKED}\nYour answer does not hold yet");
        let mut all = vec![says("user", "one"), says("assistant", "a"), says("user", "two"), says("assistant", "b")];
        assert_eq!(last_request(&all), [says("user", "two")]);
        all.push(says("user", &check));
        assert_eq!(last_request(&all), [says("user", "two"), says("assistant", "b"), says("user", &check)]);
        all.push(says("assistant", "c"));
        assert_eq!(last_request(&all), [says("user", "two")]);
    }

    #[test]
    fn what_was_attached_is_told_again() {
        let files = "\n\n<file name=\"x\">\n1\n</file>";
        let thread = Thread {
            items: vec![json!({"type": "user", "text": "", "images": ["data:image/png;base64,AA=="]}), json!({"type": "text", "text": "A cat"}), json!({"type": "user", "text": "", "files": ["x"]}), json!({"type": "user", "text": "and?"})],
            told: vec![(2, files.into())],
            ..Default::default()
        };
        let all = retold(&thread);
        assert_eq!(all[0].at("content").nth(0).at("text").text(), "(Attachments)");
        assert!(all[0].at("content").nth(1).at("image_url").has("url"));
        assert_eq!(all[2].at("content").text(), format!("{files}\n\nand?"));
    }

    #[test]
    fn files_go_back_only_over_what_the_agent_wrote() {
        let dir = std::env::temp_dir().join(format!("ror-back-{}", jsval::env::uuid()));
        std::fs::create_dir_all(&dir).unwrap();
        let folder = dir.canonicalize().unwrap();
        let undo = |name: &str, before: Option<&str>, after: &str| Undo { turn: 0, path: folder.join(name), before: before.map(str::to_string), after: after.into() };
        let write = |name: &str, bytes: &[u8]| std::fs::write(folder.join(name), bytes).unwrap();
        let read = |name: &str| std::fs::read_to_string(folder.join(name)).unwrap();
        // A script that was made and removed again is no obstacle.
        write("a", b"new");
        assert_eq!(put_back(&folder, &[undo("a", Some("old"), "new"), undo("check.sh", None, "true")]), Ok(1));
        assert_eq!(read("a"), "old");
        // Somebody wrote between two changes of the same request.
        write("a", b"both");
        assert!(put_back(&folder, &[undo("a", Some("old"), "new"), undo("a", Some("new, and mine"), "both")]).is_err());
        assert_eq!(read("a"), "both");
        // Made, removed and made again.
        write("a", b"two");
        assert_eq!(put_back(&folder, &[undo("a", Some("old"), "one"), undo("a", None, "two")]), Ok(1));
        // A program has filled the empty file since, and not with text.
        write("a", b"new");
        write("data.db", b"\xff\x00\xfe");
        assert!(put_back(&folder, &[undo("a", Some("old"), "new"), undo("data.db", None, "")]).is_err());
        assert_eq!(read("a"), "new");
        assert!(folder.join("data.db").exists());
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn attached_files_come_back() {
        let text = "look\n\n<file name=\"a.txt\">\none\n</file>\n\n<file name=\"b.txt\">\ntwo\n\n</file>";
        let names = [json!("a.txt"), json!("b.txt")];
        assert_eq!(attached(text, &names), [("a.txt".to_string(), "one".to_string()), ("b.txt".to_string(), "two\n".to_string())]);
        assert_eq!(attached("look", &names), []);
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
