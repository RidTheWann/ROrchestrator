//! Paid OpenCode Zen accounts use an API key or a Console OAuth token.
//! Do not add client-specific fingerprints or substitute paid models for free ones.

use super::{ExecRequest, default, opencode_go};
use jsval::{Js, JsMut, Value};
use rorchestrator_providers::formats::OPENAI_RESPONSES;
use rorchestrator_providers::models::{is_muse_spark_model, is_opencode_free_tier_model};

const RESPONSES_URL: &str = "https://opencode.ai/zen/v1/responses";

/// Only use Zen credentials with paid models.
pub fn runs_here(model: &str, credentials: &Value) -> bool {
    !is_opencode_free_tier_model(model)
        && (credentials.at("apiKey").non_empty().is_some() || credentials.at("accessToken").non_empty().is_some())
}

/// The endpoint for Muse Spark; other models use the transport's.
pub fn build_url(model: &str) -> Option<String> {
    is_muse_spark_model(model).then(|| RESPONSES_URL.to_string())
}

/// `transformRequest(model, body)`. The JS always asks for a stream; here only
/// where the gateway cannot convert the plain answer.
pub fn transform_request(req: &ExecRequest) -> Value {
    let config = default::config("opencode-zen");
    let body = req.body.clone();
    let mut out = default::transform_request("opencode-zen", config, &req.model, body, false, &Value::Null);
    let responses = req.credentials.at("runtimeTransport").at("format").eq_str(OPENAI_RESPONSES);
    out.set("stream", req.stream || responses);
    let model = if req.model.is_empty() { req.body.at("model").text() } else { &req.model };
    if is_muse_spark_model(model) {
        opencode_go::shape_responses(&mut out);
    }
    out
}
