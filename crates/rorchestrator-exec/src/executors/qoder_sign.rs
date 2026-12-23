//! `open-sse/shared/qoder/{encoding,cosy,constants}.js`: where Qoder's two
//! sites are, how a request body is written for them, and the signature every
//! request carries.

use crate::http::ExecError;
use aes::Aes128;
use aes::cipher::{BlockEncrypt, KeyInit};
use base64::prelude::{BASE64_STANDARD, Engine};
use jsval::env::{now_secs, random_bytes, uuid};
use jsval::{Js, js_string, stringify};
use rorchestrator_providers::data::provider_oauth;
use reqwest::Url;
use rsa::pkcs8::DecodePublicKey;
use rsa::rand_core::{CryptoRng, Error, RngCore};
use rsa::{Pkcs1v15Encrypt, RsaPublicKey};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::sync::LazyLock;

pub const CHAT_PATH: &str = "/api/v2/service/pro/sse/agent_chat_generation";
pub const UPLOAD_PATH: &str = "/api/v2/image/upload";
/// Tokens made from a personal access token are only taken here (not in China).
const JOB_TOKEN_BASE: &str = "https://api2.qoder.sh";
pub const VERSION: &str = "1.0.0";
pub const CLIENT_TYPE: &str = "5";

/// From the Qoder IDE.
const PUBLIC_KEY: &str = "-----BEGIN PUBLIC KEY-----
MIGfMA0GCSqGSIb3DQEBAQUAA4GNADCBiQKBgQDA8iMH5c02LilrsERw9t6Pv5Nc
4k6Pz1EaDicBMpdpxKduSZu5OANqUq8er4GM95omAGIOPOh+Nx0spthYA2BqGz+l
6HRkPJ7S236FZz73In/KVuLnwI8JJ2CbuJap8kvheCCZpmAWpb/cPx/3Vr/J6I17
XcW+ML9FoCI6AOvOzwIDAQAB
-----END PUBLIC KEY-----";

/// `isQoderPat(token)`
pub fn is_pat(token: &str) -> bool {
    token.starts_with("pt-")
}

/// `qoderInferenceBase(credentials, region)`
pub fn inference_base(provider: &str, credentials: &Value) -> String {
    let own = provider_oauth(provider).at("chatBaseUrl").text();
    let token = jsval::or(credentials.at("apiKey"), credentials.at("accessToken")).text();
    let job = token.starts_with("jt-") || credentials.at("accessToken").text().starts_with("jt-");
    if provider == "qoder" && job && !is_pat(token) { JOB_TOKEN_BASE.into() } else { own.into() }
}

/// `qoderEncodeBody(plaintext)`: Base64 with its thirds in reverse order and an
/// alphabet of its own. The server undoes it for `Encode=1`.
pub fn encode_body(plain: &[u8]) -> Vec<u8> {
    const STANDARD: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    const OWN: &[u8; 64] = b"_doRTgHZBKcGVjlvpC,@aFSx#DPuNJme&i*MzLOEn)sUrthbf%Y^w.(kIQyXqWA!";
    static TABLE: LazyLock<[u8; 256]> = LazyLock::new(|| {
        let mut table = [0; 256];
        for (from, to) in STANDARD.iter().zip(OWN) {
            table[usize::from(*from)] = *to;
        }
        table[usize::from(b'=')] = b'$';
        table
    });
    let encoded = BASE64_STANDARD.encode(plain).into_bytes();
    let third = encoded.len() / 3;
    let (head, rest) = encoded.split_at(third);
    let (middle, tail) = rest.split_at(rest.len() - third);
    [tail, middle, head].concat().iter().map(|b| TABLE[usize::from(*b)]).collect()
}

/// Whose request it is.
pub struct Account {
    user_id: Value,
    token: String,
    name: String,
    email: String,
    machine_id: String,
}

impl Account {
    /// A stored connection without a machine id gets one made from the user id:
    /// a new one each time would look like a new device, which queues anew.
    pub fn of(credentials: &Value) -> Result<Self, ExecError> {
        let data = credentials.at("providerSpecificData");
        let user_id = data.at("userId");
        if !user_id.truthy() {
            return Err(ExecError::new("cosy: user id is empty"));
        }
        let Some(token) = credentials.at("accessToken").non_empty() else {
            return Err(ExecError::new("cosy: auth token is empty"));
        };
        let machine_id = data.at("machineId").non_empty();
        Ok(Account {
            user_id: user_id.clone(),
            token: token.into(),
            name: credentials.at("displayName").text().into(),
            email: credentials.at("email").text().into(),
            machine_id: machine_id.map_or_else(|| derive_machine_id(&js_string(user_id)), str::to_string),
        })
    }
}

fn sha256_hex(data: impl AsRef<[u8]>) -> String {
    Sha256::digest(data).iter().map(|b| format!("{b:02x}")).collect()
}

/// `deriveMachineId(seed)`
pub fn derive_machine_id(seed: &str) -> String {
    let h = sha256_hex(format!("qoder-machine\0{seed}"));
    format!("{}-{}-5{}-a{}-{}", &h[..8], &h[8..12], &h[13..16], &h[17..20], &h[20..32])
}

/// `crypto.randomBytes` for the RSA padding.
struct Random;
impl RngCore for Random {
    fn next_u32(&mut self) -> u32 {
        u32::from_le_bytes(random_bytes(4).try_into().unwrap_or_default())
    }
    fn next_u64(&mut self) -> u64 {
        u64::from_le_bytes(random_bytes(8).try_into().unwrap_or_default())
    }
    fn fill_bytes(&mut self, out: &mut [u8]) {
        out.copy_from_slice(&random_bytes(out.len()));
    }
    fn try_fill_bytes(&mut self, out: &mut [u8]) -> Result<(), Error> {
        self.fill_bytes(out);
        Ok(())
    }
}
impl CryptoRng for Random {}

/// `aesEncryptCbcBase64(plaintext, key)`: the key is the IV as well.
fn aes_cbc(plain: &[u8], key: &[u8; 16]) -> String {
    let cipher = Aes128::new(key.into());
    let mut data = plain.to_vec();
    let padding = 16 - data.len() % 16;
    data.resize(data.len() + padding, padding as u8);
    let mut previous = *key;
    for block in data.chunks_exact_mut(16) {
        block.iter_mut().zip(previous).for_each(|(b, p)| *b ^= p);
        cipher.encrypt_block(block.into());
        previous.copy_from_slice(block);
    }
    BASE64_STANDARD.encode(data)
}

/// `buildCosyHeaders(body, requestUrl, creds, { signatureBody })`
pub fn headers(body: &[u8], url: &str, account: &Account, signed: &[u8]) -> Result<Value, ExecError> {
    static KEY: LazyLock<Option<RsaPublicKey>> = LazyLock::new(|| RsaPublicKey::from_public_key_pem(PUBLIC_KEY).ok());
    let mut key = [0; 16];
    key.copy_from_slice(&uuid().as_bytes()[..16]);
    let user = json!({
        "uid": account.user_id,
        "security_oauth_token": account.token,
        "name": account.name,
        "aid": "",
        "email": account.email,
    });
    let info = aes_cbc(stringify(&user).as_bytes(), &key);
    let wrapped = KEY.as_ref().and_then(|public| public.encrypt(&mut Random, Pkcs1v15Encrypt, &key).ok());
    let cosy_key = BASE64_STANDARD.encode(wrapped.ok_or_else(|| ExecError::new("cosy: cannot encrypt the key"))?);
    let time = now_secs().to_string();
    let payload = json!({
        "version": "v1",
        "requestId": uuid(),
        "info": info,
        "cosyVersion": VERSION,
        "ideVersion": "",
    });
    let payload = BASE64_STANDARD.encode(stringify(&payload));
    let path = Url::parse(url).map(|u| u.path().to_string()).unwrap_or_default();
    let path = path.strip_prefix("/algo").unwrap_or(&path);
    let signature = md5_hex(&[payload.as_bytes(), cosy_key.as_bytes(), time.as_bytes(), signed, path.as_bytes()].join(&b'\n'));
    Ok(json!({
        "Authorization": format!("Bearer COSY.{payload}.{signature}"),
        "Cosy-Key": cosy_key,
        "Cosy-User": js_string(&account.user_id),
        "Cosy-Date": time,
        "Cosy-Version": VERSION,
        "Cosy-Machineid": account.machine_id,
        "Cosy-Machinetoken": account.machine_id,
        "Cosy-Machinetype": "5",
        "Cosy-Machineos": "x86_64_windows",
        "Cosy-Clienttype": CLIENT_TYPE,
        "Cosy-Clientip": "127.0.0.1",
        "Cosy-Bodyhash": md5_hex(body),
        "Cosy-Bodylength": body.len().to_string(),
        "Cosy-Sigpath": path,
        "Cosy-Data-Policy": "disagree",
        "Cosy-Organization-Id": "",
        "Cosy-Organization-Tags": "",
        "Login-Version": "v2",
        "X-Request-Id": uuid(),
    }))
}

/// MD5 (RFC 1321). The protocol asks for it; it protects nothing here.
pub fn md5_hex(data: &[u8]) -> String {
    const SHIFTS: [[u32; 4]; 4] = [[7, 12, 17, 22], [5, 9, 14, 20], [4, 11, 16, 23], [6, 10, 15, 21]];
    static SINES: LazyLock<[u32; 64]> =
        LazyLock::new(|| std::array::from_fn(|i| (((i + 1) as f64).sin().abs() * 4_294_967_296.0) as u32));
    let mut data_padded = data.to_vec();
    data_padded.push(0x80);
    data_padded.resize(data_padded.len().next_multiple_of(64), 0);
    if data_padded.len() - data.len() < 9 {
        data_padded.resize(data_padded.len() + 64, 0);
    }
    let end = data_padded.len() - 8;
    data_padded[end..].copy_from_slice(&(data.len() as u64 * 8).to_le_bytes());

    let mut state: [u32; 4] = [0x6745_2301, 0xefcd_ab89, 0x98ba_dcfe, 0x1032_5476];
    for block in data_padded.chunks_exact(64) {
        let word = |i: usize| u32::from_le_bytes([block[i * 4], block[i * 4 + 1], block[i * 4 + 2], block[i * 4 + 3]]);
        let [mut a, mut b, mut c, mut d] = state;
        for i in 0..64 {
            let (f, g) = match i / 16 {
                0 => ((b & c) | (!b & d), i),
                1 => ((d & b) | (!d & c), (5 * i + 1) % 16),
                2 => (b ^ c ^ d, (3 * i + 5) % 16),
                _ => (c ^ (b | !d), (7 * i) % 16),
            };
            let sum = a.wrapping_add(f).wrapping_add(SINES[i]).wrapping_add(word(g));
            (a, d, c) = (d, c, b);
            b = b.wrapping_add(sum.rotate_left(SHIFTS[i / 16][i % 4]));
        }
        for (s, v) in state.iter_mut().zip([a, b, c, d]) {
            *s = s.wrapping_add(v);
        }
    }
    state.iter().flat_map(|s| s.to_le_bytes()).map(|b| format!("{b:02x}")).collect()
}

#[cfg(test)]
mod tests {
    use super::md5_hex;

    #[test]
    fn md5_of_the_rfc() {
        for (text, hash) in [
            ("", "d41d8cd98f00b204e9800998ecf8427e"),
            ("abc", "900150983cd24fb0d6963f7d28e17f72"),
            (
                "12345678901234567890123456789012345678901234567890123456789012345678901234567890",
                "57edf4a22be3c955ac49da2e2107b67a",
            ),
        ] {
            assert_eq!(md5_hex(text.as_bytes()), hash);
        }
        // Around the padding: lengths of 55, 56 and 64 bytes.
        let hashes = [55, 56, 64].map(|n| md5_hex(&vec![b'a'; n]));
        assert_eq!(hashes, [
            "ef1772b6dff9a122358552954ad0df65", "3b0c8ac703f828b04c6c197006d17218", "014842d480b571495a4a0363793f7367",
        ]);
    }
}
