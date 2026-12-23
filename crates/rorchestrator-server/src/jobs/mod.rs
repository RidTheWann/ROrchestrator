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
}
