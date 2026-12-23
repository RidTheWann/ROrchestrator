//! The providers behind web pages, with the browser of this computer and pages made here.
//! Without a browser there is nothing to test.

use jsval::{Js, Value, json};
use rorchestrator_exec::executors::{gemini_web, muse_web};
use rorchestrator_exec::{ExecRequest, browser, execute, web_login};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::io::{AsyncReadExt, AsyncWriteExt};

const GEMINI: &str = r#"<!doctype html><body><button data-test-id="bard-mode-menu-button" aria-haspopup="menu" aria-label="model menu"><span class="mode-title">Pro</span></button>
<div class="ql-editor" contenteditable="true"></div><script>
document.querySelector("button").onclick = () => (document.querySelector(".mode-title").textContent = "3.7 Flash");
const box = document.querySelector(".ql-editor"), say = (tag, html) => { const e = document.createElement(tag); e.innerHTML = html; document.body.append(e); return e; };
box.addEventListener("keydown", (e) => { if (e.key !== "Enter") return; e.preventDefault(); const text = box.innerText; box.innerText = "";
  const busy = say("div", ""); busy.dataset.testId = "thinking-overlay-content"; const reply = say("model-response", "Searching the web");
  setTimeout(() => { busy.remove(); reply.textContent = "You said "; }, 900);
  setTimeout(() => { if (text.startsWith("Generate an image")) { const c = document.createElement("canvas"); c.width = 120; c.height = 100; c.toBlob((b) => { const i = new Image(); i.src = URL.createObjectURL(b); reply.append(i); }); }
    else reply.textContent = "You said " + text.replace(/\n+/g, "|") + " in " + document.querySelector(".mode-title").textContent; }, 1500); });
</script></body>"#;
const MUSE: &str = r#"<!doctype html><body><textarea></textarea><button aria-label="Send" disabled>go</button><input type="file"><script>
const box = document.querySelector("textarea"), go = document.querySelector("button"), file = document.querySelector("input");
box.addEventListener("input", () => (go.disabled = !box.value));
go.onclick = () => { const text = box.value; box.value = ""; go.disabled = true;
  const card = document.createElement("div"); card.dataset.testid = "hatch-inline-approval-card"; card.innerHTML = "<button>Allow</button><button>Deny</button>"; document.body.append(card);
  card.children[0].onclick = () => { card.remove(); window.published = true; };
  card.children[1].onclick = () => { card.remove(); const b = document.createElement("div"); b.className = "x-hatch-agent-bubble-bg"; document.body.append(b);
    b.textContent = window.published ? "published!" : "Reply to " + text + " with " + file.files.length + " files";
    if (text.startsWith("Generate an image")) { const a = document.createElement("div"); a.dataset.testid = "hatch-chat-attachment-presentation-image-1"; const c = document.createElement("canvas"); c.width = 64; c.height = 32; const i = new Image(); i.src = c.toDataURL(); a.append(i); document.body.append(a); } }; };
</script></body>"#;

type Seen = Arc<Mutex<Vec<String>>>;

async fn site(seen: Seen) -> String {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = format!("http://{}", listener.local_addr().unwrap());
    tokio::spawn(async move {
        while let Ok((mut tcp, _)) = listener.accept().await {
            let seen = seen.clone();
            tokio::spawn(async move {
                let mut head = vec![0; 65536];
                let mut n = 0;
                while !head[..n].windows(4).any(|w| w == b"\r\n\r\n") {
                    match tcp.read(&mut head[n..]).await {
                        Ok(0) | Err(_) => return,
                        Ok(more) => n += more,
                    }
                }
                let text = String::from_utf8_lossy(&head[..n]).into_owned();
                let path = text.split(' ').nth(1).unwrap_or_default().to_owned();
                seen.lock().unwrap().push(text);
                let (kind, extra, body) = match path.as_str() {
                    "/app" => ("text/html", "", GEMINI.to_owned()),
                    "/thread/new" => ("text/html", "", MUSE.to_owned()),
                    "/api/session" => ("application/json", "Set-Cookie: hatch_gw=new; Path=/; Secure\r\n", r#"{"status":"assigned","vm_id":"v","vm_state":"ON"}"#.into()),
                    "/rest/sse/perplexity_ask" => ("text/event-stream", "", "data: {\"blocks\":[],\"text\":\"From the web\",\"final\":true}\n\n".into()),
                    // The page after a sign-in.
                    "/" => ("text/html", "Set-Cookie: hatch_sess=signed-in; Path=/\r\n", "<p>Welcome".into()),
                    _ => ("text/plain", "", String::new()),
                };
                let answer = format!("HTTP/1.1 200 OK\r\nContent-Type: {kind}\r\n{extra}Connection: close\r\nContent-Length: {}\r\n\r\n{body}", body.len());
                let _ = tcp.write_all(answer.as_bytes()).await;
            });
        }
    });
    address
}

fn request(provider: &str, model: &str, key: &str, body: Value, stream: bool) -> ExecRequest {
    ExecRequest { provider: provider.into(), model: model.into(), body, stream, credentials: json!({"apiKey": key}), ..Default::default() }
}

async fn ask(req: ExecRequest) -> (u16, String) {
    let answer = execute(req).await.unwrap().response;
    (answer.status, answer.text().await.unwrap())
}

#[tokio::test(flavor = "multi_thread")]
async fn chats_pictures_and_signing_in() {
    // The browser has to end after a failure as well.
    let run = tokio::spawn(everything()).await;
    browser::shutdown().await;
    run.unwrap();
}

async fn everything() {
    if browser::executable().is_none() {
        eprintln!("no browser here");
        return;
    }
    let seen = Seen::default();
    let address = site(seen.clone()).await;
    let dir = std::env::temp_dir().join(format!("ror-web-{}", std::process::id()));
    // SAFETY: nothing else runs in this test program yet.
    unsafe { std::env::set_var("RORCHESTRATOR_WEB_TEST", &address) };
    rorchestrator_db::init(&dir).unwrap();
    let hello = json!({"messages": [{"role": "system", "content": "Be kind"}, {"role": "user", "content": "Hello\nthere"}]});

    let (status, text) = ask(request("gemini-web", "gemini-3.7-flash", "abc", hello.clone(), false)).await;
    let content = jsval::parse(&text).unwrap_or_default();
    let content = content.at("choices").nth(0).at("message").at("content").text().to_owned();
    assert_eq!((status, content.as_str()), (200, "You said System:|Be kind|Hello|there in 3.7 Flash"), "{text}");
    // The note about searching is not part of the answer.
    let (_, text) = ask(request("gemini-web", "gemini-3.1-pro", "abc", hello.clone(), true)).await;
    assert!(text.contains("You said") && !text.contains("Searching") && text.ends_with("data: [DONE]\n\n"), "{text}");
    let (status, text) = ask(request("gemini-web", "gemini-3.1-flash-lite", "abc", hello.clone(), false)).await;
    assert!(status == 400 && text.contains("could not verify"), "{status} {text}");
    let mut tools = hello.clone();
    tools["tools"] = json!([{"type": "function"}]);
    assert_eq!(ask(request("gemini-web", "gemini-3.1-pro", "abc", tools, false)).await.0, 400);
    assert_eq!(ask(request("gemini-web", "gemini-3.1-pro", "", hello.clone(), false)).await.0, 401);
    let images = gemini_web::images(&json!({"apiKey": "abc"}), "a cat", "1:1", 1).await.map_err(|e| e.1).unwrap();
    assert_eq!((images[0].mime.as_str(), images[0].size), ("image/png", (120, 100)));

    let muse = "hatch_sess=s; hatch_gw=old";
    let picture = json!({"messages": [{"role": "user", "content": [{"type": "text", "text": "Look"}, {"type": "image_url", "image_url": {"url": "data:image/png;base64,iVBORw0KGgo="}}]}]});
    let (status, text) = ask(request("muse-web", "muse-chat", muse, picture, false)).await;
    // The request to publish something was declined.
    assert!(status == 200 && text.contains("Reply to Look with 1 files"), "{status} {text}");
    let order = muse_web::Order { prompt: "a dog", video: false, size: "", seconds: "", images: Vec::new() };
    let made = muse_web::media(&json!({"apiKey": muse}), &order).await.map_err(|e| e.1).unwrap();
    assert_eq!((made.mime.as_str(), made.size), ("image/png", (64, 32)));
    assert!(seen.lock().unwrap().iter().any(|r| r.starts_with("POST /api/hatch/vm/wake") && r.contains("hatch_sess=s; hatch_gw=new")));
    assert_eq!(ask(request("muse-web", "muse-chat", "other=1", hello.clone(), false)).await.0, 401);

    let (status, text) = ask(request("perplexity-web", "pplx-auto", "token", hello, false)).await;
    assert!(status == 200 && text.contains("From the web"), "{status} {text}");
    let asked = seen.lock().unwrap().iter().find(|r| r.contains("perplexity_ask")).cloned().unwrap().to_lowercase();
    assert!(asked.contains("user-agent: rorchestrator") && asked.contains("cookie: __secure-next-auth.session-token=token"), "{asked}");

    // A window opens for a moment. The page signs in by itself.
    if std::env::var_os("RORCHESTRATOR_WEB_WINDOW").is_some() {
        assert!(web_login::start("grok-web", "").is_err());
        web_login::start("muse-web", "my work!").unwrap();
        for _ in 0..60 {
            tokio::time::sleep(Duration::from_millis(500)).await;
            if web_login::status("muse-web").unwrap().status != "running" {
                break;
            }
        }
        let session = web_login::status("muse-web").unwrap();
        assert_eq!((session.status, session.profile.as_str()), ("success", "my-work-"), "{:?}", session.error);
        assert_eq!(session.credential.as_deref(), Some("hatch_sess=signed-in"));
        assert_eq!(web_login::profiles(), ["my-work-"]);
    }
    rorchestrator_db::close();
    let _ = std::fs::remove_dir_all(dir);
}
