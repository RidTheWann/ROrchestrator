//! Chrome or Edge of the user, driven over the DevTools protocol in place of Playwright
//! (`open-sse/services/browserPool.js`, `executors/gemini-web/browserLease.js`).
//!
//! The browser runs as it is: nothing hides that a program drives it, no other user agent is
//! claimed, and no check of a site is answered. A site that objects gets its way.

use crate::http::ExecError;
use futures_util::{SinkExt, StreamExt};
use jsval::{Js, Value, json, stringify};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, LazyLock, Mutex};
use std::time::Duration;
use tokio::net::TcpStream;
use tokio::sync::{mpsc, oneshot};
use tokio::time::{Instant, sleep, timeout};
use tokio_tungstenite::tungstenite::{Message, protocol::WebSocketConfig};

const IDLE: Duration = Duration::from_secs(60);
const CALL: Duration = Duration::from_secs(60);
/// Pictures and videos come out of the page as text.
const MAX_MESSAGE: usize = 256 << 20;

type Result<T> = std::result::Result<T, ExecError>;
type Waiting = Arc<Mutex<Option<HashMap<u64, oneshot::Sender<Value>>>>>;

fn lock<T>(m: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

pub const NO_BROWSER: &str = "This provider needs Google Chrome, Chromium or Microsoft Edge on the computer of the server. Install one, or set CHROME_PATH.";

/// Tests put a server of their own (`http://127.0.0.1:port`) in place of every site. Only in debug builds.
pub(crate) fn test_site() -> Option<String> {
    std::env::var("RORCHESTRATOR_WEB_TEST").ok().filter(|_| cfg!(debug_assertions))
}

/// The address of a site, unless a test stands in for it.
pub(crate) fn address(url: &str) -> String {
    match (test_site(), url.split_once("://").map(|(_, rest)| rest.split_once('/').map_or("", |(_, path)| path))) {
        (Some(test), Some(path)) => format!("{test}/{path}"),
        _ => url.to_owned(),
    }
}

/// `resolveSystemChromeExecutable()`
pub fn executable() -> Option<PathBuf> {
    let custom = ["NINEROUTER_BROWSER_BIN", "CHROME_PATH"]
        .into_iter()
        .filter_map(|v| std::env::var_os(v).filter(|p| !p.is_empty()).map(PathBuf::from));
    let fixed = [
        "/Applications/Google Chrome.app/Contents/MacOS/Google Chrome",
        "/Applications/Microsoft Edge.app/Contents/MacOS/Microsoft Edge",
        "/usr/bin/google-chrome",
        "/usr/bin/google-chrome-stable",
        "/usr/bin/chromium",
        "/usr/bin/chromium-browser",
        "/usr/bin/microsoft-edge",
    ];
    let windows = ["Google/Chrome/Application/chrome.exe", "Microsoft/Edge/Application/msedge.exe"].into_iter().flat_map(|file| {
        ["PROGRAMFILES", "PROGRAMFILES(X86)", "LOCALAPPDATA"].into_iter().filter_map(move |var| Some(PathBuf::from(std::env::var_os(var)?).join(file)))
    });
    custom.chain(fixed.map(PathBuf::from)).chain(windows).find(|p| p.is_file())
}

/// Match `isMissingBrowserExecutable` from `executors/browserExecutableCheck.js`.
pub fn is_missing_browser_executable(message: &str) -> bool {
    if message.is_empty() {
        return false;
    }
    let lower = message.to_ascii_lowercase();
    lower.contains("executable doesn't exist")
        || lower.contains("executablenotfound")
        || lower.contains("playwright install")
        || (lower.contains("chromium") && lower.contains("download"))
}

/// Match `isMissingDisplay` from `executors/browserExecutableCheck.js`.
pub fn is_missing_display(message: &str) -> bool {
    if message.is_empty() {
        return false;
    }
    let lower = message.to_ascii_lowercase();
    lower.contains("xserver")
        || lower.contains("x server")
        || lower.contains("headed browser without")
        || lower.contains("$display")
}

pub struct Browser {
    calls: mpsc::UnboundedSender<Message>,
    waiting: Waiting,
    next: AtomicU64,
    pages: AtomicUsize,
    child: Mutex<Option<tokio::process::Child>>,
    /// Removed with the browser; the window for signing in keeps its own.
    temporary: Option<PathBuf>,
}

#[cfg(target_os = "linux")]
const MISSING_DISPLAY_MESSAGE: &str =
    "Missing X server or $DISPLAY: a headed browser needs a display. Install Xvfb (apt-get install xvfb) or run with xvfb-run.";

#[cfg(target_os = "linux")]
static XVFB: LazyLock<tokio::sync::Mutex<Option<(tokio::process::Child, String)>>> =
    LazyLock::new(Default::default);

#[cfg(target_os = "linux")]
async fn ensure_virtual_display() -> Result<Option<String>> {
    let has_display = std::env::var_os("DISPLAY").is_some_and(|v| !v.is_empty())
        || std::env::var_os("WAYLAND_DISPLAY").is_some_and(|v| !v.is_empty());
    if has_display {
        return Ok(None);
    }
    let mut guard = XVFB.lock().await;
    if let Some((child, display)) = guard.as_mut()
        && matches!(child.try_wait(), Ok(None))
    {
        return Ok(Some(display.clone()));
    }
    let mut cmd = tokio::process::Command::new("Xvfb");
    cmd.args(["-screen", "0", "1280x1024x24", "-nolisten", "tcp", ":99"])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .kill_on_drop(true);
    let mut child = cmd
        .spawn()
        .map_err(|e| ExecError::new(format!("{MISSING_DISPLAY_MESSAGE} ({e})")))?;
    let probe = tokio::time::Instant::now();
    while probe.elapsed() < Duration::from_secs(5) {
        if let Ok(Some(_)) = child.try_wait() {
            return Err(ExecError::new(format!("{MISSING_DISPLAY_MESSAGE} (Xvfb exited)")));
        }
        if Path::new("/tmp/.X11-unix/X99").exists() {
            let display = ":99".to_string();
            *guard = Some((child, display.clone()));
            return Ok(Some(display));
        }
        sleep(Duration::from_millis(100)).await;
    }
    let _ = child.kill().await;
    Err(ExecError::new(format!("{MISSING_DISPLAY_MESSAGE} (Xvfb start timeout)")))
}

#[cfg(target_os = "linux")]
async fn stop_virtual_display() {
    if let Some((mut child, _)) = XVFB.lock().await.take() {
        let _ = child.kill().await;
    }
}

impl Browser {
    /// With `profile` a window opens and its sign-ins stay in that directory.
    pub async fn launch(profile: Option<&Path>) -> Result<Arc<Browser>> {
        let program = executable().ok_or_else(|| ExecError::new(NO_BROWSER))?;
        let temporary = profile.is_none().then(|| std::env::temp_dir().join(format!("rorchestrator-web-{}", jsval::env::uuid())));
        let dir = profile.or(temporary.as_deref()).unwrap_or(Path::new(".")).to_path_buf();
        let failed = |e: std::io::Error| ExecError::new(format!("Cannot start the browser: {e}"));
        std::fs::create_dir_all(&dir).map_err(failed)?;
        let port_file = dir.join("DevToolsActivePort");
        let _ = std::fs::remove_file(&port_file);
        let mut command = tokio::process::Command::new(program);
        // The port is chosen by the browser and only open on this computer.
        command.arg("--remote-debugging-port=0").arg("--remote-debugging-address=127.0.0.1");
        command.arg(format!("--user-data-dir={}", dir.display()));
        command.args(["--no-first-run", "--no-default-browser-check", "--disable-sync", "--disable-component-update", "--disable-background-networking"]);
        if temporary.is_some() {
            command.args(["--headless=new", "--mute-audio"]);
        } else {
            #[cfg(target_os = "linux")]
            if let Some(display) = ensure_virtual_display().await? {
                command.env("DISPLAY", display);
            }
        }
        command.arg("about:blank").stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null()).kill_on_drop(true);
        let child = command.spawn().map_err(failed)?;
        let started = Instant::now();
        let address = loop {
            if let Some((port, path)) = std::fs::read_to_string(&port_file).ok().and_then(|t| {
                let (port, path) = t.split_once('\n')?;
                Some((port.trim().parse::<u16>().ok()?, path.trim().to_owned()))
            }) {
                break (port, path);
            }
            if started.elapsed() > Duration::from_secs(20) {
                return Err(ExecError::new("The browser did not start. Close other windows of this profile and try again."));
            }
            sleep(Duration::from_millis(100)).await;
        };
        let tcp = TcpStream::connect(("127.0.0.1", address.0)).await.map_err(failed)?;
        let url = format!("ws://127.0.0.1:{}{}", address.0, address.1);
        let config = WebSocketConfig::default().max_message_size(Some(MAX_MESSAGE)).max_frame_size(Some(MAX_MESSAGE));
        let (socket, _) = tokio_tungstenite::client_async_with_config(url, tcp, Some(config))
            .await
            .map_err(|e| ExecError::new(format!("Cannot reach the browser: {e}")))?;
        let (mut out, mut input) = socket.split();
        let (calls, mut queue) = mpsc::unbounded_channel::<Message>();
        let waiting: Waiting = Arc::new(Mutex::new(Some(HashMap::new())));
        tokio::spawn(async move {
            while let Some(message) = queue.recv().await {
                if out.send(message).await.is_err() {
                    break;
                }
            }
        });
        let answers = waiting.clone();
        tokio::spawn(async move {
            while let Some(Ok(message)) = input.next().await {
                let Ok(text) = message.into_text() else { continue };
                let Some(value) = jsval::parse(&text) else { continue };
                let asked = value.at("id").as_u64().and_then(|id| lock(&answers).as_mut()?.remove(&id));
                if let Some(asked) = asked {
                    let _ = asked.send(value);
                }
            }
            // Nobody answers any more: every waiting call ends now.
            lock(&answers).take();
        });
        Ok(Arc::new(Browser { calls, waiting, next: AtomicU64::new(1), pages: AtomicUsize::new(0), child: Mutex::new(Some(child)), temporary }))
    }

    pub fn alive(&self) -> bool {
        lock(&self.waiting).is_some()
    }

    pub async fn call(&self, session: Option<&str>, method: &str, params: Value) -> Result<Value> {
        let gone = || ExecError::new("The browser was closed");
        let id = self.next.fetch_add(1, Ordering::Relaxed);
        let mut message = json!({"id": id, "method": method, "params": params});
        if let Some(session) = session {
            message["sessionId"] = session.into();
        }
        let (send, receive) = oneshot::channel();
        lock(&self.waiting).as_mut().ok_or_else(gone)?.insert(id, send);
        self.calls.send(Message::text(stringify(&message))).map_err(|_| gone())?;
        let mut answer = match timeout(CALL, receive).await {
            Ok(answer) => answer.map_err(|_| gone())?,
            Err(_) => return Err(ExecError::new(format!("The browser does not answer ({method})"))),
        };
        match answer.at("error").at("message").non_empty() {
            Some(error) => Err(ExecError::new(format!("{method}: {error}"))),
            None => Ok(answer["result"].take()),
        }
    }

    /// The cookies of the window's own profile.
    pub async fn cookies(&self) -> Result<Vec<Value>> {
        Ok(self.call(None, "Storage.getCookies", json!({})).await?.at("cookies").items().to_vec())
    }

    /// The first tab of the window.
    pub async fn window(self: &Arc<Self>) -> Result<Page> {
        let targets = self.call(None, "Target.getTargets", json!({})).await?;
        let tab = targets.at("targetInfos").items().iter().find(|t| t.at("type").eq_str("page"));
        let target = tab.map(|t| t.at("targetId").text().to_owned()).ok_or_else(|| ExecError::new("The browser has no window"))?;
        self.attach(target, None).await
    }

    /// A page with these cookies, apart from every other account.
    pub async fn page(self: &Arc<Self>, cookies: Value) -> Result<Page> {
        let context = self.call(None, "Target.createBrowserContext", json!({"disposeOnDetach": true})).await?;
        let context = context.at("browserContextId").text().to_owned();
        self.call(None, "Storage.setCookies", json!({"cookies": cookies, "browserContextId": context})).await?;
        let target = self.call(None, "Target.createTarget", json!({"url": "about:blank", "browserContextId": context})).await?;
        self.attach(target.at("targetId").text().to_owned(), Some(context)).await
    }

    async fn attach(self: &Arc<Self>, target: String, context: Option<String>) -> Result<Page> {
        let session = self.call(None, "Target.attachToTarget", json!({"targetId": target, "flatten": true})).await?;
        self.pages.fetch_add(1, Ordering::AcqRel);
        Ok(Page { browser: self.clone(), session: session.at("sessionId").text().to_owned(), context })
    }

    /// Asks the browser to end, so that it writes its profile, and then makes sure.
    pub async fn close(&self) {
        let _ = timeout(Duration::from_secs(3), self.call(None, "Browser.close", json!({}))).await;
        let child = lock(&self.child).take();
        if let Some(mut child) = child
            && timeout(Duration::from_secs(5), child.wait()).await.is_err()
        {
            let _ = child.kill().await;
        }
        if let Some(dir) = &self.temporary {
            for _ in 0..10 {
                // Windows releases the files a moment later.
                if std::fs::remove_dir_all(dir).is_ok() || !dir.exists() {
                    break;
                }
                sleep(Duration::from_millis(200)).await;
            }
        }
    }
}

/// The one browser without a window, for all requests.
static SHARED: LazyLock<tokio::sync::Mutex<Option<Arc<Browser>>>> = LazyLock::new(Default::default);

/// A page of the shared browser, which ends a minute after its last page.
pub async fn page(cookies: Value) -> Result<Page> {
    let mut shared = SHARED.lock().await;
    if let Some(browser) = shared.as_ref().filter(|b| b.alive()) {
        return browser.page(cookies).await;
    }
    let browser = Browser::launch(None).await?;
    *shared = Some(browser.clone());
    let page = browser.page(cookies).await;
    tokio::spawn(async move {
        let mut idle = Instant::now();
        while browser.alive() && idle.elapsed() < IDLE {
            sleep(Duration::from_secs(5)).await;
            if browser.pages.load(Ordering::Acquire) > 0 {
                idle = Instant::now();
            }
        }
        let mut shared = SHARED.lock().await;
        if browser.pages.load(Ordering::Acquire) == 0 || !browser.alive() {
            shared.take_if(|b| Arc::ptr_eq(b, &browser));
        }
        drop(shared);
        browser.close().await;
    });
    page
}

/// Ends the shared browser with the server.
pub async fn shutdown() {
    if let Some(browser) = SHARED.lock().await.take() {
        browser.close().await;
    }
    #[cfg(target_os = "linux")]
    stop_virtual_display().await;
}

/// One tab. Its cookies and data go with it.
pub struct Page {
    browser: Arc<Browser>,
    session: String,
    context: Option<String>,
}

impl Page {
    async fn call(&self, method: &str, params: Value) -> Result<Value> {
        self.browser.call(Some(&self.session), method, params).await
    }

    pub async fn goto(&self, url: &str, wait: Duration) -> Result<()> {
        let url = &address(url);
        crate::http::allowed_offline(url)?;
        let answer = timeout(wait, self.call("Page.navigate", json!({"url": url}))).await;
        let answer = answer.map_err(|_| ExecError::new(format!("Timeout opening {url}")))??;
        if let Some(error) = answer.at("errorText").non_empty() {
            return Err(ExecError::new(format!("Cannot open {url}: {error}")));
        }
        let end = Instant::now() + wait;
        while Instant::now() < end {
            // While the page changes, there is nothing to ask.
            if self.eval("document.readyState !== 'loading' && location.href !== 'about:blank'").await.is_ok_and(|v| v.truthy()) {
                return Ok(());
            }
            sleep(Duration::from_millis(100)).await;
        }
        Err(ExecError::new(format!("Timeout opening {url}")))
    }

    /// The value of an expression in the page.
    pub async fn eval(&self, script: &str) -> Result<Value> {
        let params = json!({"expression": script, "awaitPromise": true, "returnByValue": true, "userGesture": true});
        let mut answer = self.call("Runtime.evaluate", params).await?;
        if answer.at("exceptionDetails").truthy() {
            let details = answer.at("exceptionDetails");
            let message = details.at("exception").at("description").non_empty().unwrap_or(details.at("text").text());
            return Err(ExecError::new(message.lines().next().unwrap_or_default().to_owned()));
        }
        Ok(answer["result"]["value"].take())
    }

    /// Text at the cursor, at once: line breaks do not count as Enter.
    pub async fn insert(&self, text: &str) -> Result<()> {
        self.call("Input.insertText", json!({"text": text})).await.map(drop)
    }

    pub async fn press_enter(&self) -> Result<()> {
        for (kind, text) in [("keyDown", "\r"), ("keyUp", "")] {
            let mut key = json!({"type": kind, "key": "Enter", "code": "Enter", "windowsVirtualKeyCode": 13, "nativeVirtualKeyCode": 13});
            if !text.is_empty() {
                key["text"] = text.into();
            }
            self.call("Input.dispatchKeyEvent", key).await?;
        }
        Ok(())
    }
}

impl Drop for Page {
    fn drop(&mut self) {
        let (browser, context) = (self.browser.clone(), self.context.take());
        if let Ok(runtime) = tokio::runtime::Handle::try_current() {
            runtime.spawn(async move {
                if let Some(context) = context {
                    let _ = browser.call(None, "Target.disposeBrowserContext", json!({"browserContextId": context})).await;
                }
                browser.pages.fetch_sub(1, Ordering::AcqRel);
            });
        }
    }
}

/// `toPlaywrightCookies(header, domain)` as DevTools wants them.
pub fn cookies(header: &str, domain: &str) -> Value {
    let bare = domain.trim_start_matches('.');
    pairs(header)
        .into_iter()
        .map(|(name, value)| {
            // These belong to one host; a domain makes the browser refuse all of them.
            let place = if name.starts_with("__Host-") { ("url", format!("https://{bare}/")) } else { ("domain", format!(".{bare}")) };
            let mut cookie = json!({"name": name, "value": value, "path": "/", "secure": true});
            cookie[place.0] = place.1.into();
            cookie
        })
        .collect()
}

/// The names and values of a `Cookie` header, without attributes pasted along.
pub fn pairs(header: &str) -> Vec<(String, String)> {
    let attribute = |name: &str| {
        ["path", "domain", "expires", "max-age", "secure", "httponly", "samesite"].contains(&name.to_lowercase().as_str())
    };
    let parts = header.split(';').filter_map(|part| part.split_once('='));
    parts.map(|(n, v)| (n.trim().to_owned(), v.trim().to_owned())).filter(|(n, v)| !n.is_empty() && !v.is_empty() && !attribute(n)).collect()
}

/// `normalizeCookieHeaderInput(value)`: a header, a value alone for `name`, or the export of a
/// cookie editor.
pub fn normalize(raw: &str, name: Option<&str>) -> Result<String> {
    let text = raw.trim();
    let text = jsval::re!("^bearer\\s+", "i").sub(text, "");
    let text = jsval::re!("^cookie:", "i").sub(&text, "");
    let text = text.trim();
    if text.starts_with(['[', '{']) {
        let bad = || ExecError::new("Invalid cookie JSON: expected an array of cookie objects or an object with a cookies array");
        let parsed = jsval::parse(text).ok_or_else(bad)?;
        let list = if parsed.is_array() { &parsed } else { parsed.at("cookies") };
        let list = list.as_array().ok_or_else(bad)?;
        let pair = |c: &Value| Some(format!("{}={}", c.at("name").non_empty()?, c.at("value").as_str()?));
        return Ok(list.iter().map(pair).collect::<Option<Vec<_>>>().ok_or_else(bad)?.join("; "));
    }
    Ok(match name {
        Some(name) if !text.is_empty() && !text.contains('=') => format!("{name}={text}"),
        _ => text.to_owned(),
    })
}

/// The same helper, for text inside a script.
pub fn quote(text: &str) -> String {
    stringify(&text.into())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cookies_from_every_source() {
        assert_eq!(normalize("Cookie: a=1; b=2", None).unwrap(), "a=1; b=2");
        assert_eq!(normalize("xyz", Some("sid")).unwrap(), "sid=xyz");
        assert_eq!(normalize(r#"[{"name":"a","value":"1","domain":".x.com"},{"name":"b","value":"2"}]"#, None).unwrap(), "a=1; b=2");
        assert!(normalize(r#"[{"name":"a"}]"#, None).is_err() && normalize("{}", None).is_err());
        assert_eq!(pairs("a=1; Path=/; b=x=y; c="), [("a".into(), "1".into()), ("b".into(), "x=y".into())]);
        let list = cookies("__Host-a=1; b=2", ".x.com");
        assert_eq!(list.nth(0).at("url").text(), "https://x.com/");
        assert_eq!(list.nth(1).at("domain").text(), ".x.com");
    }
}
