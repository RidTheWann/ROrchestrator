//! `open-sse/executors/gemini-web.js`: gemini.google.com in a browser without a window, with
//! the session of the user.

use super::web::{Chunks, Failed, Media, answer, completion, new_id, refuse_proxy, refuse_tools};
use super::{ExecRequest, ExecResponse};
use crate::browser::{self, Page, normalize};
use crate::http::{ExecError, Response};
use jsval::{Js, Value, json, re, trim};
use std::time::Duration;
use tokio::time::{Instant, sleep};

const URL: &str = "https://gemini.google.com/app";
const COMPOSER: &str = ".ql-editor, [contenteditable='true']";
const MENU: &str = r#"[data-test-id="bard-mode-menu-button"], button[aria-haspopup="menu"][aria-label*="model" i]"#;
const REPLY: &str = r#"(() => {
  const all = [...document.querySelectorAll('model-response, message-content')], last = all[all.length - 1];
  return {
    count: all.length, text: last ? (last.innerText || '').trim() : '',
    busy: !!document.querySelector('[data-test-id="thinking-overlay-content"], button[aria-label*="Stop" i]'),
    images: last ? [...last.querySelectorAll('img')].map((i) => ({ src: i.currentSrc || i.src || '', w: i.naturalWidth || 0, h: i.naturalHeight || 0 }))
      .filter((i) => i.src && !i.src.includes('gstatic') && i.w >= 100) : [],
  };
})()"#;

type Result<T> = std::result::Result<T, Failed>;

pub async fn execute(req: ExecRequest) -> ExecResponse {
    answer(chat(&req).await, req, URL)
}

async fn chat(req: &ExecRequest) -> Result<Response> {
    refuse_tools(&req.body, "Gemini Web")?;
    refuse_proxy(&req.proxy, URL)?;
    let messages = req.body.at("messages").items();
    let prompt = prompt(messages);
    if !messages.iter().any(|m| m.at("role").eq_str("user") && !trim(m.at("content").text()).is_empty()) {
        return Err(Failed(400, "No user message found".into()));
    }
    let page = open(&req.credentials).await?;
    select_model(&page, &req.model).await?;
    let effort = req.body.at("reasoning_effort").text().trim().to_lowercase();
    if !matches!(effort.as_str(), "" | "none" | "minimal") {
        let toggle = r#"[data-test-id="deep-think-toggle"], button[aria-label*="extended thinking" i], button[aria-label*="deep think" i]"#;
        let active = r#"[data-test-id="deep-think-toggle"][aria-pressed="true"], [data-test-id="deep-think-toggle"].is-active"#;
        switch(&page, toggle, active, |text| re!("thinking|deep think", "i").test(text), "Extended Thinking").await?;
    }
    let before = send(&page, &prompt).await?;
    if !req.stream {
        let text = wait(&page, &before, |_| true).await?;
        return Ok(completion(&new_id("gwe"), &req.model, json!({"role": "assistant", "content": text}), (0, 0)));
    }
    let (chunks, response) = Chunks::new(new_id("gwe"), &req.model);
    tokio::spawn(async move {
        let done = wait(&page, &before, |part| {
            chunks.delta(json!({"content": part}));
            chunks.open()
        });
        let failed = done.await.err();
        chunks.end(failed.as_ref().map(|f| f.1.as_str()));
    });
    Ok(response)
}

/// Whether the session opens a chat.
pub async fn check(credentials: &Value) -> Result<()> {
    open(credentials).await.map(drop)
}

/// `buildGeminiPrompt`: the page takes one text, so older turns go in front of it.
fn prompt(messages: &[Value]) -> String {
    let texts: Vec<(&str, &str)> = messages
        .iter()
        .map(|m| (m.at("role").text(), m.at("content").text()))
        .filter(|(_, text)| !trim(text).is_empty())
        .collect();
    let last = texts.iter().rposition(|(role, _)| *role == "user");
    let ask = last.map_or("", |i| texts[i].1);
    let system: Vec<_> = texts.iter().filter(|(role, _)| *role == "system").map(|(_, t)| *t).collect();
    let before: Vec<_> = texts[..last.unwrap_or(0)]
        .iter()
        .filter_map(|(role, text)| match *role {
            "user" => Some(format!("User: {text}")),
            "assistant" => Some(format!("Assistant: {text}")),
            _ => None,
        })
        .collect();
    let system = (!system.is_empty()).then(|| format!("System:\n{}", system.join("\n\n")));
    if before.is_empty() {
        return system.into_iter().chain([ask.to_owned()]).collect::<Vec<_>>().join("\n\n");
    }
    let history = format!("Previous conversation:\n{}", before.join("\n\n"));
    system.into_iter().chain([history, format!("Current user message:\n{ask}")]).collect::<Vec<_>>().join("\n\n")
}

async fn open(credentials: &Value) -> Result<Page> {
    let data = credentials.at("providerSpecificData");
    let raw = [credentials.at("apiKey"), credentials.at("cookie"), data.at("cookie")].into_iter().find_map(|v| v.non_empty());
    let cookie = normalize(raw.unwrap_or_default(), Some("__Secure-1PSID")).map_err(|e| Failed(401, e.message))?;
    if browser::pairs(&cookie).is_empty() {
        return Err(Failed(401, "Missing Gemini cookies".into()));
    }
    let page = browser::page(browser::cookies(&cookie, ".google.com")).await?;
    page.goto(URL, Duration::from_secs(20)).await?;
    let end = Instant::now() + Duration::from_secs(15);
    let ready = format!("!!document.querySelector({})", browser::quote(COMPOSER));
    let mut state = Value::Null;
    while Instant::now() < end {
        if page.eval(&ready).await.is_ok_and(|v| v.truthy()) {
            return Ok(page);
        }
        let read = "({ text: (document.body?.innerText || '').slice(0, 2000), path: location.pathname, host: location.host })";
        state = page.eval(read).await.unwrap_or(state);
        sleep(Duration::from_millis(400)).await;
    }
    let text = state.at("text").text();
    Err(if re!("used all of your requests|quota will reset|quota exceeded|reached your limit", "i").test(text) {
        Failed(429, "Gemini says this account is out of quota. Wait for the reset, or add another account".into())
    } else if re!("something went wrong|try again later|unusual traffic|verify you are human", "i").test(text) {
        Failed(403, "Gemini refused the page. Open Gemini in your own browser with this account and see what it asks for".into())
    } else {
        Failed(401, "Gemini did not open a chat. Sign in again with Login via Browser; the account may also need Gemini Apps Activity".into())
    })
}

/// The page opens with 3.1 Pro. Another model has to be confirmed by the page.
async fn select_model(page: &Page, model: &str) -> Result<()> {
    let active = r#"[data-test-id="bard-mode-menu-button"] .mode-title, [data-test-id="bard-mode-menu-button"]"#;
    match model {
        "" | "gemini-3.1-pro" => Ok(()),
        "gemini-3.7-flash" => switch(page, MENU, active, |t| re!(r"\bflash\b(?!.*\blite\b)", "i").test(t), model).await,
        "gemini-3.1-flash-lite" => switch(page, MENU, active, |t| re!(r"flash.*\blite\b", "i").test(t), model).await,
        _ => Err(unconfirmed(model, "it is not one of the advertised, selectable models")),
    }
}

fn unconfirmed(what: &str, why: &str) -> Failed {
    Failed(400, format!("Gemini Web could not verify that \"{what}\" is active in the page ({why}). The request was not sent, because the answer might come from another model."))
}

async fn switch(page: &Page, toggle: &str, active: &str, matches: impl Fn(&str) -> bool, what: &str) -> Result<()> {
    let find = |selector: &str, rest: &str| format!("(() => {{ const e = document.querySelector({}); return e ? {rest} : null; }})()", browser::quote(selector));
    if find_within(page, &find(toggle, "(e.click(), 'clicked')")).await.is_none() {
        return Err(unconfirmed(what, "the control was not found"));
    }
    match find_within(page, &find(active, "(e.textContent || ' ')")).await {
        None => Err(unconfirmed(what, "the active mode is not shown")),
        Some(text) if !matches(&text) => Err(unconfirmed(what, "the page shows another mode")),
        Some(_) => Ok(()),
    }
}

async fn find_within(page: &Page, script: &str) -> Option<String> {
    for _ in 0..20 {
        if let Some(text) = page.eval(script).await.ok().and_then(|v| v.as_str().map(str::to_owned)) {
            return Some(text);
        }
        sleep(Duration::from_millis(250)).await;
    }
    None
}

/// Types the text and sends it. Returns the page as it was before.
async fn send(page: &Page, text: &str) -> Result<Value> {
    page.eval(&format!("document.querySelector({}).focus()", browser::quote(COMPOSER))).await?;
    page.insert(text).await?;
    sleep(Duration::from_millis(300)).await;
    let before = page.eval(REPLY).await.unwrap_or_default();
    page.press_enter().await?;
    Ok(before)
}

/// `waitForGeminiReply`: the answer grows in the page. `part` returns false when nobody listens.
async fn wait(page: &Page, before: &Value, part: impl Fn(&str) -> bool) -> Result<String> {
    let started = Instant::now();
    let (mut sent, mut last, mut stable) = (String::new(), String::new(), 0);
    loop {
        sleep(Duration::from_millis(400)).await;
        if last.is_empty() && started.elapsed() > Duration::from_secs(30) {
            return Err(Failed(504, "no first token from Gemini".into()));
        }
        if started.elapsed() > Duration::from_secs(120) {
            return Err(Failed(504, "Gemini reply timed out".into()));
        }
        let state = page.eval(REPLY).await.unwrap_or_default();
        let text = state.at("text").text();
        let new = state.at("count").as_u64() > before.at("count").as_u64() || !before.at("text").eq_str(text);
        if !new || text.is_empty() {
            continue;
        }
        stable = if text == last { stable + 1 } else { 0 };
        last = text.to_owned();
        let busy = state.at("busy").truthy();
        // Notes like "Searching the web" are replaced by the answer, so they are not passed on.
        if !busy && text != sent {
            if !part(text.strip_prefix(sent.as_str()).unwrap_or(text)) {
                return Err(Failed(499, "Request aborted".into()));
            }
            sent = text.to_owned();
        }
        if stable >= 20 || (!busy && stable >= 5) {
            return Ok(if sent.is_empty() { last } else { sent });
        }
    }
}

/// `generateMedia`: pictures for `/v1/images/generations`.
pub async fn images(credentials: &Value, prompt: &str, size: &str, count: u64) -> Result<Vec<Media>> {
    let mut out = Vec::new();
    for _ in 0..count.max(1) {
        let page = open(credentials).await?;
        let hint = if size.is_empty() { String::new() } else { format!(" (aspect ratio {size})") };
        send(&page, &format!("Generate an image{hint}: {prompt}")).await?;
        out.push(wait_for_image(&page).await?);
    }
    Ok(out)
}

async fn wait_for_image(page: &Page) -> Result<Media> {
    let started = Instant::now();
    let mut active = false;
    loop {
        sleep(Duration::from_secs(1)).await;
        let state = page.eval(REPLY).await.unwrap_or_default();
        active |= state.at("count").truthy() || state.at("busy").truthy();
        if !active && started.elapsed() > Duration::from_secs(30) {
            return Err(Failed(504, "no first sign of activity from Gemini".into()));
        }
        if started.elapsed() > Duration::from_secs(120) {
            return Err(Failed(504, "Gemini image generation timed out".into()));
        }
        if let Some(image) = state.at("images").items().last().filter(|_| !state.at("busy").truthy()) {
            return download(page, image).await;
        }
    }
}

/// Reads a picture inside the page, where a `blob:` address works.
pub(super) async fn download(page: &Page, media: &Value) -> Result<Media> {
    let script = format!(
        r#"(async (url) => {{
  const read = async () => {{ const b = await (await fetch(url)).blob(), r = new FileReader(); await new Promise((ok, no) => {{ r.onload = ok; r.onerror = no; r.readAsDataURL(b); }}); return r.result; }};
  try {{ return await read(); }} catch (e) {{
    const img = await new Promise((ok, no) => {{ const el = new Image(); el.onload = () => ok(el); el.onerror = () => no(new Error("img load failed")); el.src = url; }});
    const c = document.createElement("canvas"); c.width = img.naturalWidth; c.height = img.naturalHeight; c.getContext("2d").drawImage(img, 0, 0); return c.toDataURL("image/png");
  }}
}})({})"#,
        browser::quote(media.at("src").text())
    );
    let failed = |why: &str| Failed(502, format!("failed to download the generated file: {why}"));
    let url = page.eval(&script).await.map_err(|e: ExecError| failed(&e.message))?;
    let (kind, data) = url.text().strip_prefix("data:").and_then(|u| u.split_once(";base64,")).ok_or_else(|| failed("no data"))?;
    let number = |key: &str| media.at(key).as_f64().unwrap_or(0.0) as u64;
    Ok(Media { data: data.into(), mime: kind.into(), size: (number("w"), number("h")) })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn prompts_like_the_original() {
        let turn = |role: &str, text: &str| json!({"role": role, "content": text});
        assert_eq!(prompt(&[turn("user", "Hi")]), "Hi");
        assert_eq!(prompt(&[turn("system", "S"), turn("user", "Hi")]), "System:\nS\n\nHi");
        assert_eq!(
            prompt(&[turn("system", "S"), turn("user", "a"), turn("assistant", "b"), turn("user", "c")]),
            "System:\nS\n\nPrevious conversation:\nUser: a\n\nAssistant: b\n\nCurrent user message:\nc"
        );
    }
}
