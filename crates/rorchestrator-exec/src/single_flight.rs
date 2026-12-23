//! One running request shared by everyone who asks for the same thing.

use futures_util::FutureExt;
use futures_util::future::{BoxFuture, Shared};
use serde_json::Value;
use std::collections::HashMap;
use std::future::Future;
use std::sync::{LazyLock, Mutex, PoisonError};

type Job = Shared<BoxFuture<'static, Result<Value, String>>>;
static RUNNING: LazyLock<Mutex<HashMap<String, Job>>> = LazyLock::new(Default::default);

/// Runs `run`, or waits for the one that already runs under this key.
pub async fn single_flight(
    key: String,
    run: impl Future<Output = Result<Value, String>> + Send + 'static,
) -> Result<Value, String> {
    let job = {
        let mut running = RUNNING.lock().unwrap_or_else(PoisonError::into_inner);
        let name = key.clone();
        running
            .entry(key)
            .or_insert_with(|| {
                let task = tokio::spawn(async move {
                    let result = run.await;
                    RUNNING.lock().unwrap_or_else(PoisonError::into_inner).remove(&name);
                    result
                });
                async move { task.await.unwrap_or_else(|e| Err(e.to_string())) }.boxed().shared()
            })
            .clone()
    };
    job.await
}
