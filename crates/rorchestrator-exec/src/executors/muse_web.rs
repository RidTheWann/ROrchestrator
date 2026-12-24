//! `open-sse/executors/muse-web.js` and `muse-web/*`: the agent on muse.ai in a browser
//! without a window, with the session of the user.

use super::web::{Chunks, Failed, Media, answer, completion, new_id, refuse_proxy, refuse_tools};
use super::{ExecRequest, ExecResponse, gemini_web};
use crate::browser::{self, Page, normalize, pairs, quote};
use crate::http::{Request, Response, fetch};
use base64::{Engine, engine::general_purpose::STANDARD};
use jsval::{Js, Value, env, json, stringify, trim};
use rorchestrator_translator::concerns::image::{FETCH_TIMEOUT, fetch_image_as_base64, parse_data_uri};
use std::time::Duration;
use tokio::time::{Instant, sleep};

const SITE: &str = "https://muse.ai";
const THREAD: &str = "https://muse.ai/thread/new";
const MUSE_USER_AGENT: &str =
    "Mozilla/5.0 (X11; Linux x86_64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/140.0.0.0 Safari/537.36";

type Result<T> = std::result::Result<T, Failed>;

const READY: &str = r#"(() => {
  const body = document.body ? document.body.innerText : '', shell = document.querySelector('[data-hatch-shell-hydration-state]');
  return { ready: document.readyState === 'complete' && !!document.querySelector('textarea')
    && (!shell || shell.getAttribute('data-hatch-shell-hydration-state') === 'hydrated') && !body.includes('Connecting...'), head: body.slice(0, 800) };
})()"#;
const STATE: &str = r#"(() => {
  for (const e of document.querySelectorAll('*')) {
    const s = getComputedStyle(e);
    if ((s.overflowY === 'auto' || s.overflowY === 'scroll') && e.scrollHeight > e.clientHeight + 50) e.scrollTop = e.scrollHeight;
  }
  const bubbles = [...document.querySelectorAll('div[class*="hatch-agent-bubble-bg"]')], last = bubbles[bubbles.length - 1];
  return {
    count: bubbles.length, text: last ? (last.innerText || '').trim() : '',
    busy: !!document.querySelector('button[aria-label*="Stop" i]'),
    approval: !!document.querySelector('[data-testid="hatch-inline-approval-card"]'),
    files: [...document.querySelectorAll('[data-testid^="hatch-chat-attachment-presentation-"]')].map((a) => {
      const v = a.querySelector('video'), m = v || a.querySelector('img');
      return { id: a.getAttribute('data-testid') || '', kind: v ? 'video' : m ? 'image' : 'unknown', src: m ? m.currentSrc || m.src || '' : '',
        w: m ? m.videoWidth || m.naturalWidth || 0 : 0, h: m ? m.videoHeight || m.naturalHeight || 0 : 0 };
    }),
    tail: document.body ? document.body.innerText.slice(-600) : '',
  };
})()"#;
/// The agent asks before it publishes something. Nobody can answer here, so it is told no.
const DENY: &str = r#"(() => {
  for (const card of document.querySelectorAll('[data-testid="hatch-inline-approval-card"]')) {
    const no = [...card.querySelectorAll('button,[role=button]')].find((b) => /^(deny|decline|reject|don.t allow)$/i.test((b.innerText || '').trim()));
    if (no && !no.disabled) no.click();
  }
})()"#;
const SEND: &str = r#"(() => {
  const b = [...document.querySelectorAll('button,[role=button]')].filter((b) => b.offsetParent !== null)
    .find((b) => /send|发送/i.test((b.getAttribute('aria-label') || '') + ' ' + (b.getAttribute('data-testid') || '')));
  if (!b || b.disabled) return false;
  b.click(); return true;
})()"#;
const LINKS: &str = r#"(() => {
  const all = [...document.querySelectorAll('div[class*="hatch-agent-bubble-bg"]')], b = all[all.length - 1];
  if (!b) return [];
  return [...b.querySelectorAll('video, source, img')].map((m) => m.currentSrc || m.src || '')
    .concat([...b.querySelectorAll('a[href]')].map((a) => a.href), (b.innerText || '').match(/https?:\/\/[^\s)<>"']+/g) || []).filter(Boolean);
})()"#;

pub async fn execute(req: ExecRequest) -> ExecResponse {
    answer(chat(&req).await, req, SITE)
}

async fn chat(req: &ExecRequest) -> Result<Response> {
    refuse_tools(&req.body, "Muse Web")?;
    refuse_proxy(&req.proxy, SITE)?;
    let (prompt, images) = flatten(req.body.at("messages").items());
    if prompt.is_empty() {
        return Err(Failed(400, "No user message found".into()));
    }
    let page = open(&req.credentials).await?;
    let before = state(&page).await?;
    attach(&page, &images).await?;
    send(&page, &prompt).await?;
    if !req.stream {
        let text = wait(&page, &before, |_| true).await?;
        return Ok(completion(&new_id("muw"), &req.model, json!({"role": "assistant", "content": text}), (0, 0)));
    }
    let (chunks, response) = Chunks::new(new_id("muw"), &req.model);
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

/// `flattenMessages`: one text for the page, and the pictures.
fn flatten(messages: &[Value]) -> (String, Vec<String>) {
    let (mut turns, mut images) = (Vec::new(), Vec::new());
    for message in messages {
        let text = match message.at("content") {
            Value::String(text) => text.clone(),
            content => {
                let mut texts = Vec::new();
                for part in content.items() {
                    match part.at("type").text() {
                        "text" | "input_text" | "output_text" => texts.extend(part.at("text").non_empty()),
                        "image_url" | "input_image" => {
                            let own = part.at("image_url");
                            images.extend(own.at("url").non_empty().or(own.non_empty()).map(str::to_owned));
                        }
                        _ => {}
                    }
                }
                texts.join("\n")
            }
        };
        if !trim(&text).is_empty() {
            turns.push((message.at("role").non_empty().unwrap_or("user"), trim(&text).to_owned()));
        }
    }
    if let [("user", text)] = turns.as_slice() {
        return (text.clone(), images);
    }
    if turns.is_empty() {
        return (String::new(), images);
    }
    let label = |role: &str| match role {
        "system" | "developer" => "System".to_owned(),
        "user" => "User".to_owned(),
        "assistant" => "Assistant".to_owned(),
        "tool" => "Tool".to_owned(),
        other => other.to_owned(),
    };
    let mut blocks: Vec<_> = turns.iter().map(|(role, text)| format!("[{}]\n{text}", label(role))).collect();
    blocks.push("[Instruction]\nContinue the conversation above and reply as the Assistant to the last User message. Output only the reply.".into());
    (blocks.join("\n\n"), images)
}

/// `renewSession`: muse.ai changes some cookies with every visit. Returns the new header.
pub async fn renew(credentials: &Value) -> Result<String> {
    let data = credentials.at("providerSpecificData");
    let raw = [credentials.at("apiKey"), credentials.at("cookie"), data.at("cookie")].into_iter().find_map(|v| v.non_empty());
    let cookie = normalize(raw.unwrap_or_default(), None).map_err(|e| Failed(401, e.message))?;
    let mut jar = pairs(&cookie);
    if !jar.iter().any(|(name, _)| name == "hatch_sess") {
        return Err(Failed(401, "Missing muse.ai cookie hatch_sess".into()));
    }
    let header = |jar: &[(String, String)]| jar.iter().map(|(n, v)| format!("{n}={v}")).collect::<Vec<_>>().join("; ");
    let headers = |jar: &[(String, String)]| json!({"User-Agent": MUSE_USER_AGENT, "Origin": SITE, "Referer": THREAD, "Accept": "application/json", "Cookie": header(jar)});
    let asked = fetch(Request::get(browser::address("https://muse.ai/api/session"), headers(&jar)), &Value::Null).await?;
    match asked.status {
        401 | 403 => return Err(Failed(401, format!("muse.ai session rejected (HTTP {}); sign in again", asked.status))),
        400.. => return Err(Failed(502, format!("muse.ai session endpoint returned HTTP {}", asked.status))),
        _ => {}
    }
    for line in asked.headers.get_all(http::header::SET_COOKIE).iter().filter_map(|v| v.to_str().ok()) {
        let first = line.split(';').next().and_then(|p| p.split_once('='));
        if let Some((name, value)) = first.map(|(n, v)| (n.trim(), v.trim())).filter(|(n, v)| !n.is_empty() && !v.is_empty()) {
            jar.retain(|(own, _)| own != name);
            jar.push((name.into(), value.into()));
        }
    }
    let info = asked.json().await.unwrap_or_default();
    if let Some(vm) = info.at("vm_id").non_empty().filter(|_| !info.at("vm_state").eq_str("DISABLED")) {
        let mut wake = headers(&jar);
        wake["Content-Type"] = "application/json".into();
        let body = stringify(&json!({"vm_id": vm, "retry_count": 0, "connect_attempt_id": env::uuid()}));
        // Only makes the first answer faster.
        let _ = fetch(Request::post(browser::address("https://muse.ai/api/hatch/vm/wake"), wake, body), &Value::Null).await;
    }
    Ok(header(&jar))
}

async fn open(credentials: &Value) -> Result<Page> {
    let cookie = renew(credentials).await?;
    let page = browser::page(browser::cookies(&cookie, ".muse.ai")).await?;
    page.goto(THREAD, Duration::from_secs(45)).await?;
    let end = Instant::now() + Duration::from_secs(45);
    let mut head = String::new();
    while Instant::now() < end {
        sleep(Duration::from_millis(250)).await;
        if let Ok(now) = page.eval(READY).await {
            if now.at("ready").truthy() {
                return Ok(page);
            }
            head = now.at("head").text().to_lowercase();
        }
    }
    if ["log in", "sign in", "create an account", "use another account"].iter().any(|h| head.contains(h)) {
        return Err(Failed(401, "muse.ai asks for a sign-in; the cookies are no longer valid".into()));
    }
    Err(Failed(504, "muse.ai page did not become ready".into()))
}

async fn state(page: &Page) -> Result<Value> {
    let now = page.eval(STATE).await?;
    // The page around it also shows the question and older threads: only a finished answer counts.
    let text = now.at("text").text().to_lowercase();
    let tail = now.at("tail").text().to_lowercase();
    let limits = ["out of credits", "usage limit", "limit reached", "token limit"];
    if !now.at("busy").truthy() && limits.iter().any(|hint| tail.contains(hint) && text.contains(hint)) {
        return Err(Failed(429, "muse.ai reports the account is out of quota".into()));
    }
    Ok(now)
}

async fn attach(page: &Page, images: &[String]) -> Result<()> {
    let mut attached = 0;
    for (n, reference) in images.iter().take(8).enumerate() {
        let (data, mime) = if let Some((mime, data)) = parse_data_uri(reference) {
            (data.to_string(), mime.to_string())
        } else if let Some(image) = fetch_image_as_base64(reference, FETCH_TIMEOUT).await {
            match parse_data_uri(&image.url) {
                Some((mime, data)) if mime.starts_with("image/") => (data.to_string(), mime.to_string()),
                _ => continue,
            }
        } else {
            continue;
        };
        let ending = mime.split('/').nth(1).unwrap_or("png").replace("jpeg", "jpg");
        let script = format!(
            r#"(() => {{
  const input = document.querySelector('input[type="file"]');
  if (!input) return false;
  const files = new DataTransfer();
  files.items.add(new File([Uint8Array.from(atob({}), (c) => c.charCodeAt(0))], {}, {{ type: {} }}));
  input.files = files.files;
  input.dispatchEvent(new Event('change', {{ bubbles: true }}));
  return true;
}})()"#,
            quote(&data), quote(&format!("input_{n}.{ending}")), quote(&mime)
        );
        if !page.eval(&script).await?.truthy() {
            return Err(Failed(502, "failed to attach image".into()));
        }
        attached += 1;
    }
    if attached == 0 && !images.is_empty() {
        return Err(Failed(502, "could not download any input image; check the URLs".into()));
    }
    if attached > 0 {
        sleep(Duration::from_secs(1)).await;
    }
    Ok(())
}

async fn send(page: &Page, text: &str) -> Result<()> {
    // Through the setter of the element itself, or the page does not notice.
    let fill = format!(
        r#"(() => {{
  const box = document.querySelector('textarea');
  if (!box) return false;
  box.focus();
  Object.getOwnPropertyDescriptor(HTMLTextAreaElement.prototype, 'value').set.call(box, {});
  box.dispatchEvent(new Event('input', {{ bubbles: true }}));
  return true;
}})()"#,
        quote(text)
    );
    if !page.eval(&fill).await?.truthy() {
        return Err(Failed(502, "cannot fill the muse.ai chat input".into()));
    }
    for _ in 0..50 {
        if page.eval(SEND).await?.truthy() {
            return Ok(());
        }
        sleep(Duration::from_millis(100)).await;
    }
    page.press_enter().await?;
    sleep(Duration::from_millis(500)).await;
    if page.eval("(document.querySelector('textarea') || { value: '' }).value").await?.truthy() {
        return Err(Failed(502, "send button not found and Enter did not submit".into()));
    }
    Ok(())
}

/// `pollChat`
async fn wait(page: &Page, before: &Value, part: impl Fn(&str) -> bool) -> Result<String> {
    let started = Instant::now();
    let (mut sent, mut stable) = (String::new(), 0);
    loop {
        let elapsed = started.elapsed();
        if elapsed > Duration::from_secs(300) || (sent.is_empty() && elapsed > Duration::from_secs(45)) {
            return Err(Failed(504, if sent.is_empty() { "no first token from the assistant" } else { "assistant reply timed out" }.into()));
        }
        sleep(Duration::from_millis(300)).await;
        let now = state(page).await?;
        if now.at("approval").truthy() {
            page.eval(DENY).await?;
            continue;
        }
        let text = now.at("text").text();
        let new = now.at("count").as_u64() > before.at("count").as_u64() || !before.at("text").eq_str(text);
        if !new || text.is_empty() {
            let tail = now.at("tail").text();
            if elapsed > Duration::from_secs(15) && ["Still sending", "Connecting..."].iter().any(|h| tail.contains(h)) {
                return Err(Failed(504, "the muse.ai workspace is stuck connecting".into()));
            }
            continue;
        }
        if text != sent {
            if !part(text.strip_prefix(sent.as_str()).unwrap_or(text)) {
                return Err(Failed(499, "Request aborted".into()));
            }
            (sent, stable) = (text.to_owned(), 0);
        } else {
            stable += 1;
            if stable >= 12 || (stable >= 4 && !now.at("busy").truthy()) {
                return Ok(sent);
            }
        }
    }
}

pub struct Order<'a> {
    pub prompt: &'a str,
    pub video: bool,
    pub size: &'a str,
    pub seconds: &'a str,
    pub images: Vec<String>,
}

/// `generateMedia`: a picture or a video in a new thread.
pub async fn media(credentials: &Value, order: &Order<'_>) -> Result<Media> {
    let page = open(credentials).await?;
    let before = state(&page).await?;
    attach(&page, &order.images).await?;
    let mut hints = Vec::new();
    if !order.size.is_empty() {
        hints.push(format!("aspect ratio {}", order.size));
    }
    if !order.seconds.is_empty() {
        hints.push(format!("{} seconds long", order.seconds));
    }
    let verb = match (order.video, order.images.is_empty()) {
        (false, _) => "Generate an image",
        (true, false) => "Animate the attached image into a video",
        (true, true) => "Generate a video",
    };
    let hints = if hints.is_empty() { String::new() } else { format!(" ({})", hints.join(", ")) };
    send(&page, &format!("{verb}{hints}: {}", order.prompt)).await?;
    let file = wait_for_media(&page, &before, order.video).await?;
    gemini_web::download(&page, &file).await
}

async fn wait_for_media(page: &Page, before: &Value, video: bool) -> Result<Value> {
    let kind = if video { "video" } else { "image" };
    let (limit, grace) = if video { (600, 90) } else { (240, 8) };
    let (limit, grace) = (Duration::from_secs(limit), Duration::from_secs(grace));
    let own = before.at("files").items().len();
    let mut count = before.at("count").as_u64().unwrap_or(0);
    let started = Instant::now();
    let (mut text_since, mut denied, mut asked, mut busy) = (None, false, false, false);
    // While muse.ai is visibly at work, it gets more time.
    while started.elapsed() < limit || (busy && started.elapsed() < limit.mul_f64(2.5)) {
        sleep(Duration::from_millis(600)).await;
        let now = state(page).await?;
        if now.at("approval").truthy() {
            page.eval(DENY).await?;
            (denied, text_since) = (true, None);
            continue;
        }
        let files = now.at("files").items().get(own..).unwrap_or_default();
        if let Some(done) = files.iter().rfind(|f| f.at("src").truthy() && f.at("kind").eq_str(kind)) {
            return Ok(done.clone());
        }
        let loading = files.iter().any(|f| f.at("id").text().contains(kind));
        busy = now.at("busy").truthy() || loading;
        let text = now.at("text").text();
        if busy || text.is_empty() || now.at("count").as_u64().unwrap_or(0) <= count {
            text_since = None;
            continue;
        }
        // The file may come a little after the sentence that announces it.
        if text_since.get_or_insert_with(Instant::now).elapsed() < grace {
            continue;
        }
        if !asked {
            let how = if denied { " instead of uploading it." } else { ", as a single attachment." };
            send(page, &format!("Please attach the final {kind} file here in the chat{how}")).await?;
            (asked, text_since, count) = (true, None, now.at("count").as_u64().unwrap_or(0));
            continue;
        }
        let links = page.eval(LINKS).await.unwrap_or_default();
        if let Some(url) = links.items().iter().map(Value::text).find(|u| is_media(u, video)) {
            return Ok(json!({"src": url}));
        }
        return Err(Failed(502, format!("muse.ai replied with text only: {}", jsval::slice16(text, 0, Some(200)))));
    }
    Err(Failed(504, format!("{kind} generation timed out")))
}

fn is_media(url: &str, video: bool) -> bool {
    let endings: &[&str] = if video { &[".mp4", ".webm", ".mov", ".m4v"] } else { &[".png", ".jpg", ".jpeg", ".webp", ".gif", ".avif"] };
    let low = url.to_lowercase();
    let path = low.split(['?', '#']).next().unwrap_or_default();
    url.starts_with("blob:") || endings.iter().any(|e| path.ends_with(e))
}

/// For answers as `data:` addresses.
pub fn bytes(media: &Media) -> Vec<u8> {
    STANDARD.decode(&media.data).unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn one_text_for_the_page() {
        let one = json!([{"role": "user", "content": [{"type": "text", "text": " Hi "}, {"type": "image_url", "image_url": {"url": "https://x/a.png"}}]}]);
        assert_eq!(flatten(one.items()), ("Hi".into(), vec!["https://x/a.png".into()]));
        let two = json!([{"role": "system", "content": "S"}, {"role": "user", "content": "Q"}]);
        assert!(flatten(two.items()).0.starts_with("[System]\nS\n\n[User]\nQ\n\n[Instruction]\n"));
        assert!(is_media("https://x/a.MP4?x=1", true) && !is_media("https://x/page", true));
    }
}
