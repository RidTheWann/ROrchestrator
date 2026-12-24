//! Agent Chat. The page works without scripts as a plain chat; `ui/js/agent*.js` makes it
//! the coding agent of `crate::agent`. The browser and the desktop program show the same page.
use super::*;
use crate::agent::{self, COOKIE, Message, Who};
use std::fmt::Write;

const PATH: &str = "/dashboard/agent";
const YEAR: i64 = 31_536_000;
/// Value, name and explanation. What they allow is decided in `agent::tools`.
const MODES: [(&str, &str, &str); 4] = [
    ("ask", "Ask first", "Reads by itself. Asks before every change and command."),
    ("edits", "Accept edits", "Changes files by itself. Asks before commands."),
    ("plan", "Plan", "Only reads, and presents a plan."),
    ("auto", "Full access", "Asks only before steps that are hard to undo."),
];

fn who(c: &Context, headers: &HeaderMap) -> Result<Who> {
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

/// The chats, under headings by age.
fn history(who: &Who, current: &str) -> String {
    let (mut html, mut last) = (String::new(), "");
    let day = 86_400_000;
    let today = jsval::env::now_ms();
    for chat in agent::list(who) {
        let age = today - chat.at("updated").as_i64().unwrap_or(0);
        let group = if age < day { "Today" } else if age < 7 * day { "Last 7 days" } else { "Older" };
        if group != last {
            write!(html, "<h2>{group}</h2>").unwrap();
            last = group;
        }
        let id = chat.at("id").text();
        let folder = chat.at("folder").text().rsplit(['/', '\\']).next().unwrap_or_default();
        let marker = if id == current { r#" aria-current="page""# } else { "" };
        let busy = if chat.at("busy").truthy() { r#"<i class="busy" title="Working"></i>"# } else { "" };
        let title = chat.at("title").non_empty().unwrap_or("Untitled");
        // The button needs scripts; without them the open chat has one in its header.
        write!(html, r#"<div class="agent-row"><a href="{PATH}?thread={0}" title="{1}"{marker}><span>{1}</span><small>{2}</small>{busy}</a><button type="button" class="agent-icon" data-remove="{0}" aria-label="Delete chat" title="Delete chat">{3}</button></div>"#, esc(id), esc(title), esc(folder), icon("delete")).unwrap();
    }
    if html.is_empty() { "<p>Your conversations will appear here.</p>".into() } else { html }
}

async fn page(c: &Context, who: &Who, retry: Option<(&Form, &str)>) -> Result<Response> {
    let current = c.query.get("thread").map(String::as_str).unwrap_or_default();
    let chat = match current {
        "" => Value::Null,
        id => agent::transcript(who, id).ok_or("This chat does not exist any more, or belongs to somebody else.")?,
    };
    let thread = if current.is_empty() { jsval::env::uuid() } else { current.to_owned() };
    let sent = |key: &str| retry.and_then(|(f, _)| f.get(key)).map(String::as_str);
    let look = look::Look::load();
    let (mode_icon, next) = if c.dark { ("light_mode", "light") } else { ("dark_mode", "dark") };
    let theme = if current.is_empty() { String::new() } else { format!("&thread={current}") };
    let config = json!({"thread": thread, "saved": !current.is_empty(), "local": who.local, "folder": chat.at("folder"), "mode": chat.at("mode").non_empty().unwrap_or("ask")});
    let items = chat.at("items").items();
    let title = chat.at("title").non_empty().map_or_else(|| "New chat".to_string(), esc);
    let mut html = format!(
        r##"{scene}<div class="agent-app" data-config="{config}"><a class="agent-scrim" href="#" tabindex="-1" aria-label="Close sidebar"></a>
        <aside class="agent-side" id="agent-side" aria-label="Chat history">
        <div class="agent-brand"><strong>Chats</strong>
        <a class="agent-icon" id="theme-toggle" href="?theme={next}{theme}" aria-label="Switch to {next} mode" title="Switch to {next} mode">{theme_icon}</a><button type="button" class="agent-icon" popovertarget="look" aria-haspopup="dialog" aria-label="Appearance" title="Appearance">{palette}</button></div>
        <a class="agent-new" href="{PATH}">{add}New chat</a>
        <input class="agent-search" type="search" aria-label="Search chats" placeholder="Search chats" data-filter=".agent-row">
        <nav class="agent-recent" aria-label="Recent chats">{chats}</nav>
        </aside>
        <main class="agent-main"><header><a class="agent-icon" id="agent-toggle" href="#agent-side" aria-label="Toggle sidebar" title="Toggle sidebar (Ctrl+B)">{menu}</a><h1>{title}</h1><div class="agent-tools"></div>"##,
        config = esc(&config.to_string()),
        theme_icon = icon(mode_icon),
        add = icon("add"),
        palette = icon("palette"),
        scene = look.scene(items.is_empty(), true),
        menu = icon("menu"),
        chats = history(who, current),
    );
    if !current.is_empty() {
        write!(html, r#"<details class="agent-delete"><summary class="agent-icon" aria-label="Delete chat" title="Delete chat">{}</summary>
        <form method="post"><p>Delete this chat?</p><input type="hidden" name="action" value="delete-agent"><input type="hidden" name="id" value="{current}"><button name="confirmed" value="yes">Confirm deletion</button></form></details>"#, icon("delete")).unwrap();
    }
    html += "</header>";
    if items.is_empty() {
        html += r#"<div class="agent-turns"><div class="agent-welcome"><img src="/ui/logo.svg" width="44" height="44" alt="">
            <h2>What are we working on?</h2><p>Describe it in your own words. Pick any model, or a <a href="/dashboard/combos">combo</a> to bring several into one chat.</p></div></div>"#;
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
        let all = c.get("/api/keys").await?;
        let keys: Vec<_> = all.at("keys").items().iter().filter(|k| k.at("isActive").truthy()).collect();
        if let [only] = keys[..] {
            // Nothing to choose.
            write!(html, r#"<input type="hidden" name="key_id" value="{}">"#, esc(only.at("id").text())).unwrap();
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
    html += &shell::dock(PATH, &look);
    html += &shell::look_dialog(&look, c.theme());
    Ok(document("Agent Chat", &c.localized(html), c.theme(), c.language()))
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
    };
    match agent::accept(&who, message).await {
        Ok(working) => {
            working.end().await;
            Ok(Redirect::to(&format!("{PATH}?thread={thread}#composer")).into_response())
        }
        Err(problem) => page(c, &who, Some((fields, &problem))).await,
    }
}
