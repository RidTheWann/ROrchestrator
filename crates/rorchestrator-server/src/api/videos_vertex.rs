//! Veo jobs of Vertex AI (`open-sse/handlers/videoProviders/vertex.js`). The
//! client sees one flat job id; it holds the path of Google's operation.

use base64::Engine;
use base64::prelude::BASE64_URL_SAFE_NO_PAD;
use jsval::{Js, JsMut, Value, js_string, json, num, or, re, to_bytes, to_number};
use rorchestrator_exec::executors::google::{refresh_vertex_token, service_account};
use rorchestrator_exec::http::Request;

fn operation_of(job: &str) -> Option<String> {
    if job.len() > 1024 {
        return None;
    }
    // Only ids that encode back to themselves, so there is one id per job.
    let name = String::from_utf8(BASE64_URL_SAFE_NO_PAD.decode(job).ok()?).ok()?;
    let known = re!(
        r"^projects\/[\w.:-]+\/locations\/[\w-]+\/publishers\/[\w-]+\/models\/[\w.@-]+\/operations\/[\w-]+$"
    );
    // The JS lets `..`, `?` and `#` through, and with them any path of Google's.
    let safe = known.test(&name) && !name.split('/').any(|s| s == "." || s == "..");
    safe.then_some(name)
}

/// `buildRequest`: polls `job`, or creates one from `body`.
pub async fn request(
    base: &str, job: Option<&str>, action: &str, content_type: &str, body: &[u8], credentials: &Value,
) -> Result<Request, String> {
    if !content_type.is_empty() && !content_type.contains("application/json") {
        return Err("Vertex video requires an application/json body".into());
    }
    let account = service_account(credentials);
    let data = credentials.at("providerSpecificData");
    let own = account.as_ref().map_or(&Value::Null, |a| a.at("project_id"));
    let project = or(or(own, credentials.at("projectId")), data.at("projectId"));
    if !project.truthy() {
        return Err("Vertex video requires a project_id — use Service Account JSON or set providerSpecificData.projectId".into());
    }
    let token = match &account {
        Some(a) => {
            let fresh = refresh_vertex_token(a).await.unwrap_or_default();
            let token = fresh.at("accessToken").non_empty().map(str::to_string);
            token.ok_or("Vertex video: failed to mint access token from service account JSON")?
        }
        None => credentials.at("accessToken").non_empty().map(str::to_string).ok_or(
            "Vertex video requires Service Account JSON or an OAuth access token (raw API keys are not supported)",
        )?,
    };
    let headers = json!({
        "Accept": "application/json", "Content-Type": "application/json", "Authorization": format!("Bearer {token}"),
    });
    if let Some(job) = job {
        let name = operation_of(job).ok_or("Invalid Vertex video job id")?;
        let model = name.split("/operations/").next().unwrap_or("");
        let url = format!("{base}/v1/{model}:fetchPredictOperation");
        return Ok(Request::post(url, headers, to_bytes(&json!({"operationName": name}))));
    }
    if action != "generations" {
        return Err(format!("Vertex video supports 'generations' only (got '{action}')"));
    }
    let body = jsval::parse_body(body).ok_or("Invalid JSON body")?;
    let model = body.at("model");
    if !model.truthy() {
        return Err("Vertex video requires a model (e.g. vertex/veo-3.1-generate-preview)".into());
    }
    let model = js_string(model);
    if !re!(r"^[A-Za-z0-9._-]+$").test(&model) {
        return Err("Invalid Vertex video model id".into());
    }
    if !["prompt", "image", "image_url"].iter().any(|k| body.at(k).truthy()) {
        return Err("Vertex video requires a prompt or an image".into());
    }
    let location = data.at("location");
    let location = if location.truthy() { js_string(location) } else { "us-central1".into() };
    let url = format!(
        "{base}/v1/projects/{}/locations/{location}/publishers/google/models/{model}:predictLongRunning",
        js_string(project)
    );
    Ok(Request::post(url, headers, to_bytes(&vertex_body(&body))))
}

/// `toVertexBody(body)`
fn vertex_body(body: &Value) -> Value {
    let mut instance = json!({});
    instance.set_opt("prompt", body.get("prompt").cloned());
    let image = if body.at("image").is_null() { body.at("image_url") } else { body.at("image") };
    match image {
        Value::Object(_) | Value::Array(_) => instance.set("image", image.clone()),
        Value::String(s) => match re!(r"^data:([^;]+);base64,(.*)$", "s").exec(s) {
            Some(c) => instance.set("image", json!({"bytesBase64Encoded": c.s(2), "mimeType": c.s(1)})),
            None => instance.set("image", json!({"gcsUri": s})),
        },
        _ => {}
    }
    let video = body.at("video");
    if video.is_object() || video.is_array() {
        instance.set("video", video.clone());
    }
    let mut parameters = json!({});
    for (from, to) in [("n", "sampleCount"), ("duration", "durationSeconds")] {
        if !body.at(from).is_null() {
            parameters.set(to, num(to_number(body.at(from))));
        }
    }
    for (from, to) in [("aspect_ratio", "aspectRatio"), ("resolution", "resolution"), ("seed", "seed"),
        ("negative_prompt", "negativePrompt"), ("storage_uri", "storageUri")]
    {
        let v = body.at(from);
        if v.truthy() || (from == "seed" && !v.is_null()) {
            parameters.set(to, v.clone());
        }
    }
    if !body.at("generate_audio").is_null() {
        parameters.set("generateAudio", body.at("generate_audio").truthy());
    }
    let mut out = json!({"instances": [instance]});
    if parameters.as_object().is_some_and(|p| !p.is_empty()) {
        out.set("parameters", parameters);
    }
    out
}

/// `fromVertexOperation(json)`; `None` where the JS falls back to the raw body.
pub fn job(operation: Value) -> Option<Value> {
    if !operation.at("name").truthy() {
        return Some(operation);
    }
    let id = BASE64_URL_SAFE_NO_PAD.encode(operation.at("name").as_str()?);
    let mut out = json!({"id": id, "request_id": id, "status": "completed"});
    if operation.at("error").truthy() {
        out.set("status", "failed");
        out.set("error", operation.at("error").clone());
        return Some(out);
    }
    if !operation.at("done").truthy() {
        out.set("status", "pending");
        return Some(out);
    }
    let response = operation.at("response");
    let none = json!([]);
    let samples = or(or(response.at("videos"), response.at("generateVideoResponse").at("generatedSamples")), &none);
    let mut videos = Vec::new();
    for s in samples.as_array()? {
        if s.is_null() {
            return None;
        }
        let video = s.at("video");
        let first = |list: [&Value; 3]| list.into_iter().find(|v| v.truthy()).cloned();
        videos.push(json!({
            "url": first([s.at("gcsUri"), video.at("uri"), s.at("uri")]),
            "b64_json": first([s.at("bytesBase64Encoded"), video.at("bytesBase64Encoded"), &Value::Null]),
            "mime_type": first([s.at("mimeType"), video.at("mimeType"), &json!("video/mp4")]),
        }));
    }
    out.set("video", videos.first().cloned().unwrap_or_default());
    out.set("videos", videos);
    Some(out)
}
