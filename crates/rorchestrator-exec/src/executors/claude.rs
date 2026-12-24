//! A Claude subscription (`executors/claude.js`). The server keeps the signed
//! thinking of the answers.

use super::{ExecRequest, ExecResponse, base};
use crate::http::ExecError;
use rorchestrator_translator::formats::claude::add_default_thinking;
use rorchestrator_translator::thinking_store::remove_rejected_thinking;

pub async fn execute(mut req: ExecRequest) -> Result<ExecResponse, ExecError> {
    let scope = req.reasoning_scope.take();
    let mut sent = base::execute(&mut req).await?;
    // Thinking that was put back can be refused. Once more without it.
    if let Some(scope) = scope.filter(|_| sent.response.status == 400)
        && remove_rejected_thinking(&base::peek(&mut sent.response).await, &mut req.body, &scope)
    {
        tracing::warn!(model = %req.model, "Claude refused stored thinking, sending the request without it");
        add_default_thinking(&mut req.body, "claude", &scope.policy);
        sent = base::execute(&mut req).await?;
    }
    Ok(sent)
}
