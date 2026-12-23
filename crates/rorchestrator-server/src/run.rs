//! Start-up and shutdown (`custom-server.js`, Next's standalone `server.js`).

use axum::serve::ListenerExt;
use futures_util::FutureExt;
use std::net::SocketAddr;
use std::time::Duration;

pub(crate) static LISTEN_PORT: std::sync::atomic::AtomicU16 = std::sync::atomic::AtomicU16::new(0);

/// A dashboard shutdown follows the same path as Ctrl-C on every platform.
pub(crate) static SHUTDOWN: tokio::sync::Notify = tokio::sync::Notify::const_new();

/// Runs the gateway, scheduler and dashboard until shutdown.
pub async fn serve(
    host: &str,
    port: u16,
    stop: impl Future<Output = ()> + Send + 'static,
) -> Result<(), String> {
    let dir = rorchestrator_db::data_dir::from_env()
        .and_then(std::path::absolute)
        .map_err(|e| format!("DATA_DIR: {e}"))?;
    rorchestrator_db::init(&dir).map_err(|e| format!("database: {e}"))?;
    rorchestrator_db::catalog::install_catalog_source();

    let listener = tokio::net::TcpListener::bind((host, port))
        .await
        .map_err(|e| format!("cannot listen on {host}:{port}: {e}"))?;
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
