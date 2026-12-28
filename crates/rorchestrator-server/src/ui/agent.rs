//! Agent Chat. The page works without scripts as a plain chat; `ui/js/agent*.js` makes it
//! the coding agent of `crate::agent`. The browser and the desktop program show the same page.
use super::*;
use crate::agent::{self, COOKIE, Message, Who, remote};
use std::fmt::Write;

const PATH: &str = "/dashboard/agent";
const YEAR: i64 = 31_536_000;
/// Value, name and explanation. What they allow is decided in `agent::tools`.
const MODES: [(&str, &str, &str); 5] = [
    ("ask", "Ask first", "Reads by itself. Asks before every change and command."),
    ("edits", "Accept edits", "Changes files by itself. Asks before commands."),
    ("plan", "Plan", "Only reads, and presents a plan."),
    ("auto", "Full access", "Asks only before steps that are hard to undo."),
    ("ultra", "Ultra access", "Never asks, not even before steps that cannot be undone."),
];

fn who(c: &Context, headers: &HeaderMap) -> Result<Who> {
    if let Some(device) = &c.device {
        return Ok(device.who());
    }
    agent::who(headers, c.local).ok_or_else(|| "Reopen Agent Chat to start a new session".into())
}

/// Bold and code within a line. Unpaired marks stay as they were written.
fn inline_html(line: &str) -> String {
    fn marked(text: &str, mark: &str, tag: &str, plain: &dyn Fn(&str) -> String) -> String {
        let parts: Vec<_> = text.split(mark).collect();
        if parts.len() % 2 == 0 {
            return plain(text);
        }
        let part = |(n, part): (usize, &&str)| match n % 2 {
            1 if part.is_empty() => format!("{mark}{mark}"),
            1 => format!("<{tag}>{}</{tag}>", esc(part)),
            _ => plain(part),
        };
        parts.iter().enumerate().map(part).collect()
    }
    marked(line, "`", "code", &|text| marked(text, "**", "strong", &|text| esc(text)))
}

#[test]
fn answers_are_formatted_and_escaped() {
    let html = |text: &str| message_html(text).replace(DATA, "");
    assert_eq!(html("a **b** `<c>`"), "<div>a <strong>b</strong> <code>&lt;c&gt;</code></div>");
    assert_eq!(html("2 ** 3 <b>"), "<div>2 ** 3 &lt;b&gt;</div>");
    assert_eq!(html("## T\nx"), "<div><strong class=\"title\">T</strong>\nx</div>");
}

fn message_html(text: &str) -> String {
    let mut html = String::new();
    for (n, part) in text.split("```").enumerate() {
        if n % 2 == 1 {
            let (language, code) = part
                .split_once('\n')
                .filter(|(l, _)| l.len() <= 24 && !l.contains(' '))
                .unwrap_or(("", part));
            write!(
                html,
                "<pre><small>{}</small><code>{}</code></pre>",
                esc(language),
                esc(code.trim_end())
            )
            .unwrap();
        } else if !part.trim().is_empty() {
            let lines: Vec<_> = part
                .trim_start_matches(['\r', '\n'])
                .trim_end()
                .lines()
                .map(|line| match line.trim_start_matches('#').strip_prefix(' ') {
                    Some(title) if line.starts_with('#') => {
                        format!(r#"<strong class="title">{}</strong>"#, esc(title.trim().trim_matches('*')))
                    }
                    _ => inline_html(line),
                })
                .collect();
            write!(html, "<div>{}</div>", lines.join("\n")).unwrap();
        }
    }
    html
}

pub(super) async fn render(c: &Context) -> Result<Response> {
    // Another computer is known by this cookie; the page is made as if it had it already.
    let session = auth::cookie(&c.headers, COOKIE).filter(|v| v.len() == 36 && id(v)).unwrap_or_else(jsval::env::uuid);
    let mut headers = c.headers.clone();
    if let Ok(value) = HeaderValue::from_str(&format!("{COOKIE}={session}")) {
        headers.append(header::COOKIE, value);
    }
    let mut res = page(c, &who(c, &headers)?, None).await?;
    auth::set_cookie(&mut res, COOKIE, &session, YEAR, jsval::env::now_ms(), auth::wants_secure_cookie(&c.headers));
    Ok(res)
}

fn icon(name: &str) -> String {
    format!(r#"<span class="material-symbols-outlined" aria-hidden="true">{name}</span>"#)
}

/// How a chat is doing, as the ring of the logo. A chat at rest needs no words.
fn ring(state: &str) -> String {
    let (name, label) = match state {
        "ask" => ("ring_ask", "Needs you"),
        "work" => ("ring", "Working"),
        _ => ("ring", ""),
    };
    let said = if label.is_empty() { r#" aria-hidden="true""#.into() } else { format!(r#" role="img" aria-label="{label}" title="{label}""#) };
    format!(r#"<span class="ag-ring" data-state="{state}"{said}>{}</span>"#, icon(name))
}

/// What a chat waits for: the command, the file or the question.
fn asked(items: &[Value]) -> Option<String> {
    let item = items.iter().rfind(|i| i.at("state").eq_str("waiting"))?;
    let args = item.at("args");
    let what = item.at("tool").non_empty().or_else(|| ["command", "path", "question"].iter().find_map(|k| args.at(k).non_empty()));
    Some(what.unwrap_or(item.at("name").text()).chars().take(200).collect())
}

/// The last part of a path, and the one before it if another folder has the same name.
fn folder_name(path: &str, all: &[&str]) -> String {
    let parts = |path: &str| path.split(['/', '\\']).filter(|p| !p.is_empty()).map(str::to_owned).collect::<Vec<_>>();
    let mine = parts(path);
    let same = |other: &&&str| **other != path && parts(other).last() == mine.last();
    let shown = if all.iter().any(|other| same(&other)) { 2 } else { 1 };
    mine[mine.len().saturating_sub(shown)..].join("/")
}

/// How long ago, as short as it can be. `ui/js/agent-list.js` writes it in the language of the reader.
fn age(ms: i64) -> String {
    match ms / 60_000 {
        ..1 => "now".into(),
        m @ 1..60 => format!("{m}m"),
        m @ 60..1440 => format!("{}h", m / 60),
        m @ 1440..10_080 => format!("{}d", m / 1440),
        m => format!("{}w", m / 10_080),
    }
}

/// The chats: first those that wait for the user, then the others by the folder they work in.
/// `ui/js/agent-list.js` draws the same list again when something changes.
fn history(who: &Who, current: &str) -> String {
    let chats = agent::list(who);
    if chats.is_empty() {
        return "<p>Your conversations will appear here.</p>".into();
    }
    let now = jsval::env::now_ms();
    let folders: Vec<&str> = chats.iter().map(|c| c.at("folder").text()).fold(Vec::new(), |mut all, f| {
        if !all.contains(&f) {
            all.push(f);
        }
        all
    });
    let row = |chat: &Value, state: &str, note: &str| {
        let (id, title, updated) = (chat.at("id").text(), chat.at("title").non_empty().unwrap_or("Untitled"), chat.at("updated").as_i64().unwrap_or(0));
        let here = if id == current { r#" aria-current="page""# } else { "" };
        let folder = folder_name(chat.at("folder").text(), &folders);
        let note = if note.is_empty() {
            // Found by the search, though nothing shows it twice.
            format!("<small hidden>{}</small>", esc(&folder))
        } else {
            format!("<small>{}{}</small>", if folder.is_empty() { String::new() } else { format!("<b>{}</b> ", esc(&folder)) }, esc(note))
        };
        // The button needs scripts; without them the open chat has one in its header.
        format!(
            r#"<div class="agent-row" data-id="{0}"><a href="{PATH}?thread={0}" title="{1}"{here}>{2}<span>{1}</span><time datetime="{3}">{4}</time>{note}</a><button type="button" class="agent-icon" data-more aria-haspopup="menu" aria-label="Rename or delete" title="Rename or delete">{5}</button></div>"#,
            esc(id), esc(title), ring(state), jsval::date::iso(updated), esc(&age(now - updated)), icon("more_horiz")
        )
    };
    let (mut needs, mut waits) = (String::new(), 0);
    let mut groups: Vec<(&str, String, usize)> = folders.iter().map(|f| (*f, String::new(), 0)).collect();
    // Plain talk without a folder comes last.
    groups.sort_by_key(|g| g.0.is_empty());
    for chat in &chats {
        let busy = chat.at("busy").truthy();
        let question = busy.then(|| agent::transcript(who, chat.at("id").text())).flatten().and_then(|t| asked(t.at("items").items()));
        if let Some(question) = question {
            needs += &row(chat, "ask", &question);
            waits += 1;
        } else if let Some(group) = groups.iter_mut().find(|g| g.0 == chat.at("folder").text()) {
            group.1 += &row(chat, if busy { "work" } else { "rest" }, "");
            group.2 += 1;
        }
    }
    let mut html = String::new();
    if waits > 0 {
        write!(html, r#"<section class="agent-needs"><h2><span>Needs you</span><small>{}</small></h2>{needs}</section>"#, esc(&waits.to_string())).unwrap();
    }
    for (path, rows, count) in groups.iter().filter(|g| g.2 > 0) {
        let (symbol, name) = if path.is_empty() { ("chat", "No folder".into()) } else { ("folder_open", esc(&folder_name(path, &folders))) };
        let (many, more) = if *count > SHOWN { (" many", r#"<button type="button" class="agent-more" data-all>Show all</button>"#) } else { ("", "") };
        write!(
            html,
            r#"<section class="agent-group{many}" data-folder="{0}"><details open><summary title="{0}">{1}{2}<span>{name}</span><small>{3}</small></summary>{rows}{more}</details></section>"#,
            esc(path), icon("chevron_right"), icon(symbol), esc(&count.to_string())
        ).unwrap();
    }
    html + r#"<p class="agent-none">Nothing found</p>"#
}

/// So many chats of a folder are in view at first: see `.agent-group` in `ui/css/15-agent.css`.
const SHOWN: usize = 6;

/// What stands in the middle before the first message.
fn start(here: bool) -> String {
    let words = if here {
        r#"Describe it in your own words. Pick any model, or a <a href="/dashboard/combos">combo</a> to bring several into one chat."#
    } else {
        "Describe it in your own words. The work is done on your computer."
    };
    format!(r#"<div class="agent-welcome">{}<h2>What are we working on?</h2><p>{words}</p></div>"#, shell::mark())
}

/// Where the code of the remote control leads. The code stands behind the `#`, so only the script
/// of the page sees it (`ui/js/agent-remote.js`).
pub(super) fn entrance(c: &Context) -> Response {
    let paired = if c.device.is_some() { " data-paired" } else { "" };
    let html = shell::fill(include_str!("../../ui/html/remote.html"), &[("SCENE", &look::Look::load().scene(true, false)), ("PAIRED", paired)]);
    let lang = c.spoken();
    document("Remote control", &locale::in_language(lang, html), c.theme(), lang)
}

#[test]
fn folders_with_one_name_can_be_told_apart() {
    let all = ["/home/me/projects/blog", "/home/me/work/blog", r"C:\code\shop", ""];
    let names: Vec<_> = all.iter().map(|path| folder_name(path, &all)).collect();
    assert_eq!(names, ["projects/blog", "work/blog", "shop", ""]);
    let ages = [0, 59_999, 60_000, 7_200_000, 90_000_000, 700_000_000].map(age);
    assert_eq!(ages, ["now", "now", "1m", "2h", "1d", "1w"]);
}

#[test]
fn a_waiting_chat_says_what_it_waits_for() {
    let item = |state: &str, more: Value| {
        let mut item = json!({"type": "tool", "name": "run_command", "state": state});
        item.as_object_mut().unwrap().extend(more.as_object().unwrap().clone());
        item
    };
    let done = item("done", json!({"args": {"command": "ls"}}));
    assert_eq!(asked(std::slice::from_ref(&done)), None);
    assert_eq!(asked(&[done, item("waiting", json!({"args": {"command": "npm install"}}))]).as_deref(), Some("npm install"));
    // The name of a tool says more than one of its arguments.
    assert_eq!(asked(&[item("waiting", json!({"tool": "add", "server": "sums", "args": {"path": "x"}}))]).as_deref(), Some("add"));
}

async fn page(c: &Context, who: &Who, retry: Option<(&Form, &str)>) -> Result<Response> {
    let current = c.query.get("thread").map(String::as_str).unwrap_or_default();
    let device = who.device.as_ref();
    let chat = match current {
        "" => Value::Null,
        // It gets no page of the dashboard, not even one with an error.
        id if device.is_some() && agent::transcript(who, id).is_none() => return Ok(Redirect::to(PATH).into_response()),
        id => agent::transcript(who, id).ok_or("This chat does not exist any more, or belongs to somebody else.")?,
    };
    let thread = if current.is_empty() { jsval::env::uuid() } else { current.to_owned() };
    let sent = |key: &str| retry.and_then(|(f, _)| f.get(key)).map(String::as_str);
    let look = look::Look::load();
    let (mode_icon, next) = if c.dark { ("light_mode", "light") } else { ("dark_mode", "dark") };
    let theme = if current.is_empty() { String::new() } else { format!("&thread={current}") };
    let config = json!({"thread": thread, "saved": !current.is_empty(), "local": who.local, "browser": who.here() && crate::ON_BROWSER.get().is_some(),
        "remote": if who.here() { Value::Bool(remote::is_on()) } else { Value::Null }, "far": device.is_some(), "folder": chat.at("folder"), "mode": chat.at("mode").non_empty().unwrap_or("ask")});
    let items = chat.at("items").items();
    let title = chat.at("title").non_empty().map_or_else(|| "New chat".to_string(), esc);
    let theme_button = format!(r#"<a class="agent-icon" id="theme-toggle" href="?theme={next}{theme}" aria-label="Switch to {next} mode" title="Switch to {next} mode">{}</a>"#, icon(mode_icon));
    let base = if device.is_some() {
        let name = hostname::get().unwrap_or_default().to_string_lossy().into_owned();
        format!(r#"<span class="agent-far" title="The work is done on this computer">{}<span data-i18n-skip>{}</span></span><div class="agent-own">{theme_button}<button type="button" class="agent-icon" id="agent-leave" aria-label="Disconnect this device" title="Disconnect this device">{}</button></div>"#, icon("computer"), esc(&name), icon("link_off"))
    } else {
        format!(r#"{}<div class="agent-own">{theme_button}<button type="button" class="agent-icon" popovertarget="look" aria-haspopup="dialog" aria-label="Appearance" title="Appearance">{}</button></div>"#, shell::places(PATH), icon("palette"))
    };
    let mut html = format!(
        r##"{scene}<div class="agent-app" data-config="{config}"{far}><a class="agent-scrim" href="#" tabindex="-1" aria-label="Close sidebar"></a>
        <aside class="agent-side" id="agent-side" aria-label="Chat history">
        <div class="agent-brand">{mark}<strong>Chats</strong><a class="agent-new" href="{PATH}">{add}New chat</a></div>
        <input class="agent-search" type="search" aria-label="Search chats" placeholder="Search chats">
        <nav class="agent-recent" aria-label="Recent chats">{chats}</nav>
        <div class="agent-base">{base}</div>
        </aside>
        <main class="agent-main"><header><a class="agent-icon" id="agent-toggle" href="#agent-side" aria-label="Toggle sidebar" title="Toggle sidebar (Ctrl+B)">{menu}</a><a class="agent-icon agent-again" href="{PATH}" aria-label="New chat" title="New chat">{add}</a><div class="agent-title"><h1>{title}</h1></div><div class="agent-tools"></div>"##,
        config = esc(&config.to_string()),
        far = if device.is_some() { " data-far" } else { "" },
        add = icon("add"),
        scene = look.scene(items.is_empty(), true),
        menu = icon("menu"),
        chats = history(who, current),
        mark = shell::mark(),
    );
    if !current.is_empty() && device.is_none() {
        write!(html, r#"<details class="agent-delete"><summary class="agent-icon" aria-label="Delete chat" title="Delete chat">{}</summary>
        <form method="post"><p>Delete this chat?</p><input type="hidden" name="action" value="delete-agent"><input type="hidden" name="id" value="{current}"><button name="confirmed" value="yes">Confirm deletion</button></form></details>"#, icon("delete")).unwrap();
    }
    html += "</header>";
    if items.is_empty() {
        write!(html, r#"<div class="agent-turns">{}</div>"#, start(device.is_none())).unwrap();
    } else {
        html += r#"<div class="agent-turns" role="log" aria-label="Conversation" tabindex="0"><div>"#;
        for item in items {
            let text = item.at("text").text();
            match item.at("type").text() {
                "user" => write!(html, r#"<article class="agent-human"><div>{}</div></article>"#, esc(text)),
                "text" => write!(html, "<article>{}</article>", message_html(text)),
                "error" => write!(html, r#"<p class="agent-alert">{}</p>"#, esc(text)),
                "tool" => write!(html, "<article><small>{}</small></article>", esc(item.at("name").text())),
                _ => Ok(()),
            }
            .unwrap();
        }
        html += "</div></div>";
    }
    if let Some((_, problem)) = retry {
        write!(html, r#"<p class="agent-alert" role="alert">{}</p>"#, lit(problem)).unwrap();
    }
    let turns = items.iter().filter(|i| i.at("type").eq_str("user")).count();
    let model = sent("model").or(chat.at("model").non_empty()).unwrap_or_default();
    write!(html, r#"<form method="post" id="composer" class="agent-compose">
        <input type="hidden" name="action" value="agent-send"><input type="hidden" name="id" value="{thread}"><input type="hidden" name="revision" value="{turns}">
        <div class="agent-input"><textarea name="prompt" aria-label="Message" rows="2" maxlength="200000" required autofocus placeholder="Message your agent…">{}</textarea>
        <div class="agent-options"><div class="agent-model"><input type="text" name="model" list="models" data-model aria-label="Model or combo" value="{}" maxlength="512" required placeholder="Choose model or combo" autocomplete="off"><datalist id="models">"#,
        esc(sent("prompt").unwrap_or_default()), esc(model)).unwrap();
    for model in crate::api::models::build_models_list(&["llm"], true).await.unwrap_or_default() {
        if let Some(name) = model.at("id").non_empty().filter(|name| !crate::chat::leftover::out_of_reach(name)) {
            write!(html, r#"<option value="{}"></option>"#, esc(name)).unwrap();
        }
    }
    html += "</datalist></div>";
    if who.local {
        let chosen = chat.at("mode").non_empty().unwrap_or("ask");
        html += r#"<select name="mode" aria-label="Mode" title="Mode" hidden>"#;
        for (key, label, help) in MODES {
            let selected = if key == chosen { " selected" } else { "" };
            write!(html, r#"<option value="{key}" title="{}"{selected}>{label}</option>"#, lit(help)).unwrap();
        }
        html += "</select>";
    }
    if crate::settings().is_some_and(|s| s.at("requireApiKey").truthy()) {
        // A paired device gets the names here, and never the keys or the route that has them.
        let all = if device.is_some() { json!({"keys": rorchestrator_db::api_keys::get_api_keys().map_err(|e| e.to_string())?}) } else { c.get("/api/keys").await? };
        let keys: Vec<_> = all.at("keys").items().iter().filter(|k| k.at("isActive").truthy()).collect();
        if let [only] = keys[..] {
            // Nothing to choose.
            write!(html, r#"<input type="hidden" name="key_id" value="{}">"#, esc(only.at("id").text())).unwrap();
        } else if keys.is_empty() && device.is_some() {
            html += r#"<span class="agent-key">Create an API key on the computer first</span>"#;
        } else if keys.is_empty() {
            html += r#"<a class="agent-key" href="/dashboard/endpoint">Create an API key first</a>"#;
        } else {
            html += r#"<select name="key_id" aria-label="API key" title="API key" required><option value="">Select API key</option>"#;
            for k in keys {
                let selected = if k.at("id") == chat.at("keyId") { " selected" } else { "" };
                write!(html, r#"<option value="{}"{selected}>{}</option>"#, esc(k.at("id").text()), esc(k.at("name").text())).unwrap();
            }
            html += "</select>";
        }
    }
    write!(html, r#"<button type="submit" class="agent-send" aria-label="Send" title="Send">{}</button></div></div></form></main></div>"#, icon("arrow_upward")).unwrap();
    // For a new chat that starts without loading the page again.
    write!(html, r#"<template id="agent-start">{}</template>"#, start(device.is_none())).unwrap();
    html += &look.pet();
    if device.is_none() {
        html += &shell::look_dialog(&look, c.theme());
    }
    let mut res = document("Agent Chat", &c.localized(html), c.theme(), c.language());
    if device.is_some() {
        remote::renew(&mut res, &c.headers);
    }
    Ok(res)
}

/// The form of a page without scripts: a message, and the whole answer.
pub(super) async fn submit(c: &Context, fields: &Form) -> Result<Response> {
    let f = |key: &str| fields.get(key).map(String::as_str).unwrap_or_default();
    let thread = f("id");
    if c.path != PATH || thread.len() != 36 || !id(thread) {
        return Err("Invalid chat".into());
    }
    let who = who(c, &c.headers)?;
    let current = c.query.get("thread").map(String::as_str).unwrap_or_default();
    if !current.is_empty() && current != thread {
        return Err("Invalid chat".into());
    }
    if f("action") == "delete-agent" {
        if current != thread || f("confirmed") != "yes" {
            return Err("Confirm deletion".into());
        }
        agent::remove(&who, thread);
        return Ok(Redirect::to(PATH).into_response());
    }
    // A page that is sent twice, or that is older than the chat.
    let chat = agent::transcript(&who, thread).unwrap_or_default();
    let turns = chat.at("items").items().iter().filter(|i| i.at("type").eq_str("user")).count();
    if f("revision").parse() != Ok(turns) {
        return Err("This chat changed. Reopen the latest conversation.".into());
    }
    let message = Message {
        id: thread.into(),
        text: f("prompt").into(),
        draft: String::new(),
        images: Vec::new(),
        files: Vec::new(),
        model: f("model").into(),
        key_id: f("key_id").into(),
        // Without scripts nobody can be asked, so there is nothing that needs a yes.
        mode: "plan".into(),
        folder: None,
        instead: None,
        spoken: false,
        once: String::new(),
    };
    match agent::accept(&who, message).await {
        Ok(working) => {
            working.end().await;
            Ok(Redirect::to(&format!("{PATH}?thread={thread}#composer")).into_response())
        }
        Err(problem) => page(c, &who, Some((fields, &problem))).await,
    }
}
