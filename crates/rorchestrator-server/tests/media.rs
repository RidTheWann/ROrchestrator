//! Replays the recorded helpers of the embeddings, image, audio and video
//! routes.

use jsval::{Js, Value, json};
use rorchestrator_server::api::{embeddings, images, speech, videos};

/// These modules return objects of functions; the whole routes cover them.
const FACTORY: &str = "returns functions, compared as whole routes instead";

/// Strings, or the ids of model entries.
fn texts(v: &Value) -> Vec<&str> {
    v.items().iter().map(|m| m.as_str().unwrap_or(m.at("id").text())).collect()
}

#[test]
fn parity() {
    parity::Suite::new()
        .module("open-sse/config/embeddingParams.js", |c| {
            let declared: Vec<String> = texts(c.arg(0)).into_iter().map(str::to_string).collect();
            c.ret(json!(embeddings::input_type(&declared, c.arg(1))))
        })
        .module("open-sse/config/ttsModels.js", |c| c.skip("data for the dashboard, in rorchestrator-providers' assets"))
        .module("open-sse/handlers/embeddingProviders/_base.js", |c| c.skip("one line, compared as whole routes instead"))
        .module("open-sse/handlers/embeddingProviders/index.js", |c| c.skip(FACTORY))
        .module("open-sse/handlers/embeddingProviders/openai.js", |c| c.skip(FACTORY))
        .module("open-sse/handlers/imageProviders/_base.js", |c| match c.f.as_str() {
            // `reported` is the argument itself.
            "readImageUsage" => c.ret(match images::image_usage(c.arg(0)) {
                Some(tokens) => json!({"reported": c.arg(0), "tokens": tokens}),
                None => Value::Null,
            }),
            "sizeToAspectRatio" => c.ret(images::aspect_ratio(c.arg(0))),
            _ => c.skip("the clock"),
        })
        .module("open-sse/handlers/imageProviders/index.js", |c| c.skip(FACTORY))
        .module("open-sse/handlers/imageProviders/openai.js", |c| c.skip(FACTORY))
        .module("open-sse/handlers/ttsProviders/_base.js", |c| {
            let known = texts(c.arg(3));
            let (model, voice) = speech::parse_model_voice(c.str(0), c.str(1), c.str(2), &known);
            c.ret(json!({"modelId": model, "voiceId": voice}))
        })
        .module("open-sse/handlers/ttsProviders/index.js", |c| c.skip(FACTORY))
        .module("open-sse/handlers/videoCore.js", |c| match c.f.as_str() {
            "sanitizeSecrets" => c.ret(videos::sanitize_secrets(c.str(0), c.arg(1))),
            _ => c.skip("a lookup in rorchestrator-providers"),
        })
        .module("open-sse/handlers/videoProviders/index.js", |c| c.skip(FACTORY))
        .run();
}
