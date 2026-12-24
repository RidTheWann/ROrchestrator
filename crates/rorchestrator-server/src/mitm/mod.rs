//! Sends requests of an IDE on this computer to models of the user's choice
//! (`src/mitm/**`). Its hosts are set to 127.0.0.1 in the hosts file, where a
//! proxy answers for them with a certificate this computer was told to trust.
//!
//! Off until a signed-in user on this computer starts it (`routes.rs`), and
//! undone when the server ends (`manager.rs`). `system.rs` is the only place
//! that changes the computer.

pub mod antigravity_ide_version;
mod ca;
#[cfg(debug_assertions)]
mod fake;
#[cfg(unix)]
pub mod helper;
mod hosts;
mod kiro;
mod manager;
mod proxy;
mod routes;
mod system;
mod tools;

pub use routes::forwarded;
pub use tools::TOOLS;

use manager::Manager;
use std::sync::{Arc, LazyLock};
use std::time::Duration;

static MANAGER: LazyLock<Arc<Manager>> = LazyLock::new(|| {
    let aliases = |tool: &str| rorchestrator_db::aliases::get_mitm_alias(Some(tool)).unwrap_or_default();
    // Development builds can show everything without changing the computer.
    #[cfg(debug_assertions)]
    if let Some(kind) = std::env::var_os("RORCHESTRATOR_MITM_FAKE") {
        let fake = fake::Fake::default();
        if kind == "busy" {
            fake.computer().port_owner = Some((4321, "nginx"));
        }
        return Arc::new(Manager::new(Box::new(fake), None, aliases));
    }
    Arc::new(Manager::new(Box::new(system::Real), None, aliases))
});

pub fn routes() -> axum::Router {
    routes::routes(|| MANAGER.clone())
}

/// Cleans up after an unclean end, in the background.
pub fn recover() {
    tokio::task::spawn_blocking(|| MANAGER.recover());
}

/// Undoes all changes at the end of the server.
pub async fn close() {
    let done = tokio::task::spawn_blocking(|| MANAGER.close());
    if tokio::time::timeout(Duration::from_secs(20), done).await.is_err() {
        tracing::error!("[MITM] cleaning up takes too long");
    }
}
