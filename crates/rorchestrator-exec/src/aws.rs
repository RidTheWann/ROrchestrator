//! Bedrock signing, EventStream and static or SDK profile credentials.

mod profiles;
pub use profiles::resolve_keys;

use crate::http::ExecError;
use jsval::{Js, JsMut, js_string, re, stringify, trim};
use reqwest::Url;
use ring::{digest, hmac};
use serde_json::{Value, json};
use std::collections::HashSet;

const ALGORITHM: &str = "AWS4-HMAC-SHA256";
pub const TOKEN_HEADER: &str = "x-amz-security-token";
pub const MAX_MESSAGE: usize = 24 * 1024 * 1024;
pub const MAX_HEADERS: usize = 128 * 1024;

#[derive(Default)]
pub struct Keys {
    pub access_key_id: String,
    pub secret_access_key: String,
    pub session_token: String,
}

/// `resolveRegion(credentials, env)`. The region ends up in the host name, so
/// anything that does not look like one is refused.
pub fn resolve_region(
    credentials: &Value,
    env: &dyn Fn(&str) -> Option<String>,
) -> Result<String, ExecError> {
    let env = |name: &str| env(name).map_or(Value::Null, Value::from);
    let candidates = [
        (credentials.at("providerSpecificData").at("region").clone(), "providerSpecificData.region"),
        (env("AWS_REGION"), "the AWS_REGION environment variable"),
        (env("AWS_DEFAULT_REGION"), "the AWS_DEFAULT_REGION environment variable"),
    ];
    let Some((raw, source)) = candidates.into_iter().find(|(v, _)| v.truthy()) else {
        return Ok("us-east-1".into());
    };
    let region = trim(raw.text());
    if re!("^[a-z0-9][a-z0-9-]{0,30}$").test(region) {
        return Ok(region.into());
    }
    Err(ExecError::new(format!(
        "Invalid AWS region {} from {source}. A region looks like \"us-east-1\": lowercase \
         letters, digits and hyphens only. It is used to build the Bedrock hostname, so anything \
         else is rejected rather than sent to an unintended host.",
        stringify(&raw)
    )))
}

/// `readStaticCredentials(credentials)`
pub fn static_keys(credentials: &Value) -> Result<Keys, ExecError> {
    let data = credentials.at("providerSpecificData");
    let keys = Keys {
        access_key_id: data.at("accessKeyId").text().into(),
        secret_access_key: credentials.at("apiKey").text().into(),
        session_token: data.at("sessionToken").text().into(),
    };
    if keys.access_key_id.is_empty() || keys.secret_access_key.is_empty() {
        return Err(ExecError::new(
            "Bedrock static credentials are incomplete. Set the AWS secret access key as the \
             provider API key and providerSpecificData.accessKeyId to the AWS access key id, or \
             set providerSpecificData.profile to use a local AWS profile instead.",
        ));
    }
    if keys.access_key_id.starts_with("ASIA") && keys.session_token.is_empty() {
        return Err(ExecError::new(
            "This looks like a temporary AWS access key (ASIA…) but no sessionToken was provided. \
             Add providerSpecificData.sessionToken, or use providerSpecificData.profile so \
             credentials are resolved and refreshed automatically.",
        ));
    }
    Ok(keys)
}

/// `escapeUri(value)`: everything but the unreserved characters of RFC 3986.
pub fn escape_uri(value: &str) -> String {
    let mut out = String::new();
    for c in jsval::text::encode_uri_component(value).chars() {
        match c {
            '!' | '\'' | '(' | ')' | '*' => out += &format!("%{:02X}", c as u32),
            _ => out.push(c),
        }
    }
    out
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

fn sha256_hex(data: &[u8]) -> String {
    hex(digest::digest(&digest::SHA256, data).as_ref())
}

fn hmac_sha256(key: &[u8], data: &str) -> Vec<u8> {
    hmac::sign(&hmac::Key::new(hmac::HMAC_SHA256, key), data.as_bytes()).as_ref().to_vec()
}

/// `signAwsRequest({...})`: the headers to send. The path in `url` must already
/// be escaped once; every service but S3 signs it escaped twice.
pub fn sign_request(
    method: &str,
    url: &str,
    headers: &Value,
    body: &[u8],
    region: &str,
    service: &str,
    keys: &Keys,
) -> Result<Value, ExecError> {
    if keys.access_key_id.is_empty() || keys.secret_access_key.is_empty() {
        return Err(ExecError::new("AWS SigV4 requires both accessKeyId and secretAccessKey"));
    }
    let url = Url::parse(url).map_err(|_| ExecError::new("Invalid URL"))?;
    if let Some(query) = url.query().filter(|q| !q.is_empty()) {
        return Err(ExecError::new(format!(
            "AWS SigV4 signing does not support query strings (got {}). Move the parameters into \
             the request body, or add proper query canonicalisation first.",
            stringify(&format!("?{query}").into())
        )));
    }
    let now = jsval::date::iso(jsval::env::now_ms());
    let time: String = now.split('.').next().unwrap_or("").replace(['-', ':'], "") + "Z";
    let day = time.get(..8).unwrap_or("");

    let mut signed = if headers.is_object() { headers.clone() } else { json!({}) };
    let host = url.host_str().unwrap_or("");
    signed.set("host", url.port().map_or(host.to_string(), |p| format!("{host}:{p}")));
    signed.set("x-amz-date", time.as_str());
    if !keys.session_token.is_empty() {
        signed.set(TOKEN_HEADER, keys.session_token.as_str());
    }
    let mut lines: Vec<(String, String)> = signed
        .as_object()
        .into_iter()
        .flatten()
        .filter(|(_, v)| !v.is_null())
        .map(|(k, v)| {
            let value = js_string(v);
            (k.to_lowercase(), re!(r"\s+", "g").replace(trim(&value), |_| " ".into()))
        })
        .collect();
    lines.sort();
    let names: Vec<&str> = lines.iter().map(|(k, _)| k.as_str()).collect();
    let names = names.join(";");
    let block: String = lines.iter().map(|(k, v)| format!("{k}:{v}\n")).collect();
    let path: Vec<String> = url.path().split('/').map(escape_uri).collect();
    let canonical =
        [&method.to_uppercase(), &path.join("/"), "", &block, &names, &sha256_hex(body)].join("\n");

    let scope = format!("{day}/{region}/{service}/aws4_request");
    let to_sign = [ALGORITHM, &time, &scope, &sha256_hex(canonical.as_bytes())].join("\n");
    let key = [day, region, service, "aws4_request"]
        .iter()
        .fold(format!("AWS4{}", keys.secret_access_key).into_bytes(), |key, part| {
            hmac_sha256(&key, part)
        });
    let signature = hex(&hmac_sha256(&key, &to_sign));
    let id = &keys.access_key_id;
    signed.set(
        "Authorization",
        format!("{ALGORITHM} Credential={id}/{scope}, SignedHeaders={names}, Signature={signature}"),
    );
    Ok(signed)
}

/// `crc32(bytes)`
pub fn crc32(bytes: &[u8]) -> u32 {
    let step = |crc: u32, byte: &u8| {
        (0..8).fold(crc ^ u32::from(*byte), |c, _| (c >> 1) ^ if c & 1 == 1 { 0xedb8_8320 } else { 0 })
    };
    !bytes.iter().fold(u32::MAX, step)
}

/// The big-endian number at `at`; zero past the end.
pub fn u32_at(data: &[u8], at: usize) -> u32 {
    let bytes = data.get(at..at + 4).and_then(|b| b.try_into().ok());
    bytes.map_or(0, u32::from_be_bytes)
}

/// One decoded EventStream message. Binary, timestamp and UUID header values are
/// checked but not kept: nothing reads them.
#[derive(Debug, PartialEq)]
pub struct Frame {
    pub headers: Value,
    pub payload: Value,
}

/// `parseEventFrame(data)`: any damage is an error, since a cut frame would
/// become a cut answer.
pub fn parse_event_frame(data: &[u8]) -> Result<Frame, String> {
    if data.len() < 16 {
        return Err("AWS EventStream frame is shorter than 16 bytes".into());
    }
    let (total, header_len) = (u32_at(data, 0) as usize, u32_at(data, 4) as usize);
    if total != data.len() {
        return Err("AWS EventStream frame length does not match its prelude".into());
    }
    if total > MAX_MESSAGE || header_len > MAX_HEADERS || header_len > total - 16 {
        return Err("AWS EventStream frame bounds are invalid".into());
    }
    if u32_at(data, 8) != crc32(&data[..8]) {
        return Err("AWS EventStream prelude CRC mismatch".into());
    }
    if u32_at(data, total - 4) != crc32(&data[..total - 4]) {
        return Err("AWS EventStream message CRC mismatch".into());
    }
    let headers = parse_headers(&data[12..12 + header_len])?;
    let text = String::from_utf8_lossy(&data[12 + header_len..total - 4]);
    if trim(&text).is_empty() {
        return Ok(Frame { headers, payload: Value::Null });
    }
    match jsval::parse(&text) {
        Some(payload) => Ok(Frame { headers, payload }),
        None => Err("AWS EventStream payload is not valid JSON".into()),
    }
}

/// `encodeEventFrame(headers, payload)`: one message, for tests.
pub fn event_frame(headers: &[(&str, &str)], payload: &Value) -> Vec<u8> {
    let mut head = Vec::new();
    for (name, value) in headers {
        head.push(name.len() as u8);
        head.extend(name.as_bytes());
        head.push(7);
        head.extend((value.len() as u16).to_be_bytes());
        head.extend(value.as_bytes());
    }
    let body = stringify(payload);
    let mut out = ((16 + head.len() + body.len()) as u32).to_be_bytes().to_vec();
    out.extend((head.len() as u32).to_be_bytes());
    out.extend(crc32(&out).to_be_bytes());
    out.extend(head);
    out.extend(body.as_bytes());
    out.extend(crc32(&out).to_be_bytes());
    out
}

fn parse_headers(mut rest: &[u8]) -> Result<Value, String> {
    fn take<'a>(rest: &mut &'a [u8], n: usize) -> Result<&'a [u8], String> {
        let (head, tail) = rest
            .split_at_checked(n)
            .ok_or("AWS EventStream header exceeds its declared bounds")?;
        *rest = tail;
        Ok(head)
    }
    let number = |b: &[u8]| b.iter().fold(0usize, |n, b| n << 8 | usize::from(*b));
    let mut out = json!({});
    let mut names = HashSet::new();
    while !rest.is_empty() {
        let len = number(take(&mut rest, 1)?);
        // The JS checks for the name and the type byte together.
        let named = take(&mut rest, len + 1)?;
        let (name, kind) = (String::from_utf8_lossy(&named[..len]), named[len]);
        if !names.insert(name.to_string()) {
            return Err(format!("AWS EventStream contains duplicate header: {name}"));
        }
        match kind {
            0 | 1 => out.set(&name, kind == 0),
            2 => out.set(&name, take(&mut rest, 1)?[0] as i8),
            3 => out.set(&name, number(take(&mut rest, 2)?) as i16),
            4 => out.set(&name, number(take(&mut rest, 4)?) as i32),
            5 | 8 => {
                take(&mut rest, 8)?;
            }
            6 | 7 => {
                let len = number(take(&mut rest, 2)?);
                let value = take(&mut rest, len)?;
                if kind == 7 {
                    out.set(&name, String::from_utf8_lossy(value).as_ref());
                }
            }
            9 => {
                take(&mut rest, 16)?;
            }
            _ => return Err(format!("AWS EventStream header {name} has unknown type {kind}")),
        }
    }
    Ok(out)
}
