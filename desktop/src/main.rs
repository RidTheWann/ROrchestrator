//! ROrchestrator as a desktop program: the server runs inside it and the dashboard
//! is its window. Closing the window leaves the server running in the tray. A window that
//! stays closed is given up after a while, because its web view takes far more memory than
//! the server; the next one opens where the last one was.

#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod browser;

use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;
use tauri::async_runtime::{JoinHandle, block_on, spawn};
use tauri::menu::{CheckMenuItem, Menu, MenuItem};
use tauri_plugin_autostart::ManagerExt;
use tauri::tray::TrayIconBuilder;
use tauri::webview::{DownloadEvent, NewWindowResponse, WebviewWindowBuilder};
use tauri::{AppHandle, Manager, RunEvent, Url, WebviewUrl, WindowEvent};
use rorchestrator_server::update::Next;
use tauri_plugin_dialog::DialogExt;
use tokio::net::TcpStream;
use tokio::sync::oneshot;

/// Sign-in pages of providers send the browser back to this port.
const PORT: u16 = 20128;
const ORIGIN: &str = "http://localhost:20128";
/// How long a closed window is kept, so that a quick look brings it back at once.
const KEEP: Duration = Duration::from_secs(180);

/// Stops the server, and ends when it has stopped.
struct Server(Mutex<Option<(oneshot::Sender<()>, JoinHandle<()>)>>);

/// What is started when everything has ended: the installer of an update, or the new program.
#[derive(Default)]
struct After(Mutex<Option<Next>>);

/// Where the window was when it was closed, and how often it was: an older timer does nothing.
#[derive(Default)]
struct Closed(Mutex<(Option<Url>, u64)>);

fn main() {
    tracing_subscriber::fmt().with_writer(rorchestrator_server::console_log::TeeWriter).init();
    let app = tauri::Builder::default()
        .plugin(tauri_plugin_single_instance::init(|app, _, _| show(app)))
        .plugin(tauri_plugin_autostart::Builder::new().app_name("ROrchestrator").arg("--tray").build())
        .plugin(tauri_plugin_dialog::init())
        .invoke_handler(tauri::generate_handler![browser::browser])
        .setup(|app| {
            tray(app.handle())?;
            let handle = app.handle().clone();
            let _ = rorchestrator_server::ON_CALLBACK.set(Box::new(move |query| {
                if let Ok(mut url) = Url::parse(&format!("{ORIGIN}/callback")) {
                    url.set_query(Some(query));
                    go(&handle, url);
                }
            }));
            let handle = app.handle().clone();
            let _ = rorchestrator_server::ON_BROWSER.set(Box::new(move |look| {
                browser::toggle(&handle, serde_json::from_str(look).unwrap_or_default());
            }));
            app.manage(After::default());
            let handle = app.handle().clone();
            let _ = rorchestrator_server::update::ON_UPDATE.set(Box::new(move |next| {
                if let Ok(mut after) = handle.state::<After>().0.lock() {
                    *after = Some(next);
                }
                handle.exit(0);
            }));
            app.manage(Closed::default());
            let (stop, stopped) = oneshot::channel();
            let server = spawn(run_server(app.handle().clone(), stopped));
            app.manage(Server(Mutex::new(Some((stop, server)))));
            Ok(())
        })
        .on_window_event(|window, event| {
            if window.label() == browser::LABEL {
                return browser::on_event(window, event);
            }
            match event {
                WindowEvent::CloseRequested { api, .. } => {
                    api.prevent_close();
                    let _ = window.hide();
                    give_up_later(window.app_handle());
                }
                WindowEvent::Focused(focused) => {
                    if let Some(window) = window.app_handle().get_webview_window(window.label()) {
                        keep_little(&window, !focused);
                    }
                }
                _ => {}
            }
        })
        .build(tauri::generate_context!())
        .expect("the program is packaged wrongly");
    app.run(|app, event| match event {
        // Without a window the server goes on; only Quit ends it.
        RunEvent::ExitRequested { code: None, api, .. } => api.prevent_exit(),
        #[cfg(target_os = "macos")]
        RunEvent::Reopen { .. } => show(app),
        RunEvent::Exit => {
            browser::end(app);
            let running = app.state::<Server>().0.lock().ok().and_then(|mut s| s.take());
            if let Some((stop, server)) = running {
                let _ = stop.send(());
                let _ = block_on(server);
            }
            // The database is closed and the port is free now.
            if let Some(next) = app.state::<After>().0.lock().ok().and_then(|mut n| n.take()) {
                start_after(&next);
            }
        }
        _ => {}
    });
}

/// Starts what takes the place of this program. The arguments are those that the update of Tauri
/// gives to its installers: no questions, and the program opens again.
fn start_after(next: &Next) {
    use std::process::{Command, Stdio};
    let mut command = match next {
        Next::Installer(file) => {
            let mut c = Command::new(file);
            c.args(["/P", "/R", "/UPDATE"]);
            c
        }
        Next::Package(file) => {
            // By its full path, so that no other program of this name is started.
            let system = std::env::var_os("SystemRoot").map_or_else(|| PathBuf::from("C:\\Windows"), PathBuf::from);
            let mut c = Command::new(system.join("System32").join("msiexec.exe"));
            c.arg("/i").arg(file).args(["/passive", "/promptrestart", "AUTOLAUNCHAPP=True"]);
            c
        }
        // Only one ROrchestrator can run, so the new one waits until this one is gone.
        Next::Program(file) => {
            let mut c = Command::new("/bin/sh");
            c.args(["-c", "while kill -0 \"$1\" 2>/dev/null; do sleep 0.2; done; exec \"$2\"", "sh"]);
            c.arg(std::process::id().to_string()).arg(file);
            // What the old AppImage has set would lead into its folder, which is gone then.
            for name in ["APPDIR", "APPIMAGE", "ARGV0", "OWD"] {
                c.env_remove(name);
            }
            c
        }
    };
    if let Err(e) = command.stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null()).spawn() {
        eprintln!("The update does not start: {e}");
    }
}

async fn run_server(app: AppHandle, stopped: oneshot::Receiver<()>) {
    if TcpStream::connect(("127.0.0.1", PORT)).await.is_ok() {
        return fail(&app, &format!("Port {PORT} is in use. Close the other ROrchestrator, or the program that uses it, and start again."));
    }
    // Started for the tray only: no window until somebody asks for one.
    let hidden = std::env::args().any(|s| s == "--tray");
    let first = app.clone();
    let window = spawn(async move {
        while TcpStream::connect(("127.0.0.1", PORT)).await.is_err() {
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        if !hidden {
            open_window(&first, page("/dashboard/agent"));
        }
    });
    let exiting = std::sync::Arc::new(AtomicBool::new(false));
    let tray_exit = exiting.clone();
    let stop = async move {
        let _ = stopped.await;
        tray_exit.store(true, Ordering::Release);
    };
    if let Err(e) = rorchestrator_server::serve("127.0.0.1", PORT, stop).await {
        window.abort();
        fail(&app, &e);
    } else if !exiting.load(Ordering::Acquire) {
        app.exit(0);
    }
}

fn page(path: &str) -> Url {
    format!("{ORIGIN}{path}").parse().expect("a fixed address")
}

/// Frees the web view of a window that nobody came back to.
fn give_up_later(app: &AppHandle) {
    let turn = {
        let state = app.state::<Closed>();
        let Ok(mut closed) = state.0.lock() else { return };
        closed.0 = app.get_webview_window("main").and_then(|w| w.url().ok());
        closed.1 += 1;
        closed.1
    };
    let app = app.clone();
    spawn(async move {
        tokio::time::sleep(KEEP).await;
        let same = app.state::<Closed>().0.lock().is_ok_and(|closed| closed.1 == turn);
        if let Some(window) = app.get_webview_window("main")
            && same
            && !window.is_visible().unwrap_or(true)
        {
            let _ = window.destroy();
            give_back();
        }
    });
}

/// How the web view of Windows is started. It is made for a browser full of tabs; one page of
/// our own needs neither a process for the network and one for graphics, nor services for
/// translations, sync or casting. The dashboard moves rarely and in small places, which the
/// processor draws with less effort than it takes to keep a graphics card ready. Who chooses the
/// effect Full glass gets the card, from the next time the window opens.
#[cfg(windows)]
fn web_view_arguments() -> String {
    let mut arguments = String::from(concat!(
        // The first three are what tauri sets itself.
        "--disable-features=msWebOOUI,msPdfOOUI,msSmartScreenProtection,Translate,OptimizationHints,MediaRouter,",
        "SpareRendererForSitePerProcess --enable-features=NetworkServiceInProcess2 --in-process-gpu ",
        "--renderer-process-limit=1 --disable-background-networking --disable-component-update --disable-sync ",
        "--disable-extensions --no-pings --autoplay-policy=no-user-gesture-required",
    ));
    if !rorchestrator_server::wants_graphics() {
        arguments += " --disable-gpu";
    }
    arguments
}

/// Whether the web view keeps things for speed, or as little as it can: while somebody works in
/// another window.
#[cfg(windows)]
fn keep_little(window: &tauri::WebviewWindow, little: bool) {
    use webview2_com::Microsoft::Web::WebView2::Win32::{
        COREWEBVIEW2_MEMORY_USAGE_TARGET_LEVEL_LOW, COREWEBVIEW2_MEMORY_USAGE_TARGET_LEVEL_NORMAL, ICoreWebView2_19,
    };
    use windows_core::Interface;
    let level = if little { COREWEBVIEW2_MEMORY_USAGE_TARGET_LEVEL_LOW } else { COREWEBVIEW2_MEMORY_USAGE_TARGET_LEVEL_NORMAL };
    let _ = window.with_webview(move |view| {
        // SAFETY: tauri runs this on the thread of the window, where the web view lives. An older
        // web view does not have the interface; then nothing happens.
        unsafe {
            if let Ok(view) = view.controller().CoreWebView2().and_then(|v| v.cast::<ICoreWebView2_19>()) {
                let _ = view.SetMemoryUsageTargetLevel(level);
            }
        }
    });
}

/// Lets Windows use the memory of the server that is not touched any more, as it does itself for
/// a window that is minimized. What is needed again comes back by itself.
#[cfg(windows)]
fn give_back() {
    use windows::Win32::System::Threading::{GetCurrentProcess, SetProcessWorkingSetSize};
    // SAFETY: the handle is that of this process, and the two values are the documented request.
    let _ = unsafe { SetProcessWorkingSetSize(GetCurrentProcess(), usize::MAX, usize::MAX) };
}

#[cfg(not(windows))]
fn keep_little(_: &tauri::WebviewWindow, _: bool) {}
#[cfg(not(windows))]
fn give_back() {}

fn open_window(app: &AppHandle, url: Url) {
    let downloads = app.path().download_dir().or_else(|_| app.path().home_dir()).ok();
    let first_load = AtomicBool::new(true);
    let sso = AtomicBool::new(false);
    let builder = WebviewWindowBuilder::new(app, "main", WebviewUrl::External(url))
        .title("ROrchestrator")
        // The page shows the frame of a program instead of that of a web site (ui/first.js).
        // This is for the looks only: any page can say so, and the server never asks.
        .initialization_script("if (location.origin === 'http://localhost:20128') window.roWindow = true;")
        .visible(false)
        .on_page_load(move |window, payload| {
            if payload.event() == tauri::webview::PageLoadEvent::Finished {
                if first_load.swap(false, Ordering::AcqRel) {
                    let _ = window.show();
                }
                // Loading leaves the most behind. Its scripts go on for a moment.
                spawn(async move {
                    tokio::time::sleep(Duration::from_secs(3)).await;
                    keep_little(&window, true);
                    give_back();
                    keep_little(&window, !window.is_focused().unwrap_or(false));
                });
            }
        })
        .inner_size(1280.0, 800.0)
        .min_inner_size(380.0, 500.0)
        // Files that are dropped belong to the page: Agent Chat attaches them.
        .disable_drag_drop_handler()
        // Other sites open in the system browser: the user's sign-ins are
        // there, and an address bar that shows who asks for a password.
        .on_new_window(|url, _| {
            open_outside(&url);
            NewWindowResponse::Deny
        })
        .on_navigation(move |url| {
            // Keep SSO redirects in the cookie jar that requested the state.
            // A return to the dashboard ends this exception immediately.
            if url.origin().ascii_serialization() == ORIGIN {
                sso.store(matches!(url.path(), "/api/auth/oidc/start" | "/api/auth/saml/start"), Ordering::Release);
                return true;
            }
            if url.scheme() == "https" && sso.load(Ordering::Acquire) {
                return true;
            }
            open_outside(url);
            false
        })
        .on_download(move |_, event| {
            if let (DownloadEvent::Requested { destination, .. }, Some(dir)) = (event, &downloads)
                && let Some(name) = destination.file_name().map(|n| n.to_owned())
            {
                *destination = unused(dir, &name.to_string_lossy());
            }
            true
        });
    #[cfg(windows)]
    let builder = builder.additional_browser_args(&web_view_arguments());
    match builder.build() {
        Ok(_window) => {
            #[cfg(target_os = "linux")]
            allow_microphone(&_window);
        }
        Err(e) => fail(app, &format!("Cannot open the window: {e}")),
    }
}

/// Windows asks the user itself. The web view of Linux has no question of its own and refuses, so
/// the dashboard, which only listens after a click and shows it, may have the microphone. Nobody
/// gets the camera, and the pages of the small browser get neither.
#[cfg(target_os = "linux")]
fn allow_microphone(window: &tauri::WebviewWindow) {
    use gtk::glib::object::Cast;
    use webkit2gtk::{PermissionRequestExt, SettingsExt, UserMediaPermissionRequest, UserMediaPermissionRequestExt, WebViewExt};
    let _ = window.with_webview(|view| {
        let view = view.inner();
        if let Some(settings) = WebViewExt::settings(&view) {
            settings.set_enable_media_stream(true);
        }
        view.connect_permission_request(|view, asked| {
            let Some(media) = asked.downcast_ref::<UserMediaPermissionRequest>() else { return false };
            let own = view.uri().and_then(|u| Url::parse(&u).ok()).is_some_and(|u| u.origin().ascii_serialization() == ORIGIN);
            if own && media.is_for_audio_device() && !media.is_for_video_device() { media.allow() } else { media.deny() }
            true
        });
    });
}

/// `name` in `dir`, with a number in front if there already is such a file.
fn unused(dir: &Path, name: &str) -> PathBuf {
    let mut path = dir.join(name);
    let mut n = 1;
    while path.exists() {
        path = dir.join(format!("{n}-{name}"));
        n += 1;
    }
    path
}

fn open_outside(url: &Url) {
    if matches!(url.scheme(), "http" | "https") {
        let _ = tauri_plugin_opener::open_url(url.as_str(), None::<&str>);
    }
}

fn show(app: &AppHandle) {
    if let Some(window) = app.get_webview_window("main") {
        let _ = window.show();
        let _ = window.unminimize();
        let _ = window.set_focus();
        return;
    }
    let last = app.state::<Closed>().0.lock().ok().and_then(|closed| closed.0.clone());
    open_window(app, last.unwrap_or_else(|| page("/dashboard/agent")));
}

/// Shows `url` in the window, which may have to be opened for it.
fn go(app: &AppHandle, url: Url) {
    match app.get_webview_window("main") {
        Some(window) => {
            let _ = window.navigate(url);
            show(app);
        }
        None => open_window(app, url),
    }
}

fn tray(app: &AppHandle) -> tauri::Result<()> {
    let open = MenuItem::with_id(app, "open", "Open ROrchestrator", true, None::<&str>)?;
    let agent = MenuItem::with_id(app, "agent", "Agent Chat", true, None::<&str>)?;
    let enabled = app.autolaunch().is_enabled();
    let startup = CheckMenuItem::with_id(app, "startup", "Start at login", enabled.is_ok(), enabled.unwrap_or(false), None::<&str>)?;
    let quit = MenuItem::with_id(app, "quit", "Quit", true, None::<&str>)?;
    let tray = TrayIconBuilder::new()
        .tooltip("ROrchestrator")
        .menu(&Menu::with_items(app, &[&open, &agent, &startup, &quit])?)
        .on_menu_event(move |app, event| match event.id().as_ref() {
            "open" => show(app),
            "startup" => {
                let manager = app.autolaunch();
                let changed = manager.is_enabled().and_then(|on| {
                    if on { manager.disable() } else { manager.enable() }
                });
                match manager.is_enabled() {
                    Ok(on) => { let _ = startup.set_checked(on); }
                    Err(_) => { let _ = startup.set_enabled(false); }
                }
                if let Err(error) = changed {
                    app.dialog().message(error.to_string()).title("Could not change startup settings").show(|_| {});
                }
            }
            "agent" => {
                // Use the authenticated dashboard in the existing webview.
                // The server handles expired sessions and login redirects.
                go(app, page("/dashboard/agent"));
            }
            "quit" => app.exit(0),
            _ => {}
        });
    match app.default_window_icon() {
        Some(icon) => tray.icon(icon.clone()),
        None => tray,
    }
    .build(app)?;
    Ok(())
}

fn fail(app: &AppHandle, message: &str) {
    eprintln!("{message}");
    let handle = app.clone();
    app.dialog().message(message).title("ROrchestrator cannot start").show(move |_| handle.exit(1));
}
