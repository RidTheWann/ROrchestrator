//! Remote images as inline base64 for upstreams that cannot fetch a URL
//! (`concerns/prefetch.js`). Runs before translation, on the client's format.

use super::image::{FETCH_TIMEOUT, FetchedImage, fetch_image_as_base64};
use jsval::{Js, JsMut, Value, json};
use rorchestrator_providers::formats;

fn is_remote(url: &str) -> bool {
    url.starts_with("http://") || url.starts_with("https://")
}

/// `prefetchRemoteImages(body, sourceFormat, targetFormat)`: how many images
/// were converted. One that cannot be fetched stays a URL.
pub async fn prefetch_remote_images(body: &mut Value, source: &str, target: &str) -> usize {
    let fetch = async |url: &str| fetch_image_as_base64(url, FETCH_TIMEOUT).await;
    prefetch(body, source, target, fetch).await
}

async fn prefetch(
    body: &mut Value,
    source: &str,
    target: &str,
    fetch: impl AsyncFn(&str) -> Option<FetchedImage>,
) -> usize {
    if !matches!(
        target,
        formats::GEMINI
            | formats::GEMINI_CLI
            | formats::VERTEX
            | formats::ANTIGRAVITY
            | formats::OLLAMA
            | formats::KIRO
            | formats::COMMANDCODE
    ) {
        return 0;
    }
    let (turns, key) = match source {
        formats::GEMINI | formats::GEMINI_CLI | formats::VERTEX => (body.get_mut("contents"), "parts"),
        formats::ANTIGRAVITY => {
            (body.get_mut("request").and_then(|r| r.get_mut("contents")), "parts")
        }
        _ => (body.get_mut("messages"), "content"),
    };
    let mut converted = 0;
    for turn in turns.and_then(Value::as_array_mut).into_iter().flatten() {
        for block in turn.get_mut(key).and_then(Value::as_array_mut).into_iter().flatten() {
            let Some(url) = image_url(block, source).filter(|u| is_remote(u)) else { continue };
            if let Some(image) = fetch(url).await {
                inline(block, source, &image);
                converted += 1;
            }
        }
    }
    converted
}

fn image_url<'a>(block: &'a Value, source: &str) -> Option<&'a str> {
    match source {
        formats::CLAUDE => {
            let s = block.at("source");
            (block.at("type").eq_str("image") && s.at("type").eq_str("url")).then(|| s.at("url").text())
        }
        formats::GEMINI | formats::GEMINI_CLI | formats::VERTEX | formats::ANTIGRAVITY => {
            block.at("fileData").at("fileUri").as_str()
        }
        _ if block.at("type").eq_str("image_url") => {
            let u = block.at("image_url");
            u.as_str().or_else(|| u.at("url").as_str())
        }
        _ => None,
    }
}

fn inline(block: &mut Value, source: &str, image: &FetchedImage) {
    let data = image.url.split_once(',').map_or("", |(_, d)| d);
    match source {
        formats::CLAUDE => {
            block.set("source", json!({"type": "base64", "media_type": image.mime, "data": data}));
        }
        formats::GEMINI | formats::GEMINI_CLI | formats::VERTEX | formats::ANTIGRAVITY => {
            block.del("fileData");
            block.set("inlineData", json!({"mimeType": image.mime, "data": data}));
        }
        _ if block.at("image_url").is_string() => block.set("image_url", image.url.clone()),
        _ => block.slot("image_url").set("url", image.url.clone()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The JS with a network that answers 404 for URLs with "bad" and the same
    /// PNG for every other.
    #[test]
    fn parity() {
        let image = FetchedImage { url: "data:image/png;base64,iVBORw0KGgo=".into(), mime: "image/png" };
        let fetch = async |url: &str| {
            let found = reqwest::Url::parse(url).is_ok() && !url.contains("bad");
            found.then(|| image.clone())
        };
        let runtime = tokio::runtime::Runtime::new().unwrap();
        parity::Suite::new()
            .module("open-sse/translator/concerns/prefetch.js", |c| {
                if c.f != "prefetchWithFetch" {
                    return c.skip("recorded without the responses");
                }
                if c.threw.is_some() {
                    return c.known("JS throws when messages or parts are no lists");
                }
                let mut b = c.arg(0).clone();
                let n = runtime.block_on(prefetch(&mut b, c.str(1), c.str(2), &fetch));
                c.ret(n).after(0, b)
            })
            .run();
    }
}
