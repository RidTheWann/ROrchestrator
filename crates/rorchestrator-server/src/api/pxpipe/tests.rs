//! Replays `cases.json.gz`, which `tools/check-pxpipe-atlas.mjs --write` makes with the original package.
use super::*;
use base64::Engine;
use jsval::JsMut;
use sha2::{Digest, Sha256};

/// Replaces every page by its size and a hash of its pixels: the compression may differ.
fn normalize(value: &mut Value) {
    if value.at("type").eq_str("image") && value.at("source").at("media_type").eq_str("image/png") {
        let data = STANDARD.decode(value.at("source").at("data").text()).unwrap();
        if data.len() > 100 {
            let mut decoder = png::Decoder::new(std::io::Cursor::new(data));
            decoder.set_transformations(png::Transformations::EXPAND);
            let mut reader = decoder.read_info().unwrap();
            let mut pixels = vec![0; reader.output_buffer_size().unwrap()];
            let info = reader.next_frame(&mut pixels).unwrap();
            if info.color_type == png::ColorType::Grayscale {
                pixels = pixels.iter().flat_map(|p| [*p; 3]).collect();
            }
            let hash = format!("{:x}", Sha256::digest(&pixels));
            value["source"].set("data", format!("{}x{} {}", info.width, info.height, &hash[..16]));
        }
    }
    match value {
        Value::Array(list) => list.iter_mut().for_each(normalize),
        Value::Object(fields) => fields.values_mut().for_each(normalize),
        _ => {}
    }
}

#[test]
fn same_requests_as_the_original_package() {
    let mut cases = String::new();
    std::io::Read::read_to_string(&mut flate2::read::GzDecoder::new(&include_bytes!("cases.json.gz")[..]), &mut cases).unwrap();
    let cases = jsval::parse(&cases).unwrap();
    let failed: Vec<String> = std::thread::scope(|scope| {
        let part = cases.items().len().div_ceil(8);
        let running: Vec<_> = cases.items().chunks(part).map(|part| scope.spawn(move || differences(part))).collect();
        running.into_iter().flat_map(|t| t.join().unwrap()).collect()
    });
    assert!(failed.is_empty(), "{} of {}:\n{}", failed.len(), cases.items().len(), failed.join("\n"));
    assert!(cases.items().len() > 20);
}

fn differences(cases: &[Value]) -> Vec<String> {
    let mut failed = Vec::new();
    for case in cases {
        let name = case.at("name").text();
        let (mut body, info) = transform::transform(case.at("body").clone(), case.at("model").text(), case.at("min").as_u64().unwrap() as usize);
        if Value::Bool(info.applied) != *case.at("applied") {
            failed.push(format!("{name}: applied {} ({}), expected {}", info.applied, info.reason, case.at("detail")));
            continue;
        }
        if !info.applied {
            continue;
        }
        normalize(&mut body);
        let (got, want) = (jsval::stringify(&body), jsval::stringify(case.at("out")));
        if got != want {
            let at = got.chars().zip(want.chars()).position(|(a, b)| a != b).unwrap_or(got.len().min(want.len()));
            let near = |s: &str| s.chars().skip(at.saturating_sub(80)).take(200).collect::<String>();
            failed.push(format!("{name}: at {at}\n  got  {}\n  want {}", near(&got), near(&want)));
        }
        let numbers = json!([info.chars, info.images, info.pixels]);
        if numbers != *case.at("info") {
            failed.push(format!("{name}: chars, images, pixels {numbers}, expected {}", case.at("info")));
        }
    }
    failed
}

#[test]
fn only_measured_claude_models() {
    assert!(supported("claude-fable-5") && supported("anthropic/claude-opus-5-5-20260901") && supported("claude-fable-5[1m]"));
    assert!(!supported("claude-opus-5") && !supported("gemini-4-pro") && !supported("claude-fable-51"));
}

#[test]
fn the_font_is_complete() {
    assert!(render::healthy());
}
