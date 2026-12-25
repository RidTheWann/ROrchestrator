//! Work that no request asks for (`src/instrumentation.js`,
//! `src/shared/services/initializeApp.js`).

pub mod auto_ping;
pub mod ping_schedule;
mod token_refresh;

use crate::{api};
use std::time::Duration;

/// One scheduler owns catalog and account refresh.
pub fn start() {
    api::catalog_sync::start();
    api::provider_catalog::start_provider_model_sync();
    tokio::spawn(async {
        tokio::time::sleep(Duration::from_secs(3)).await;
        tokio::join!(token_refresh::run(), auto_ping::run());
    });
    #[cfg(all(target_os = "linux", target_env = "gnu"))]
    tokio::spawn(give_back_memory());
}

/// glibc keeps what was freed for the next time. After the start and the catalog of models that is
/// most of what the program takes: measured 271 MB, and 45 MB once it was given back.
#[cfg(all(target_os = "linux", target_env = "gnu"))]
async fn give_back_memory() {
    unsafe extern "C" {
        safe fn malloc_trim(pad: usize) -> std::ffi::c_int;
    }
    // The catalog comes after a minute, and a request may be big at any time.
    let mut wait = 20;
    loop {
        tokio::time::sleep(Duration::from_secs(wait)).await;
        let _ = tokio::task::spawn_blocking(|| malloc_trim(0)).await;
        wait = 90;
    }
}
