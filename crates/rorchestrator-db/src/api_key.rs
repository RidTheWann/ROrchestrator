//! Format and checksum of API keys (`shared/utils/apiKey.js`).

use hmac::{Hmac, Mac};
use jsval::env;
use sha2::Sha256;
use subtle::ConstantTimeEq;

fn secret() -> String {
    std::env::var("API_KEY_SECRET")
        .ok()
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| "endpoint-proxy-api-key-secret".into())
}

/// First 8 hex digits of the HMAC over machine and key id.
fn crc(machine_id: &str, key_id: &str) -> String {
    let Ok(mut mac) = Hmac::<Sha256>::new_from_slice(secret().as_bytes()) else { return String::new() };
    mac.update(machine_id.as_bytes());
    mac.update(key_id.as_bytes());
    let mut h = hex::encode(mac.finalize().into_bytes());
    h.truncate(8);
    h
}

/// `generateApiKeyWithMachine(machineId)`: `sk-{machineId}-{keyId}-{crc8}`.
pub fn generate_api_key_with_machine(machine_id: &str) -> String {
    const CHARS: &[u8; 36] = b"abcdefghijklmnopqrstuvwxyz0123456789";
    let key_id: String =
        (0..6).filter_map(|_| CHARS.get((env::random() * 36.0) as usize)).map(|c| char::from(*c)).collect();
    format!("sk-{machine_id}-{key_id}-{}", crc(machine_id, &key_id))
}

#[derive(Debug, Clone, PartialEq)]
pub struct ParsedKey {
    /// `None` for the old `sk-{random}` keys.
    pub machine_id: Option<String>,
    pub key_id: String,
}

/// `parseApiKey(apiKey)`; `None` for another format or a wrong checksum.
pub fn parse_api_key(key: &str) -> Option<ParsedKey> {
    let parts: Vec<&str> = key.strip_prefix("sk-")?.split('-').collect();
    match parts[..] {
        [machine_id, key_id, given] => bool::from(given.as_bytes().ct_eq(crc(machine_id, key_id).as_bytes()))
            .then(|| ParsedKey { machine_id: Some(machine_id.into()), key_id: key_id.into() }),
        [key_id] => Some(ParsedKey { machine_id: None, key_id: key_id.into() }),
        _ => None,
    }
}
