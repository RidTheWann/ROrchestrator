//! A small browser in a window of its own, which floats over the others: for music, messages
//! or looking something up beside the work. It has two tabs at most.
//!
//! It costs nothing until it is opened, and nothing any more once it is closed. A new tab is only
//! a drawing of the bar; a web view starts with the first address. A tab that nobody looks at is
//! put to sleep after a while unless it plays, loads or holds something that was written: only its
//! address stays, and it loads again when somebody comes back.
//!
//! What a page takes is mostly up to the page, and the one for phones takes much less and fits a
//! narrow window. So it is asked for where nothing speaks against it, see [`State::wants`].
//!
//! The bar is a page of this program (`bar/`) and the only one that can give orders, see
//! [`browser`] and `capabilities/browser.json`. Web sites are shown in plain web views above it,
//! which know nothing of this program: no command reaches them, and what they store is kept apart
//! from the sign-in of the dashboard. They are made with `wry` itself, because the feature of
//! tauri for this also changes how the main window is built.
//!
//! All of it lives on the thread of the windows. Web views call back while they are being made,
//! so a call back never does anything at once: see [`later`].

use crate::{open_outside, unused};
use serde::{Deserialize, Serialize};
use std::cell::RefCell;
use std::collections::BTreeMap;
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};
use tauri::async_runtime::spawn;
use tauri::webview::{Color, WebviewWindowBuilder};
use tauri::{AppHandle, LogicalPosition, LogicalSize, Manager, PhysicalPosition, Theme, Url, WebviewUrl, WebviewWindow, Window, WindowEvent};
use tokio::sync::oneshot;
use wry::{PageLoadEvent, PermissionResponse, Rect, WebContext, WebView, WebViewBuilder};

pub const LABEL: &str = "browser";
const MOST: usize = 2;
/// How high the bar is above a page, as in `bar/bar.css`.
const HEIGHT: f64 = 84.0;
/// How long a tab that nobody looks at stays awake.
const AWAKE: Duration = Duration::from_secs(180);
/// How long somebody has to work in another window before a page in view keeps less.
const BESIDE: Duration = Duration::from_secs(10);
/// How long a sign-in in a small window may take.
const SIGN_IN: Duration = Duration::from_secs(900);
const SEARCH: &str = "https://www.google.com/search";
/// From this width on there is room for a page for computers.
const WIDE: f64 = 700.0;
/// Sites that keep their page for computers: the one for phones stops the music when it goes out of
/// view, only sends people to an app, or needs a finger to go on to the next video (TikTok). The
/// sign-in of Google sees the web view as it is.
const FOR_COMPUTERS: [&str; 13] = [
    "youtube.com", "youtu.be", "spotify.com", "soundcloud.com", "music.apple.com", "deezer.com", "tidal.com", "joox.com", "whatsapp.com", "telegram.org",
    "discord.com", "tiktok.com", "accounts.google.com",
];
/// How wide the window is at first.
const WIDTH: f64 = 440.0;

/// How the web view of Windows is started for web sites. They keep the walls between them that a
/// browser has, a process for each site and SmartScreen among them; only extras go. Scripts tidy up
/// after themselves more often, which gives back a sixth of the memory of a heavy page.
#[cfg(windows)]
const ARGUMENTS: &str = concat!(
    "--disable-features=msWebOOUI,msPdfOOUI,Translate,OptimizationHints,MediaRouter,SpareRendererForSitePerProcess ",
    "--disable-extensions --disable-sync --no-pings --js-flags=--memory-saver-mode,--max-semi-space-size=4",
);

/// Something would be lost if the page went now: it plays, or somebody has written in it. What was
/// searched for is no loss.
const IN_USE: &str = "(() => {
    const plays = [...document.querySelectorAll('audio,video')].some((m) => !m.paused && !m.muted && m.volume > 0) || navigator.mediaSession?.playbackState === 'playing';
    const kinds = ['', 'text', 'email', 'tel', 'url', 'number', 'date', 'datetime-local'].map((k) => k ? `input[type=${k}]` : 'input:not([type])');
    const fields = document.querySelectorAll(`textarea,[contenteditable=true],[contenteditable=\"\"],${kinds}`);
    const seeks = (f) => f.closest('[role=search]') || /combobox|searchbox/.test(f.role) || /^(q|s|query|search.*)$/i.test(f.name);
    return plays || [...fields].some((f) => !f.readOnly && !f.disabled && !seeks(f) && ('value' in f ? f.value : f.textContent).trim() !== '');
})()";

#[derive(Default)]
struct Tab {
    id: u32,
    /// Nothing: the page for a new tab, which the bar draws.
    url: Option<Url>,
    /// Asks for pages for phones now.
    phone: bool,
    /// Asks for them where a site has no say.
    prefers: bool,
    /// The page that is there came as one for phones.
    came: bool,
    title: String,
    loading: bool,
    /// Files on their way to the computer.
    downloads: u32,
    /// When it opened a small window, which may still have something to tell it.
    asked: Option<Instant>,
    /// How often it went out of view. A timer that was set before does nothing.
    left: u64,
    view: Option<Rc<WebView>>,
}

#[derive(Default)]
struct State {
    tabs: Vec<Tab>,
    /// The tab that is in view.
    front: u32,
    /// Over all other windows.
    floats: bool,
    minimized: bool,
    /// The button has put the window away. Not every system says that it is minimized.
    away: bool,
    /// When another window came to the front.
    left: Option<Instant>,
    /// A video fills the window.
    full: bool,
    /// Where somebody has chosen the page for phones, or the one for computers.
    chosen: BTreeMap<String, bool>,
    /// Trackers stay out, and with them the ads that bring them.
    shield: bool,
    look: Look,
    said: String,
    context: Option<WebContext>,
    /// Holds the web sites above the bar.
    #[cfg(target_os = "linux")]
    pages: Option<gtk::Box>,
    #[cfg(target_os = "linux")]
    small: Option<Small>,
}

/// What Agent Chat says about itself, so that the bar has its colours and its language.
#[derive(Serialize, Deserialize, Default, Clone)]
#[serde(default)]
pub struct Look {
    dark: bool,
    /// Nothing moves.
    still: bool,
    lang: String,
    words: BTreeMap<String, String>,
}

/// What is there again next time.
#[derive(Serialize, Deserialize)]
#[serde(default)]
struct Saved {
    tabs: Vec<(Option<Url>, String)>,
    front: usize,
    floats: bool,
    position: Option<(i32, i32)>,
    /// Without the scale of the screen, which may be another one next time.
    size: Option<(f64, f64)>,
    phone: BTreeMap<String, bool>,
    shield: bool,
}

impl Default for Saved {
    fn default() -> Self {
        Saved { tabs: Vec::new(), front: 0, floats: true, position: None, size: None, phone: BTreeMap::new(), shield: false }
    }
}

thread_local! {
    static STATE: RefCell<State> = RefCell::default();
}

/// Only for looking and noting something: nothing may be called from inside that could come back.
fn with<T>(f: impl FnOnce(&mut State) -> T) -> T {
    STATE.with_borrow_mut(f)
}

impl State {
    fn tab(&mut self, id: u32) -> Option<&mut Tab> {
        self.tabs.iter_mut().find(|t| t.id == id)
    }

    fn view(&mut self, id: u32) -> Option<Rc<WebView>> {
        self.tab(id)?.view.clone()
    }

    /// A new tab, if there is room for one.
    fn add(&mut self) -> Option<u32> {
        if self.tabs.len() >= MOST {
            return None;
        }
        let id = self.tabs.iter().map(|t| t.id).max().unwrap_or(0) + 1;
        self.tabs.push(Tab { id, ..Tab::default() });
        Some(id)
    }

    /// Whether a site gets its page for phones. Nothing: it is all the same, and a link leads to
    /// whatever the tab has asked for so far.
    fn wants(&self, url: &Url) -> Option<bool> {
        let own = url.domain().is_none_or(|name| name == "localhost");
        self.chosen.get(&site(url)).copied().or((own || is_for_computers(url)).then_some(false))
    }

    fn is_in_view(&self, id: u32) -> bool {
        self.front == id && !self.minimized
    }
}

/// Does something on the thread of the windows once what happens there now is over.
fn later(app: &AppHandle, f: impl FnOnce(&AppHandle) + Send + 'static) {
    let app = app.clone();
    spawn(async move {
        let there = app.clone();
        let _ = app.run_on_main_thread(move || f(&there));
    });
}

fn window(app: &AppHandle) -> Option<WebviewWindow> {
    app.get_webview_window(LABEL)
}

fn folder(app: &AppHandle) -> Option<PathBuf> {
    app.path().app_local_data_dir().ok().map(|dir| dir.join("browser"))
}

/// What a web page may be shown for. Other programs and the files of this computer are left alone.
fn is_page(url: &Url) -> bool {
    matches!(url.scheme(), "http" | "https") && !url.host_str().is_some_and(|h| h.ends_with(".localhost"))
}

/// The name of a site, which often has another one for phones.
fn site(url: &Url) -> String {
    without(url, &["www.", "m.", "mobile."])
}

fn without(url: &Url, starts: &[&str]) -> String {
    let host = url.host_str().unwrap_or_default();
    starts.iter().find_map(|start| host.strip_prefix(start).filter(|rest| rest.contains('.'))).unwrap_or(host).into()
}

fn is_for_computers(url: &Url) -> bool {
    let site = site(url);
    FOR_COMPUTERS.iter().any(|c| site.strip_suffix(c).is_some_and(|before| before.is_empty() || before.ends_with('.')))
}

/// An address, or words to search for.
fn address(text: &str) -> Option<Url> {
    let text = text.trim();
    if text.is_empty() {
        return None;
    }
    if let Ok(url) = Url::parse(text)
        && is_page(&url)
    {
        return Some(url);
    }
    let host = text.split(['/', '?', '#']).next().unwrap_or_default();
    let name = host.split(':').next().unwrap_or_default();
    let here = name == "localhost" || name.parse::<std::net::Ipv4Addr>().is_ok();
    let known = name.rsplit_once('.').is_some_and(|(before, end)| !before.is_empty() && end.len() > 1 && end.chars().all(char::is_alphabetic));
    if !text.contains(char::is_whitespace)
        && (here || known)
        && let Ok(url) = Url::parse(&format!("{}://{text}", if here { "http" } else { "https" }))
        && is_page(&url)
    {
        return Some(url);
    }
    Url::parse_with_params(SEARCH, [("q", text)]).ok()
}

/// The button in Agent Chat: opens the window, brings it to the front, or puts it away if it is
/// there already. Put away it plays on; its own ✕ ends it.
pub fn toggle(app: &AppHandle, look: Look) {
    static OPENING: AtomicBool = AtomicBool::new(false);
    static PRESSED: Mutex<Option<Instant>> = Mutex::new(None);
    // The second half of a double click would undo the first.
    let before = PRESSED.lock().ok().and_then(|mut at| at.replace(Instant::now()));
    if before.is_some_and(|at| at.elapsed() < Duration::from_millis(500)) || OPENING.swap(true, Ordering::SeqCst) {
        return;
    }
    let app = app.clone();
    // Not on the thread of the windows: on Windows a window with a web view cannot start from there.
    spawn(async move {
        if window(&app).is_some() {
            later(&app, |app| come_or_go(app, look));
        } else if let Err(e) = open(&app, look) {
            eprintln!("[Browser] {e}");
        }
        OPENING.store(false, Ordering::SeqCst);
    });
}

fn come_or_go(app: &AppHandle, look: Look) {
    let Some(window) = window(app) else { return };
    let gone = window.is_minimized().unwrap_or(false);
    let go = with(|s| {
        s.look = look;
        // The click has just taken it from the front. Otherwise another window may cover it.
        let seen = s.floats || s.left.is_some_and(|at| at.elapsed() < Duration::from_secs(1));
        s.away = !gone && !s.away && seen;
        s.away
    });
    if go {
        let _ = window.minimize();
    } else {
        let _ = window.unminimize();
        let _ = window.set_focus();
    }
    look_again(app);
    tell(app);
}

fn open(app: &AppHandle, look: Look) -> tauri::Result<()> {
    let file = folder(app).and_then(|dir| std::fs::read(dir.join("window.json")).ok());
    let mut saved: Saved = file.and_then(|bytes| serde_json::from_slice(&bytes).ok()).unwrap_or_default();
    saved.tabs.truncate(MOST);

    let builder = WebviewWindowBuilder::new(app, LABEL, WebviewUrl::App("index.html".into()))
        .title("Browser | ROrchestrator")
        .inner_size(WIDTH, 720.0)
        .min_inner_size(320.0, 360.0)
        .always_on_top(saved.floats)
        .theme(Some(if look.dark { Theme::Dark } else { Theme::Light }))
        .background_color(if look.dark { Color(28, 28, 30, 255) } else { Color(246, 246, 248, 255) })
        .visible(false)
        .disable_drag_drop_handler()
        // The bar shows itself and nothing else.
        .on_navigation(|url| url.scheme() == "tauri" || url.host_str() == Some("tauri.localhost"))
        .on_new_window(|_, _| tauri::webview::NewWindowResponse::Deny);
    // It shares the processes of the web sites, which are there anyway, not those of the dashboard.
    #[cfg(windows)]
    let builder = builder.data_directory(folder(app).unwrap_or_default()).additional_browser_args(ARGUMENTS);
    let window = builder.build()?;
    settle(app, &window, &saved);

    app.run_on_main_thread({
        let app = app.clone();
        move || {
            // Not every system knows the new size of a window that nobody has seen yet.
            let narrow = saved.size.map_or(WIDTH, |(width, _)| width) < WIDE;
            let front = with(|s| {
                *s = State { floats: saved.floats, chosen: saved.phone, shield: saved.shield, look, ..State::default() };
                for (url, title) in saved.tabs {
                    if let Some(id) = s.add()
                        && let Some(tab) = s.tab(id)
                    {
                        (tab.url, tab.title, tab.prefers) = (url.filter(is_page), title, narrow);
                    }
                }
                if s.tabs.is_empty() {
                    s.add();
                }
                s.tabs.get(saved.front).unwrap_or(&s.tabs[0]).id
            });
            #[cfg(target_os = "linux")]
            lay_out(&window);
            #[cfg(windows)]
            guard(&window, saved.shield);
            let _ = window.show();
            bring(&app, front);
        }
    })
}

/// Where it was last time, or in the lower right corner of the screen on which the work is.
fn settle(app: &AppHandle, window: &WebviewWindow, saved: &Saved) {
    let resize = || if let Some((width, height)) = saved.size {
        let _ = window.set_size(LogicalSize::new(width, height));
    };
    let screens = window.available_monitors().unwrap_or_default();
    let there = |(x, y): &(i32, i32)| screens.iter().any(|m| {
        let (at, room) = (m.position(), m.size());
        (at.x - 200..at.x + room.width as i32 - 80).contains(x) && (at.y - 8..at.y + room.height as i32 - 80).contains(y)
    });
    if let Some((x, y)) = saved.position.filter(there) {
        // First the screen, which may have another scale.
        let _ = window.set_position(PhysicalPosition::new(x, y));
        return resize();
    }
    resize();
    let screen = app.get_webview_window("main").and_then(|w| w.current_monitor().ok().flatten()).or_else(|| window.primary_monitor().ok().flatten());
    if let (Some(screen), Ok(size)) = (screen, window.outer_size()) {
        let (area, gap) = (screen.work_area(), (24.0 * screen.scale_factor()) as i32);
        let far = |start: i32, room: u32, size: u32| (start + room as i32 - size as i32 - gap).max(start);
        let _ = window.set_position(PhysicalPosition::new(far(area.position.x, area.size.width, size.width), far(area.position.y, area.size.height, size.height)));
    }
}

fn remember(app: &AppHandle) {
    let (Some(window), Some(dir)) = (window(app), folder(app)) else { return };
    let views: Vec<_> = with(|s| s.tabs.iter().map(|t| (t.id, t.view.clone())).collect());
    // Many sites change their address without loading anything.
    for (id, view) in views {
        note_address(id, view.as_deref());
    }
    let plain = !window.is_minimized().unwrap_or(false) && !window.is_maximized().unwrap_or(false) && !window.is_fullscreen().unwrap_or(false);
    let saved = with(|s| Saved {
        tabs: s.tabs.iter().filter(|t| t.url.is_some()).map(|t| (t.url.clone(), t.title.clone())).collect(),
        front: s.tabs.iter().filter(|t| t.url.is_some()).position(|t| t.id == s.front).unwrap_or(0),
        floats: s.floats,
        position: window.outer_position().ok().filter(|_| plain).map(|p| (p.x, p.y)),
        size: window.inner_size().ok().filter(|_| plain).map(|p| p.to_logical::<f64>(window.scale_factor().unwrap_or(1.0))).map(|p| (p.width, p.height)),
        phone: s.chosen.clone(),
        shield: s.shield,
    });
    if let Ok(bytes) = serde_json::to_vec(&saved) {
        let _ = std::fs::create_dir_all(&dir);
        let _ = std::fs::write(dir.join("window.json"), bytes);
    }
}

fn note_address(id: u32, view: Option<&WebView>) {
    if let Some(url) = view.and_then(|v| v.url().ok()).and_then(|u| Url::parse(&u).ok()).filter(is_page) {
        with(|s| if let Some(tab) = s.tab(id) { tab.url = Some(url) });
    }
}

/// Puts the page below the bar, or over it while a video fills the window.
fn place(app: &AppHandle) {
    let Some(window) = window(app) else { return };
    let (view, full) = with(|s| (s.view(s.front), s.full));
    let Some(bounds) = room(&window, full) else { return };
    #[cfg(target_os = "linux")]
    if let Some(pages) = with(|s| s.pages.clone()) {
        use gtk::prelude::*;
        pages.set_margin_top(if full { 0 } else { HEIGHT as i32 });
        pages.set_visible(view.is_some());
    }
    if let Some(view) = view {
        let _ = view.set_bounds(bounds);
    }
}

fn room(window: &WebviewWindow, full: bool) -> Option<Rect> {
    let all = window.inner_size().ok()?.to_logical::<f64>(window.scale_factor().ok()?);
    let top = if full { 0.0 } else { HEIGHT };
    Some(Rect { position: LogicalPosition::new(0.0, top).into(), size: LogicalSize::new(all.width, (all.height - top).max(1.0)).into() })
}

/// Linux has no place for a web view at a point of the window, only boxes in boxes. So the bar
/// fills the window as it does elsewhere, and a box with the web sites lies over it.
#[cfg(target_os = "linux")]
fn lay_out(window: &WebviewWindow) {
    use gtk::prelude::*;
    let _ = window.with_webview(|bar| {
        let bar = bar.inner();
        let Some(all) = bar.parent().and_then(|p| p.downcast::<gtk::Box>().ok()) else { return };
        let (layers, pages) = (gtk::Overlay::new(), gtk::Box::new(gtk::Orientation::Vertical, 0));
        all.remove(&bar);
        layers.add(&bar);
        layers.add_overlay(&pages);
        all.pack_start(&layers, true, true, 0);
        layers.show();
        with(|s| s.pages = Some(pages));
    });
}

/// Puts a tab in view, and wakes it if it sleeps.
fn bring(app: &AppHandle, id: u32) {
    // Elsewhere the page ends that itself when it goes out of view.
    #[cfg(windows)]
    if with(|s| s.front != id) {
        leave_full_screen(app, with(|s| s.front));
    }
    let before = with(|s| std::mem::replace(&mut s.front, id));
    if before != id {
        rest(app, before);
        if let Some(view) = with(|s| s.view(before)) {
            let _ = view.set_visible(false);
        }
    }
    let sleeping = with(|s| s.tab(id).filter(|t| t.view.is_none()).and_then(|t| t.url.clone()));
    if let Some(url) = sleeping
        && let Err(e) = wake(app, id, url)
    {
        eprintln!("[Browser] {e}");
    }
    place(app);
    if let Some(view) = with(|s| s.view(id)) {
        keep_little(&view, false);
        let _ = view.set_visible(true);
        let _ = view.focus();
    }
    tell(app);
}

/// A tab went out of view.
fn rest(app: &AppHandle, id: u32) {
    if let Some(view) = with(|s| s.view(id)) {
        keep_little(&view, true);
        sleep_later(app, id);
    }
}

fn wake(app: &AppHandle, id: u32, url: Url) -> Result<(), String> {
    let window = window(app).ok_or("The window is gone")?;
    fit(id, &url);
    let mut context = with(|s| s.context.take()).unwrap_or_else(|| WebContext::new(folder(app)));
    let bounds = room(&window, false).ok_or("The window has no size")?;
    let downloads = app.path().download_dir().or_else(|_| app.path().home_dir()).ok();
    let builder = WebViewBuilder::new_with_web_context(&mut context)
        .with_bounds(bounds)
        // Camera and microphone are for the user to allow, where the system asks for that.
        .with_permission_handler(|_| PermissionResponse::Default)
        .with_hotkeys_zoom(true)
        .with_back_forward_navigation_gestures(true)
        // Windows waits for a click as a browser does. The others would stop the music after each song.
        .with_autoplay(cfg!(not(windows)))
        .with_navigation_handler(may_open)
        .with_document_title_changed_handler({
            let app = app.clone();
            move |title| later(&app, move |app| {
                let view = with(|s| {
                    let tab = s.tab(id)?;
                    tab.title = title.chars().take(120).collect();
                    tab.view.clone()
                });
                note_address(id, view.as_deref());
                tell(app);
            })
        })
        .with_on_page_load_handler({
            let app = app.clone();
            move |event, url| later(&app, move |app| {
                with(|s| if let Some(tab) = s.tab(id) {
                    tab.loading = matches!(event, PageLoadEvent::Started);
                    if tab.loading {
                        tab.came = tab.phone;
                    }
                    if let Some(url) = Url::parse(&url).ok().filter(is_page) {
                        tab.url = Some(url);
                    }
                });
                // A link has led to a site that needs its page for computers. No system can change that
                // before the page is asked for, so this one is loaded again; every other page stays
                // as it came. It is `reload`, because an address that a page has chosen must not look
                // like one that somebody has typed.
                if matches!(event, PageLoadEvent::Started)
                    && let Some(url) = with(|s| s.tab(id).and_then(|t| t.url.clone())).filter(is_for_computers)
                    && fit(id, &url)
                    && let Some(view) = with(|s| s.view(id))
                {
                    let _ = view.reload();
                }
                if matches!(event, PageLoadEvent::Started) {
                    watch_load(app, id);
                }
                tell(app);
            })
        })
        .with_download_started_handler({
            let app = app.clone();
            move |_, destination| {
                let Some(name) = destination.file_name().map(|n| n.to_string_lossy().into_owned()) else { return false };
                if let Some(dir) = &downloads {
                    *destination = unused(dir, &name);
                }
                later(&app, move |app| {
                    // The page that was there stays, whatever its site has asked for.
                    let stays = with(|s| {
                        let tab = s.tab(id)?;
                        tab.downloads += 1;
                        (std::mem::replace(&mut tab.phone, tab.came) != tab.came).then(|| (tab.view.clone(), tab.came))
                    });
                    if let Some((Some(view), phone)) = stays {
                        dress(&view, phone);
                        tell(app);
                    }
                });
                true
            }
        })
        .with_download_completed_handler({
            let app = app.clone();
            move |_, path, done| {
                let name = path.and_then(|p| Some(p.file_name()?.to_string_lossy().into_owned())).unwrap_or_default();
                later(&app, move |app| {
                    with(|s| {
                        s.said = if done { format!("saved {name}") } else { "failed".into() };
                        if let Some(tab) = s.tab(id) { tab.downloads = tab.downloads.saturating_sub(1) }
                    });
                    tell(app);
                    with(|s| s.said.clear());
                });
            }
        });
    #[cfg(not(target_os = "linux"))]
    let builder = builder.with_new_window_req_handler({
        let app = app.clone();
        move |url, _| {
            let url = Url::parse(&url).ok();
            #[cfg(windows)]
            {
                let (clicked, small) = new_window(id);
                if !clicked {
                    return wry::NewWindowResponse::Deny;
                }
                // The small window of a sign-in talks to the page that opened it. An empty one gets
                // its address from there.
                if url.as_ref().is_some_and(|u| u.as_str() == "about:blank" || (is_page(u) && small)) {
                    later(&app, move |_| with(|s| if let Some(tab) = s.tab(id) { tab.asked = Some(Instant::now()) }));
                    return wry::NewWindowResponse::Allow;
                }
            }
            if let Some(url) = url.filter(is_page) {
                later(&app, move |app| beside(app, id, url));
            }
            wry::NewWindowResponse::Deny
        }
    });
    #[cfg(windows)]
    let builder = {
        use wry::WebViewBuilderExtWindows;
        builder.with_additional_browser_args(ARGUMENTS)
    };
    #[cfg(target_os = "macos")]
    let builder = {
        use wry::WebViewBuilderExtDarwin;
        builder.with_data_store_identifier(*b"ROrchestratorWeb")
    };
    #[cfg(target_os = "linux")]
    let view = {
        use wry::WebViewBuilderExtUnix;
        let pages = with(|s| s.pages.clone()).ok_or("The window is gone")?;
        builder.build_gtk(&pages).map_err(|e| e.to_string())
    };
    #[cfg(not(target_os = "linux"))]
    let view = builder.build_as_child(&window).map_err(|e| e.to_string());
    with(|s| s.context = Some(context));
    let view = Rc::new(view?);
    follow(app, id, &view);
    // The tab may have been closed while its web view was made; then this one goes again.
    with(|s| if let Some(tab) = s.tab(id) { (tab.view, tab.loading) = (Some(view.clone()), true) });
    if with(|s| s.tab(id).is_some_and(|t| t.phone)) {
        dress(&view, true);
    }
    let _ = view.load_url(url.as_str());
    watch_load(app, id);
    Ok(())
}

fn is_narrow(app: &AppHandle) -> bool {
    window(app).and_then(|w| Some(w.inner_size().ok()?.to_logical::<f64>(w.scale_factor().ok()?).width < WIDE)).unwrap_or(false)
}

/// Before `url` opens in a tab: the page for phones, or the one for computers. Says whether that has
/// changed.
fn fit(id: u32, url: &Url) -> bool {
    let changed = with(|s| {
        let wants = s.wants(url);
        let tab = s.tab(id)?;
        let phone = wants.unwrap_or(tab.prefers);
        (std::mem::replace(&mut tab.phone, phone) != phone).then(|| (tab.view.clone(), phone))
    });
    if let Some((Some(view), phone)) = &changed {
        dress(view, *phone);
    }
    changed.is_some()
}

/// Scripts of trackers and ads take more memory and work than many a page itself. The web view of
/// Windows knows them. At this level some buttons to sign in with another site do nothing any more,
/// so it is for the user to choose. The bar and all tabs share one profile, and with it the level.
#[cfg(windows)]
fn guard(window: &WebviewWindow, on: bool) {
    use webview2_com::Microsoft::Web::WebView2::Win32::{
        COREWEBVIEW2_TRACKING_PREVENTION_LEVEL_BALANCED, COREWEBVIEW2_TRACKING_PREVENTION_LEVEL_STRICT, ICoreWebView2_13, ICoreWebView2Profile3,
    };
    use windows_core::Interface;
    let level = if on { COREWEBVIEW2_TRACKING_PREVENTION_LEVEL_STRICT } else { COREWEBVIEW2_TRACKING_PREVENTION_LEVEL_BALANCED };
    let _ = window.with_webview(move |bar| {
        // SAFETY: a plain setting, on the thread of the web view. An older one does not have it.
        let _ = unsafe {
            bar.controller().CoreWebView2().and_then(|v| v.cast::<ICoreWebView2_13>()).and_then(|v| v.Profile()).and_then(|p| p.cast::<ICoreWebView2Profile3>()).and_then(|p| p.SetPreferredTrackingPreventionLevel(level))
        };
    });
}

/// What the web view says it is, from the next page on. On Windows a page that has just started is
/// not the next one, whatever the documentation says.
#[cfg(windows)]
fn dress(view: &WebView, phone: bool) {
    use webview2_com::{Microsoft::Web::WebView2::Win32::ICoreWebView2Settings2, take_pwstr};
    use windows_core::{HSTRING, Interface, PWSTR};
    use wry::WebViewExtWindows;
    thread_local!(static OWN: RefCell<String> = RefCell::default());
    // SAFETY: plain settings of the web view, on its own thread. `take_pwstr` frees what it gave.
    let _ = unsafe {
        view.webview().Settings().and_then(|s| s.cast::<ICoreWebView2Settings2>()).and_then(|settings| {
            if OWN.with_borrow(String::is_empty) {
                let mut own = PWSTR::null();
                settings.UserAgent(&mut own)?;
                OWN.set(take_pwstr(own));
            }
            settings.SetUserAgent(&HSTRING::from(OWN.with_borrow(|own| if phone { for_phones(own) } else { own.clone() })))
        })
    };
}

/// The same engine in the same version, but on a phone.
#[cfg(any(windows, test))]
fn for_phones(own: &str) -> String {
    let (start, end) = (own.find('(').unwrap_or(0), own.find(')').unwrap_or(0));
    let system = own.get(start..=end).unwrap_or_default();
    own.replacen(system, "(Linux; Android 10; K)", 1).replace(" Safari/", " Mobile Safari/").replace(" Edg/", " EdgA/")
}

#[cfg(not(windows))]
const PHONE: &str = "Mozilla/5.0 (iPhone; CPU iPhone OS 18_7 like Mac OS X) AppleWebKit/605.1.15 (KHTML, like Gecko) Version/26.0 Mobile/15E148 Safari/604.1";

#[cfg(target_os = "linux")]
fn dress(view: &WebView, phone: bool) {
    use webkit2gtk::{SettingsExt, WebViewExt};
    use wry::WebViewExtUnix;
    if let Some(settings) = WebViewExt::settings(&view.webview()) {
        settings.set_user_agent(phone.then_some(PHONE));
    }
}

#[cfg(target_os = "macos")]
fn dress(view: &WebView, phone: bool) {
    use objc2_foundation::NSString;
    use wry::WebViewExtMacOS;
    let name = phone.then(|| NSString::from_str(PHONE));
    // SAFETY: a plain setting of the web view, on its own thread.
    unsafe { view.webview().setCustomUserAgent(name.as_deref()) };
}

/// A frame may hold what a page has made itself; a page is always one of a web site.
fn may_open(url: String) -> bool {
    Url::parse(&url).is_ok_and(|url| is_page(&url) || matches!(url.scheme(), "about" | "blob" | "data"))
}

/// A link that wants a tab of its own gets the free one. Without one it opens where it is, because
/// the other tab may be playing something. The page goes there itself: its address stays in the bar
/// until the new page is there, so that no page is shown under the address of another.
fn beside(app: &AppHandle, id: u32, url: Url) {
    let prefers = with(|s| s.tab(id).is_some_and(|t| t.prefers));
    if let Some(new) = with(|s| s.add()) {
        with(|s| if let Some(tab) = s.tab(new) { tab.prefers = prefers });
        go(app, new, url, false);
    } else if let (Some(view), Ok(url)) = (with(|s| s.view(id)), serde_json::to_string(url.as_str())) {
        let _ = view.evaluate_script(&format!("location.href={url}"));
    }
}

/// `fresh`: somebody has chosen the address, it is not a link in a page.
fn go(app: &AppHandle, id: u32, url: Url, fresh: bool) {
    if fresh {
        let narrow = is_narrow(app);
        with(|s| if let Some(tab) = s.tab(id) { tab.prefers = narrow });
    }
    fit(id, &url);
    let view = with(|s| {
        let tab = s.tab(id)?;
        // Another place in the same page is there at once: nothing says that it loads or has ended.
        let page = |url: &Url| { let mut url = url.clone(); url.set_fragment(None); url };
        let same = url.fragment().is_some() && tab.view.is_some() && tab.url.as_ref().is_some_and(|now| *now != url && page(now) == page(&url));
        if !same {
            (tab.title, tab.loading) = (String::new(), true);
        }
        tab.url = Some(url.clone());
        tab.view.clone()
    });
    if let Some(view) = view {
        let _ = view.load_url(url.as_str());
        watch_load(app, id);
    }
    bring(app, id);
}

/// Ends the web view of a tab that nobody came back to, once nothing is lost with it.
fn sleep_later(app: &AppHandle, id: u32) {
    let turn = with(|s| s.tab(id).map(|t| { t.left += 1; t.left }));
    let app = app.clone();
    spawn(async move {
        // Between two songs it is silent as well, so one answer is not enough.
        let mut silent = false;
        loop {
            tokio::time::sleep(if silent { Duration::from_secs(30) } else { AWAKE }).await;
            let away = move || with(|s| !s.is_in_view(id) && s.tab(id).is_some_and(|t| Some(t.left) == turn && t.view.is_some()));
            let (tell_it, told) = oneshot::channel();
            later(&app, move |_| if away() { ask_use(id, tell_it) });
            // Nobody answers: it is in view again, or gone.
            match tokio::time::timeout(Duration::from_secs(10), told).await {
                Ok(Err(_)) => return,
                Ok(Ok(false)) if silent => {}
                answer => {
                    silent = matches!(answer, Ok(Ok(false)));
                    continue;
                }
            }
            later(&app, move |app| {
                if away() {
                    leave_full_screen(app, id);
                    let view = with(|s| s.view(id));
                    note_address(id, view.as_deref());
                    drop(view);
                    let view = with(|s| s.tab(id).and_then(|t| { t.loading = false; t.view.take() }));
                    drop(view);
                    tell(app);
                }
            });
            return;
        }
    });
}

/// Answers whether the tab plays, loads or holds something.
fn ask_use(id: u32, answer: oneshot::Sender<bool>) {
    let Some((view, busy)) = with(|s| s.tab(id).and_then(|t| Some((t.view.clone()?, t.downloads > 0 || t.asked.is_some_and(|at| at.elapsed() < SIGN_IN))))) else { return };
    if busy || is_heard(&view) {
        let _ = answer.send(true);
        return;
    }
    let answer = Mutex::new(Some(answer));
    let _ = view.evaluate_script_with_callback(IN_USE, move |used| {
        if let Some(answer) = answer.lock().ok().and_then(|mut a| a.take()) {
            let _ = answer.send(used != "false");
        }
    });
}

#[cfg(windows)]
fn is_heard(view: &WebView) -> bool {
    use webview2_com::Microsoft::Web::WebView2::Win32::ICoreWebView2_8;
    use windows_core::Interface;
    use wry::WebViewExtWindows;
    let mut heard = Default::default();
    // SAFETY: a plain question to the web view, on its own thread. Its answer goes into `heard`.
    let asked = unsafe { view.webview().cast::<ICoreWebView2_8>().and_then(|v| v.IsDocumentPlayingAudio(&mut heard)) };
    asked.is_ok() && heard.as_bool()
}

#[cfg(target_os = "linux")]
fn is_heard(view: &WebView) -> bool {
    use webkit2gtk::WebViewExt;
    use wry::WebViewExtUnix;
    view.webview().is_playing_audio()
}

/// The page is asked itself, see [`IN_USE`].
#[cfg(target_os = "macos")]
fn is_heard(_: &WebView) -> bool {
    false
}

#[cfg(windows)]
fn keep_little(view: &WebView, little: bool) {
    use wry::{MemoryUsageLevel, WebViewExtWindows};
    let _ = view.set_memory_usage_level(if little { MemoryUsageLevel::Low } else { MemoryUsageLevel::Normal });
}

#[cfg(not(windows))]
fn keep_little(_: &WebView, _: bool) {}

/// A tab that goes while its video fills the window would leave the window like that.
fn leave_full_screen(app: &AppHandle, id: u32) {
    if with(|s| s.front == id && std::mem::take(&mut s.full))
        && let Some(window) = window(app)
    {
        let _ = window.set_fullscreen(false);
    }
}

/// What a page does by itself: a video that fills the screen, a new window, or its own end.
#[cfg(windows)]
fn follow(app: &AppHandle, id: u32, view: &WebView) {
    use webview2_com::{ContainsFullScreenElementChangedEventHandler, FocusChangedEventHandler, NewWindowRequestedEventHandler, WindowCloseRequestedEventHandler};
    use wry::WebViewExtWindows;
    // The video fills only its web view, so the window has to follow.
    let full = ContainsFullScreenElementChangedEventHandler::create(Box::new({
        let app = app.clone();
        move |view, _| {
            let mut full = Default::default();
            if let Some(view) = view {
                // SAFETY: a plain question to the web view that calls, on its own thread.
                unsafe { view.ContainsFullScreenElement(&mut full) }?;
            }
            let full = full.as_bool();
            later(&app, move |app| {
                with(|s| s.full = full);
                if let Some(window) = window(app) {
                    let _ = window.set_fullscreen(full);
                }
                place(app);
            });
            Ok(())
        }
    }));
    // `wry` does not hand this on. It answers a moment after all of these were called.
    NEW_WINDOWS.with_borrow_mut(|c| c.remove(&id));
    let new = NewWindowRequestedEventHandler::create(Box::new(move |_, asked| {
        let (mut clicked, mut whole) = (Default::default(), true.into());
        if let Some(asked) = asked {
            // SAFETY: plain questions about the event, while it is there.
            unsafe {
                asked.IsUserInitiated(&mut clicked)?;
                asked.WindowFeatures()?.ShouldDisplayToolbar(&mut whole)?;
            }
        }
        NEW_WINDOWS.with_borrow_mut(|c| c.entry(id).or_default().push_back((clicked.as_bool(), !whole.as_bool())));
        Ok(())
    }));
    let end = WindowCloseRequestedEventHandler::create(Box::new({
        let app = app.clone();
        move |_, _| {
            later(&app, move |app| close(app, id));
            Ok(())
        }
    }));
    // The window itself only hears of this from its bar.
    let hear = |f: fn(&AppHandle)| FocusChangedEventHandler::create(Box::new({
        let app = app.clone();
        move |_, _| {
            later(&app, f);
            Ok(())
        }
    }));
    let (came, left) = (hear(came_back), hear(went_away));
    let (view, controller, mut token) = (view.webview(), view.controller(), 0);
    // SAFETY: the handlers are kept by the web view for as long as that lives.
    let _ = unsafe { view.add_ContainsFullScreenElementChanged(&full, &mut token) };
    let _ = unsafe { view.add_NewWindowRequested(&new, &mut token) };
    let _ = unsafe { view.add_WindowCloseRequested(&end, &mut token) };
    let _ = unsafe { controller.add_GotFocus(&came, &mut token) };
    let _ = unsafe { controller.add_LostFocus(&left, &mut token) };
}

#[cfg(windows)]
thread_local! {
    /// Whether somebody has clicked for a new window and whether it is a small one, for each one of a
    /// tab that is still to be answered.
    static NEW_WINDOWS: RefCell<std::collections::HashMap<u32, std::collections::VecDeque<(bool, bool)>>> = RefCell::default();
}

#[cfg(windows)]
fn new_window(id: u32) -> (bool, bool) {
    NEW_WINDOWS.with_borrow_mut(|c| c.get_mut(&id)?.pop_front()).unwrap_or_default()
}

/// What a page does by itself: here it may not open a new window without a click.
#[cfg(target_os = "macos")]
fn follow(_: &AppHandle, _: u32, view: &WebView) {
    use wry::WebViewExtMacOS;
    // SAFETY: a plain setting of the web view, on its own thread.
    unsafe { view.webview().configuration().preferences().setJavaScriptCanOpenWindowsAutomatically(false) };
}

/// `wry` does not say here when a page could not be loaded.
#[cfg(target_os = "macos")]
fn watch_load(app: &AppHandle, id: u32) {
    use wry::WebViewExtMacOS;
    let app = app.clone();
    spawn(async move {
        loop {
            tokio::time::sleep(Duration::from_secs(2)).await;
            let (tell_it, told) = oneshot::channel();
            later(&app, move |app| {
                let Some(view) = with(|s| s.tab(id).filter(|t| t.loading).and_then(|t| t.view.clone())) else { return };
                // SAFETY: a plain question to the web view, on its own thread.
                if unsafe { view.webview().isLoading() } {
                    let _ = tell_it.send(());
                    return;
                }
                with(|s| if let Some(tab) = s.tab(id) { tab.loading = false });
                note_address(id, Some(&view));
                tell(app);
            });
            if told.await.is_err() {
                return;
            }
        }
    });
}

#[cfg(not(target_os = "macos"))]
fn watch_load(_: &AppHandle, _: u32) {}

/// The window of a sign-in, which talks to the page that opened it. There is one at most.
#[cfg(target_os = "linux")]
struct Small {
    window: gtk::Window,
    _view: WebView,
}

#[cfg(target_os = "linux")]
impl Drop for Small {
    fn drop(&mut self) {
        use gtk::prelude::*;
        // SAFETY: nobody else holds the window, and its calls back only do something later.
        unsafe { self.window.destroy() };
    }
}

/// What a page does by itself: a video that fills the screen, a new window, or its own end.
#[cfg(target_os = "linux")]
fn follow(app: &AppHandle, id: u32, view: &WebView) {
    use gtk::prelude::*;
    use webkit2gtk::{NavigationType, URIRequestExt, WebViewExt};
    use wry::WebViewExtUnix;
    let view = view.webview();
    let me = view.as_ptr() as usize;
    let full = |full: bool| {
        let app = app.clone();
        move |_: &webkit2gtk::WebView| {
            later(&app, move |app| {
                with(|s| s.full = full);
                place(app);
            });
            false
        }
    };
    view.connect_enter_fullscreen(full(true));
    view.connect_leave_fullscreen(full(false));
    // A page that ends itself takes its view along at once, before anybody else hears of it.
    view.connect_destroy({
        let app = app.clone();
        move |_| later(&app, move |app| {
            if with(|s| s.view(id)).is_some_and(|v| v.webview().as_ptr() as usize == me) {
                close(app, id);
            }
        })
    });
    let app = app.clone();
    // The system itself asks for a click before a page gets here.
    view.connect_create(move |opener, action| {
        if action.navigation_type() == NavigationType::Other {
            return open_small(&app, id, opener);
        }
        let url = Url::parse(&action.request()?.uri()?).ok().filter(is_page)?;
        later(&app, move |app| beside(app, id, url));
        None
    });
}

/// A script wants a window. Only once it is there does it say whether it is a small one; otherwise
/// its address goes into a tab, as soon as the script has given it one.
#[cfg(target_os = "linux")]
fn open_small(app: &AppHandle, id: u32, opener: &webkit2gtk::WebView) -> Option<gtk::Widget> {
    use gtk::prelude::*;
    use webkit2gtk::{WebViewExt, WindowPropertiesExt};
    use wry::{WebViewBuilderExtUnix, WebViewExtUnix};
    let window = gtk::Window::new(gtk::WindowType::Toplevel);
    window.set_transient_for(opener.toplevel().and_then(|w| w.downcast::<gtk::Window>().ok()).as_ref());
    let view = WebViewBuilder::new().with_related_view(opener.clone()).with_navigation_handler(may_open).build_gtk(&window).ok()?;
    let page = view.webview();
    let me = window.as_ptr() as usize;
    let end = {
        let app = app.clone();
        // By then there may be the next one.
        move || later(&app, move |_| drop(with(|s| s.small.take_if(|s| s.window.as_ptr() as usize == me))))
    };
    let opened_by = opener.toplevel().and_then(|w| w.downcast::<gtk::Window>().ok()).map(|w| w.size());
    let tab = Rc::new(std::cell::Cell::new(false));
    let look = {
        let (app, window, end, tab) = (app.clone(), window.clone(), end.clone(), tab.clone());
        move |page: &webkit2gtk::WebView| {
            let uri = page.uri().unwrap_or_default();
            // Whoever types a password here has to see where.
            window.set_title(&uri);
            if tab.get() && let Some(url) = Url::parse(&uri).ok().filter(is_page) {
                tab.set(false);
                page.stop_loading();
                later(&app, move |app| beside(app, id, url));
                end();
            }
        }
    };
    page.connect_ready_to_show({
        let (app, window, look) = (app.clone(), window.clone(), look.clone());
        move |page| {
            let Some(asked) = page.window_properties() else { return };
            let size = asked.geometry();
            // Without a size of its own it gets the one of the window that it comes from.
            if !asked.is_toolbar_visible() || (size.width() > 0 && opened_by != Some((size.width(), size.height()))) {
                window.set_default_size(size.width().clamp(360, 900), size.height().clamp(420, 900));
                window.show_all();
                later(&app, move |_| with(|s| if let Some(tab) = s.tab(id) { tab.asked = Some(Instant::now()) }));
            } else {
                tab.set(true);
                look(page);
            }
        }
    });
    page.connect_uri_notify(look);
    page.connect_destroy({
        let end = end.clone();
        move |_| end()
    });
    window.connect_delete_event(move |_, _| {
        end();
        gtk::glib::Propagation::Stop
    });
    let before = with(|s| s.small.replace(Small { window, _view: view }));
    drop(before);
    Some(page.upcast())
}

/// The bar draws what it is told.
fn tell(app: &AppHandle) {
    let Some(bar) = window(app) else { return };
    let front = with(|s| s.view(s.front));
    let can = |f: fn(&WebView) -> wry::Result<bool>| front.as_deref().is_some_and(|v| f(v).unwrap_or(true));
    let (back, forward) = (can(WebView::can_go_back), can(WebView::can_go_forward));
    let state = with(|s| {
        let tabs: Vec<_> = s.tabs.iter().map(|t| serde_json::json!({"id": t.id, "url": t.url, "title": t.title, "phone": t.phone, "loading": t.loading, "awake": t.view.is_some()})).collect();
        serde_json::json!({"tabs": tabs, "front": s.front, "most": MOST, "floats": s.floats, "shield": cfg!(windows).then_some(s.shield), "back": back, "forward": forward, "said": s.said, "look": s.look})
    });
    let _ = bar.eval(format!("window.draw && draw({state})"));
}

/// The orders of the bar. No other page can give one: see `capabilities/browser.json`; the label
/// is looked at as well.
#[tauri::command]
pub async fn browser(window: WebviewWindow, order: String, value: Option<String>) -> Result<(), String> {
    if window.label() != LABEL {
        return Err("Only for the bar of the browser".into());
    }
    later(window.app_handle(), move |app| obey(app, &order, value.as_deref().unwrap_or_default()));
    Ok(())
}

fn obey(app: &AppHandle, order: &str, value: &str) {
    let (front, id) = with(|s| (s.front, value.parse().ok().filter(|id| s.tab(*id).is_some())));
    let view = with(|s| s.view(front));
    match (order, view, id) {
        ("ready", ..) => tell(app),
        ("go", ..) => if let Some(url) = address(value) { go(app, front, url, true) },
        ("phone", Some(view), _) => {
            // While another page is on its way, the web view still says where it comes from.
            if with(|s| s.tab(front).is_some_and(|t| !t.loading)) {
                note_address(front, Some(&view));
            }
            let url = with(|s| {
                let tab = s.tab(front)?;
                let (mut url, phone) = (tab.url.clone()?, tab.phone);
                s.chosen.insert(site(&url), !phone);
                // Some sites send phones to an address of their own, but nobody back from there.
                if phone {
                    let _ = url.set_host(Some(&without(&url, &["m.", "mobile."])));
                }
                Some(url)
            });
            if let Some(url) = url {
                go(app, front, url, false);
            }
        }
        ("back", Some(view), _) => drop(view.go_back()),
        ("forward", Some(view), _) => drop(view.go_forward()),
        ("reload", Some(view), _) => drop(view.reload()),
        ("stop", Some(view), _) => {
            let _ = view.evaluate_script("window.stop()");
            // An address that never answers does not say either that it has ended.
            with(|s| if let Some(tab) = s.tab(front) { tab.loading = false });
            tell(app);
        }
        ("page", Some(view), _) => drop(view.focus()),
        ("outside", view, _) => {
            note_address(front, view.as_deref());
            if let Some(url) = with(|s| s.tab(front).and_then(|t| t.url.clone())) {
                open_outside(&url);
            }
        }
        ("tab", _, Some(id)) => bring(app, id),
        ("new", ..) => if let Some(id) = with(|s| s.add()) { bring(app, id) },
        ("close", _, Some(id)) => close(app, id),
        #[cfg(windows)]
        ("shield", ..) => {
            let on = with(|s| { s.shield = !s.shield; s.shield });
            if let Some(window) = window(app) {
                guard(&window, on);
            }
            tell(app);
        }
        ("float", ..) => {
            let floats = with(|s| { s.floats = !s.floats; s.floats });
            if let Some(window) = window(app) {
                let _ = window.set_always_on_top(floats);
            }
            tell(app);
        }
        _ => {}
    }
}

/// The last tab leaves an empty one behind.
fn close(app: &AppHandle, id: u32) {
    leave_full_screen(app, id);
    let (gone, front) = with(|s| {
        let at = s.tabs.iter().position(|t| t.id == id);
        let gone = at.map(|at| s.tabs.remove(at));
        if s.tabs.is_empty() {
            s.add();
        }
        (gone, if s.front == id { s.tabs[0].id } else { s.front })
    });
    drop(gone);
    bring(app, front);
}

/// Before the window closes or the program ends. Everything goes with it, so that all of the
/// memory comes back.
pub fn end(app: &AppHandle) {
    if with(|s| !s.tabs.is_empty()) {
        remember(app);
    }
    let gone = with(std::mem::take);
    drop(gone);
}

/// Somebody works in another window, mostly beside this one. A page in view goes on, but does not
/// need what it only keeps for speed. One that plays is left alone.
fn went_away(app: &AppHandle) {
    let now = Instant::now();
    with(|s| s.left = Some(now));
    let app = app.clone();
    spawn(async move {
        tokio::time::sleep(BESIDE).await;
        later(&app, move |app| {
            let beside = !is_in_front(app);
            let view = with(|s| if beside && s.left == Some(now) && !s.full { s.view(s.front) } else { None });
            if let Some(view) = view.filter(|v| !is_heard(v)) {
                keep_little(&view, true);
            }
        });
    });
}

/// Whoever goes from the bar into the page has not gone to another window, but it sounds like that.
#[cfg(windows)]
fn is_in_front(app: &AppHandle) -> bool {
    // SAFETY: a plain question to the system.
    let front = unsafe { windows::Win32::UI::WindowsAndMessaging::GetForegroundWindow() };
    window(app).and_then(|w| w.hwnd().ok()) == Some(front)
}

#[cfg(not(windows))]
fn is_in_front(app: &AppHandle) -> bool {
    window(app).is_some_and(|w| w.is_focused().unwrap_or(false))
}

fn came_back(_: &AppHandle) {
    let view = with(|s| {
        (s.left, s.away) = (None, false);
        if s.minimized { None } else { s.view(s.front) }
    });
    if let Some(view) = view {
        keep_little(&view, false);
    }
}

/// The window may have changed: its page follows, and sleeps when nobody can see it.
fn look_again(app: &AppHandle) {
    let Some(window) = window(app) else { return };
    let minimized = with(|s| s.away) || window.is_minimized().unwrap_or(false);
    let (before, front) = with(|s| (std::mem::replace(&mut s.minimized, minimized), s.front));
    match (before, minimized) {
        (false, true) => {
            rest(app, front);
            // Elsewhere the system tells the page that nobody sees it.
            #[cfg(windows)]
            if let Some(view) = with(|s| s.view(front)) {
                let _ = view.set_visible(false);
            }
        }
        (true, false) => bring(app, front),
        (_, false) => place(app),
        _ => {}
    }
}

pub fn on_event(window: &Window, event: &WindowEvent) {
    let app = window.app_handle();
    match event {
        WindowEvent::CloseRequested { .. } => end(app),
        WindowEvent::Resized(_) | WindowEvent::ScaleFactorChanged { .. } => later(app, look_again),
        WindowEvent::Focused(front) => {
            let front = *front;
            later(app, move |app| {
                if front { came_back(app) } else { went_away(app) }
                look_again(app);
            });
        }
        // Lists that a page has opened belong to a place on the screen.
        #[cfg(windows)]
        WindowEvent::Moved(_) => {
            use wry::WebViewExtWindows;
            if let Some(view) = with(|s| s.view(s.front)) {
                // SAFETY: a plain call to the web view, on its own thread.
                let _ = unsafe { view.controller().NotifyParentWindowPositionChanged() };
            }
        }
        _ => {}
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn addresses_and_words() {
        let went = |text: &str| address(text).map(String::from).unwrap_or_default();
        assert_eq!(went(" music.youtube.com "), "https://music.youtube.com/");
        assert_eq!(went("localhost:5173/x"), "http://localhost:5173/x");
        assert_eq!(went("127.0.0.1:8080"), "http://127.0.0.1:8080/");
        assert_eq!(went("https://example.com/a?b=c"), "https://example.com/a?b=c");
        assert_eq!(went("lagu santai & hujan"), format!("{SEARCH}?q=lagu+santai+%26+hujan"));
        assert_eq!(went("3.14"), format!("{SEARCH}?q=3.14"));
        // Neither files nor scripts nor other programs: these are words like any other.
        for text in ["file:///etc/passwd", "javascript:alert(1)", "ms-settings:privacy", "http://tauri.localhost/", "tauri://localhost", "http://ipc.localhost/x"] {
            assert!(went(text).starts_with(SEARCH), "{text}");
        }
        assert_eq!(went("  "), "");
    }

    #[test]
    fn pages_for_phones() {
        let mut state = State::default();
        let wants = |state: &State, url: &str| state.wants(&Url::parse(url).unwrap());
        for url in ["https://music.youtube.com/", "https://m.youtube.com/watch?v=1", "https://open.spotify.com/", "https://youtu.be/1", "https://accounts.google.com/", "https://web.whatsapp.com/", "http://localhost:5173/", "http://192.168.1.4/"] {
            assert_eq!(wants(&state, url), Some(false), "{url}");
        }
        for url in ["https://www.instagram.com/", "https://www.google.com/", "https://notyoutube.com/", "https://youtube.com.example/"] {
            assert_eq!(wants(&state, url), None, "{url}");
        }
        state.chosen.insert(site(&Url::parse("https://www.youtube.com/").unwrap()), true);
        assert_eq!(wants(&state, "https://m.youtube.com/"), Some(true));
        assert_eq!(wants(&state, "https://music.youtube.com/"), Some(false));
        for (url, name) in [("https://www.example.com/", "example.com"), ("https://m.example.com/", "example.com"), ("https://www.mobile.de/", "mobile.de"), ("https://mobile.de/", "mobile.de")] {
            assert_eq!(site(&Url::parse(url).unwrap()), name);
        }
        assert_eq!(
            for_phones("Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/152.0.0.0 Safari/537.36 Edg/152.0.0.0"),
            "Mozilla/5.0 (Linux; Android 10; K) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/152.0.0.0 Mobile Safari/537.36 EdgA/152.0.0.0"
        );
    }

    #[test]
    fn two_tabs_are_the_most() {
        let mut state = State::default();
        assert_eq!([state.add(), state.add(), state.add()], [Some(1), Some(2), None]);
        state.tabs.remove(0);
        assert_eq!(state.add(), Some(3));
    }
}
