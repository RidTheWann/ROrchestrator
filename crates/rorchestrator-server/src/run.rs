//! Start-up and shutdown (`custom-server.js`, Next's standalone `server.js`).

use axum::serve::ListenerExt;
use futures_util::FutureExt;
use std::net::SocketAddr;
use std::time::Duration;

pub(crate) static LISTEN_PORT: std::sync::atomic::AtomicU16 = std::sync::atomic::AtomicU16::new(0);

/// A dashboard shutdown follows the same path as Ctrl-C on every platform.
pub(crate) static SHUTDOWN: tokio::sync::Notify = tokio::sync::Notify::const_new();

/// For somebody who only sees that the program ends.
fn cannot_listen(host: &str, port: u16, e: &std::io::Error) -> String {
    use std::io::ErrorKind::{AddrInUse, PermissionDenied};
    let other = format!("choose another port, for example with --port {}", if port == u16::MAX { port - 1 } else { port + 1 });
    match e.kind() {
        AddrInUse => format!(
            "Port {port} is already in use. ROrchestrator may be running already: open http://localhost:{port}/dashboard to see. Otherwise close the program that uses the port, or {other}."
        ),
        PermissionDenied => format!("Another program or a rule of this computer keeps ROrchestrator from using port {port}. To start it anyway, {other}."),
        _ => format!("ROrchestrator cannot listen on {host}, port {port}: {e}. Check the address after --host, or leave it out."),
    }
}

/// On Windows two programs can have the same port, one for all addresses and one for this
/// computer only. The requests then go to just one of them.
async fn is_taken(host: &str, port: u16) -> bool {
    let here = matches!(host, "0.0.0.0" | "::" | "127.0.0.1" | "::1" | "localhost");
    let answer = async || tokio::net::TcpStream::connect(("127.0.0.1", port)).await.is_ok();
    cfg!(windows) && here && tokio::time::timeout(Duration::from_millis(150), answer()).await == Ok(true)
}

/// Runs the gateway, scheduler and dashboard until shutdown.
pub async fn serve(
    host: &str,
    port: u16,
    stop: impl Future<Output = ()> + Send + 'static,
) -> Result<(), String> {
    if is_taken(host, port).await {
        return Err(cannot_listen(host, port, &std::io::ErrorKind::AddrInUse.into()));
    }
    let dir = rorchestrator_db::data_dir::from_env()
        .and_then(std::path::absolute)
        .map_err(|e| format!("The folder in DATA_DIR cannot be used: {e}"))?;
    rorchestrator_db::init(&dir).map_err(|e| {
        format!(
            "ROrchestrator cannot open its database in {}: {e}. Check that you may write to this folder and that no other program uses the database. Older copies of it are in db{}backups.",
            dir.display(),
            std::path::MAIN_SEPARATOR
        )
    })?;
    rorchestrator_db::catalog::install_catalog_source();

    let listener = tokio::net::TcpListener::bind((host, port))
        .await
        .map_err(|e| cannot_listen(host, port, &e))?;
    LISTEN_PORT.store(port, std::sync::atomic::Ordering::Release);
    tracing::info!("rorchestrator listening on http://{host}:{port}");

    crate::jobs::start();
    crate::api::system::start(port);
    crate::mitm::recover();
    let listener = listener.tap_io(|tcp| {
        let _ = tcp.set_nodelay(true);
    });
    let app = crate::app().into_make_service_with_connect_info::<SocketAddr>();
    let stop = async move {
        tokio::select! {
            () = stop => {}
            () = SHUTDOWN.notified() => {}
        }
        crate::api::system::stop();
        crate::mitm::close().await;
    }.shared();
    let serve = axum::serve(listener, app).with_graceful_shutdown(stop.clone());
    let served = tokio::select! {
        r = serve => r.map_err(|e| e.to_string()),
        // Open streams get a moment to finish; they must not block the exit.
        () = async { stop.await; tokio::time::sleep(Duration::from_secs(5)).await } => Ok(()),
    };
    let _ = tokio::time::timeout(Duration::from_secs(15), rorchestrator_exec::token_refresh::finish_running()).await;
    rorchestrator_exec::browser::shutdown().await;
    rorchestrator_db::close();
    served
}

#[test]
fn a_port_in_use_is_explained() {
    let taken = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let port = taken.local_addr().unwrap().port();
    let e = std::net::TcpListener::bind(("127.0.0.1", port)).unwrap_err();
    let text = cannot_listen("127.0.0.1", port, &e);
    assert!(text.contains(&format!("Port {port} is already in use")) && text.contains("--port"), "{text}");
}
