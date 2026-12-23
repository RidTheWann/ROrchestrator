//! ROrchestrator as a desktop program: the server runs inside it and the dashboard
//! is its window. Closing the window leaves the server running in the tray.

#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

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
use tauri_plugin_dialog::DialogExt;
use tokio::net::TcpStream;
use tokio::sync::oneshot;

/// Sign-in pages of providers send the browser back to this port.
const PORT: u16 = 20128;
const ORIGIN: &str = "http://localhost:20128";

/// Stops the server, and ends when it has stopped.
struct Server(Mutex<Option<(oneshot::Sender<()>, JoinHandle<()>)>>);

fn main() {
    tracing_subscriber::fmt().with_writer(rorchestrator_server::console_log::TeeWriter).init();
    let app = tauri::Builder::default()
        .plugin(tauri_plugin_single_instance::init(|app, _, _| show(app)))
        .plugin(tauri_plugin_autostart::Builder::new().app_name("ROrchestrator").arg("--tray").build())
        .plugin(tauri_plugin_dialog::init())
        .setup(|app| {
            tray(app.handle())?;
            let handle = app.handle().clone();
            let _ = rorchestrator_server::ON_CALLBACK.set(Box::new(move |query| {
                if let Some(window) = handle.get_webview_window("main")
                    && let Ok(mut url) = Url::parse(&format!("{ORIGIN}/callback"))
                {
                    url.set_query(Some(query));
                    let _ = window.navigate(url);
                    show(&handle);
                }
            }));
            let (stop, stopped) = oneshot::channel();
            let server = spawn(run_server(app.handle().clone(), stopped));
            app.manage(Server(Mutex::new(Some((stop, server)))));
            Ok(())
        })
        .on_window_event(|window, event| {
            if let WindowEvent::CloseRequested { api, .. } = event {
                api.prevent_close();
                let _ = window.hide();
            }
        })
        .build(tauri::generate_context!())
        .expect("the program is packaged wrongly");
    app.run(|app, event| match event {
        #[cfg(target_os = "macos")]
        RunEvent::Reopen { .. } => show(app),
        RunEvent::Exit => {
            let running = app.state::<Server>().0.lock().ok().and_then(|mut s| s.take());
            if let Some((stop, server)) = running {
                let _ = stop.send(());
                let _ = block_on(server);
            }
        }
        _ => {}
    });
}

async fn run_server(app: AppHandle, stopped: oneshot::Receiver<()>) {
    if TcpStream::connect(("127.0.0.1", PORT)).await.is_ok() {
        return fail(&app, &format!("Port {PORT} is in use. Close the other ROrchestrator, or the program that uses it, and start again."));
    }
    let window = spawn(open_window(app.clone()));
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

/// Opens the window once the server answers.
async fn open_window(app: AppHandle) {
    while TcpStream::connect(("127.0.0.1", PORT)).await.is_err() {
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    let url: Url = format!("{ORIGIN}/dashboard/agent").parse().expect("a fixed address");
    let downloads = app.path().download_dir().or_else(|_| app.path().home_dir()).ok();
    let first_load = AtomicBool::new(!std::env::args().any(|s| s == "--tray"));
    let sso = AtomicBool::new(false);
    let window = WebviewWindowBuilder::new(&app, "main", WebviewUrl::External(url))
        .title("ROrchestrator")
        .visible(false)
        .on_page_load(move |window, payload| {
            if payload.event() == tauri::webview::PageLoadEvent::Finished
                && first_load.swap(false, Ordering::AcqRel)
            {
                let _ = window.show();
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
        })
        .build();
    if let Err(e) = window {
        fail(&app, &format!("Cannot open the window: {e}"));
    }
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
                if let Some(window) = app.get_webview_window("main") {
                    let url = format!("{ORIGIN}/dashboard/agent").parse().expect("fixed address");
                    let _ = window.navigate(url);
                    show(app);
                }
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
