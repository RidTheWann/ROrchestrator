//! Zed sign-in: an RSA key pair instead of an OAuth client
//! (`src/lib/oauth/providers/zed.js`, `open-sse/shared/zedAuth.js`), and the
//! import from the Zed app (`utils/zedCredentials.js`, `api/oauth/zed/*`).

use super::flow::Grant;
use super::imports::{folder, home};
use super::{JSON, Result, Tokens, call, from_base64, literal, null_read, or_null};
use axum::response::Response;
use base64::Engine;
use base64::prelude::{BASE64_URL_SAFE, BASE64_URL_SAFE_NO_PAD};
use bytes::Bytes;
use http::StatusCode;
use jsval::{Js, JsMut, Value, env, js_string, json, re, to_number, trim};
use rorchestrator_exec::http::{Request, form_encode};
use rorchestrator_providers::shared::platform;
use rsa::pkcs1::{DecodeRsaPrivateKey, EncodeRsaPrivateKey, EncodeRsaPublicKey, LineEnding};
use rsa::rand_core::OsRng;
use rsa::{Oaep, Pkcs1v15Encrypt, RsaPrivateKey};
use sha2::Sha256;
use std::time::Duration;

const WEB: &str = "https://zed.dev";
const CLOUD: &str = "https://cloud.zed.dev";
const VERIFIER_PREFIX: &str = "zed-rsa-pkcs1:";

pub struct Login {
    pub url: String,
    /// The private key, in the place of a PKCE verifier.
    pub verifier: String,
    pub system_id: String,
}

/// `createZedNativeAuthData`
pub async fn login(native_port: &Value) -> Result<Login> {
    let keys = || {
        let key = RsaPrivateKey::new(&mut OsRng, 2048).ok()?;
        let public = key.to_public_key().to_pkcs1_der().ok()?;
        Some((key.to_pkcs1_pem(LineEnding::LF).ok()?, BASE64_URL_SAFE.encode(public.as_bytes())))
    };
    let made = tokio::task::spawn_blocking(keys).await.ok().flatten();
    let (private, public) = made.ok_or("Could not create the key pair")?;
    let port = Some(to_number(native_port)).filter(|n| *n != 0.0 && !n.is_nan()).unwrap_or(58443.0);
    let system_id = env::uuid();
    let port = jsval::fmt_num(port);
    let params = [("native_app_port", port.as_str()), ("native_app_public_key", &public), ("system_id", &system_id)];
    Ok(Login {
        url: format!("{WEB}/native_app_signin?{}", form_encode(&params)),
        verifier: format!("{VERIFIER_PREFIX}{}", BASE64_URL_SAFE_NO_PAD.encode(private.as_bytes())),
        system_id,
    })
}

/// `parseZedCallbackPayload`: user id and encrypted token out of a callback
/// URL, its query or JSON.
fn callback_payload(input: &str) -> Result<(String, String)> {
    let raw = trim(input);
    if raw.is_empty() {
        return Err("Missing Zed callback URL".into());
    }
    let data = match jsval::parse(raw) {
        Some(Value::Null) => return Err(null_read("user_id")),
        Some(v) => v,
        None => {
            let query = raw.split_once('?').map_or(raw, |(_, q)| q);
            let url = url::Url::parse(raw).or_else(|_| url::Url::parse(&format!("http://127.0.0.1/?{query}")));
            let mut data = json!({});
            for (k, v) in url.map_err(|_| "Invalid Zed callback URL")?.query_pairs() {
                data.set(&k, v.into_owned());
            }
            data
        }
    };
    let member = |keys: &[&str]| keys.iter().map(|k| data.at(k)).find(|v| v.truthy()).map(js_string);
    member(&["user_id", "userId"])
        .zip(member(&["access_token", "accessToken", "token"]))
        .ok_or_else(|| "Zed callback must include user_id and access_token".into())
}

/// `decryptZedAccessToken`
fn decrypt(token: &str, verifier: &str) -> Result<String> {
    let pem = verifier
        .strip_prefix(VERIFIER_PREFIX)
        .ok_or("Missing Zed private key verifier; restart the login flow")?;
    let failed = "Failed to decrypt Zed access token: error:02000079:rsa routines::oaep decoding error";
    let pem = String::from_utf8_lossy(&from_base64(pem)).into_owned();
    let key = RsaPrivateKey::from_pkcs1_pem(&pem).map_err(|_| failed)?;
    let sealed = from_base64(token);
    if let Ok(plain) = key.decrypt(Oaep::new::<Sha256>(), &sealed) {
        return Ok(String::from_utf8_lossy(&plain).into_owned());
    }
    // The older padding has no integrity check, so the result must look like a token.
    let plain = key.decrypt(Pkcs1v15Encrypt, &sealed).map_err(|_| failed)?;
    let text = String::from_utf8_lossy(&plain).into_owned();
    if re!(r"^[\x20-\x7e\r\n\t]{16,}$").test(&text) { Ok(text) } else { Err(failed.into()) }
}

/// `exchangeToken`: `code` is the callback the browser came back with.
pub async fn exchange(g: &Grant<'_>) -> Result<Tokens> {
    let (user_id, sealed) = callback_payload(g.code)?;
    let verifier = js_string(g.verifier);
    let access = tokio::task::spawn_blocking(move || decrypt(&sealed, &verifier))
        .await
        .map_err(|_| "Failed to decrypt Zed access token")??;
    let system_id = g.meta.at("systemId");
    let system_id = if system_id.truthy() { system_id.clone() } else { env::uuid().into() };
    let user = fetch_user(&access, &user_id, system_id.text()).await.unwrap_or_default();
    let name = jsval::or(user.at("name"), user.at("display_name"));
    let account = literal([
        ("accessToken", Some(access.into())),
        ("refreshToken", Some(Value::Null)),
        ("expiresIn", Some(Value::Null)),
        ("email", super::filled(user.at("email"))),
        ("displayName", super::filled(name)),
    ]);
    let extra = literal([
        ("authMethod", Some("oauth".into())),
        ("userId", Some(user_id.into())),
        ("systemId", Some(system_id)),
        ("organizationId", Some(organization(&user).into())),
    ]);
    Ok(Tokens { account, extra: Some(extra) })
}

/// `fetchZedAuthenticatedUser`
async fn fetch_user(access: &str, user_id: &str, system_id: &str) -> Result<Value> {
    if access.is_empty() {
        return Err("Zed credential is missing userId or accessToken".into());
    }
    let mut headers = json!({"Accept": JSON, "Authorization": format!("{user_id} {access}")});
    if !system_id.is_empty() {
        headers.set("x-zed-system-id", system_id);
    }
    let response = call(Request::get(format!("{CLOUD}/client/users/me"), headers)).await?;
    let (status, ok) = (response.status, response.ok());
    let text = response.text().await?;
    let data = if text.is_empty() { Value::Null } else { jsval::parse(&text).unwrap_or(json!({"raw": text})) };
    if ok {
        return Ok(data);
    }
    let error = data.at("error");
    let message = [data.at("message"), error.at("message"), error].into_iter().find(|v| v.truthy());
    Err(match message {
        Some(m) => js_string(m).into(),
        None if !text.is_empty() => text.into(),
        None => format!("HTTP {status}").into(),
    })
}

/// `resolveZedOrganizationId`
fn organization(user: &Value) -> String {
    let id_of = |v: &Value| match v {
        v if !v.truthy() => String::new(),
        v if v.nth(0).is_string() => v.nth(0).text().to_string(),
        v if v.at("id").is_string() => v.at("id").text().to_string(),
        v => js_string(v),
    };
    let named = id_of(jsval::or(user.at("default_organization_id"), user.at("defaultOrganizationId")));
    if !named.is_empty() {
        return named;
    }
    let orgs = user.at("organizations").items();
    let org = orgs.iter().find(|o| o.at("is_personal").truthy()).or(orgs.first());
    org.map_or(String::new(), |o| id_of(o.at("id")))
}

/// `POST /api/oauth/zed/import`
pub async fn import(body: Bytes) -> Response {
    let Some(body) = jsval::parse_body(&body) else {
        return crate::json_error(StatusCode::INTERNAL_SERVER_ERROR, &crate::api::web::parse_error(&body));
    };
    let access = trim(body.at("accessToken").text());
    let user_id = if body.at("userId").is_null() { String::new() } else { trim(&js_string(body.at("userId"))).to_string() };
    let system_id = super::word(body.at("systemId")).map_or_else(env::uuid, str::to_string);
    if access.is_empty() {
        return crate::json_error(StatusCode::BAD_REQUEST, "Access token is required");
    }
    if user_id.is_empty() {
        return crate::json_error(StatusCode::BAD_REQUEST, "User id is required");
    }
    let user = match fetch_user(access, &user_id, &system_id).await {
        Ok(user) => user,
        Err(e) => return crate::json_error(StatusCode::UNAUTHORIZED, &e.message),
    };
    let name = ["name", "display_name", "username"].iter().map(|k| user.at(k)).find(|v| v.truthy());
    let data = json!({
        "provider": "zed",
        "authType": "oauth",
        "accessToken": access,
        "refreshToken": null,
        "expiresAt": null,
        "email": or_null(user.at("email")),
        "displayName": name.cloned().unwrap_or_else(|| format!("Zed {user_id}").into()),
        "providerSpecificData": {
            "authMethod": "imported",
            "userId": user_id,
            "systemId": system_id,
            "organizationId": organization(&user),
        },
        "testStatus": "active",
    });
    super::imports::saved(rorchestrator_db::connections::create_provider_connection(&data))
}

/// `GET /api/oauth/zed/auto-import`: the session of the Zed app on this machine.
pub async fn auto_import() -> Response {
    let url = credentials_url();
    let found = match platform() {
        "linux" => linux_credentials(&url).await,
        "darwin" => mac_credentials(&url).await,
        "win32" => windows_credentials(&url).await,
        other => Err(format!("Zed auto-import is not supported on platform {other}")),
    };
    let body = match found {
        Ok((user_id, access)) => json!({
            "found": true,
            "userId": user_id,
            "accessToken": access,
            "systemId": system_id().unwrap_or_else(env::uuid),
            "credentialsUrl": url,
        }),
        Err(e) => json!({"found": false, "error": e, "credentialsUrl": url}),
    };
    crate::json(StatusCode::OK, &body)
}

/// The key of Zed's entry in the system's secret store, from its settings.
fn credentials_url() -> String {
    let file = match platform() {
        "darwin" => home().join("Library/Application Support/Zed/settings.json"),
        "win32" => folder("LOCALAPPDATA", "AppData/Local").join("Zed/settings.json"),
        _ => folder("XDG_CONFIG_HOME", ".config").join("zed/settings.json"),
    };
    let settings = std::fs::read_to_string(file).ok().and_then(|t| jsval::parse(&t)).unwrap_or_default();
    let url = ["credentials_url", "server_url"].iter().find_map(|k| settings.at(k).non_empty());
    url.map_or(WEB.to_string(), |u| u.trim_end_matches('/').to_string())
}

/// `readZedSystemId`: the id the app itself sends.
fn system_id() -> Option<String> {
    let base = match platform() {
        "darwin" => home().join("Library/Application Support/Zed/db"),
        "win32" => folder("LOCALAPPDATA", "AppData/Local").join("Zed/db"),
        _ => folder("XDG_DATA_HOME", ".local/share").join("zed/db"),
    };
    ["0-global", "0-stable", "0-preview"].iter().find_map(|channel| {
        let db = super::imports::open_foreign_db(&base.join(channel).join("db.sqlite"))?;
        let query = "SELECT value FROM kv_store WHERE key = 'system_id' LIMIT 1";
        let id: String = db.query_row(query, [], |row| row.get(0)).ok()?;
        Some(trim(&id).to_string()).filter(|id| !id.is_empty())
    })
}

/// Why a helper program gave nothing.
enum RunError {
    Missing,
    Failed { output: String, message: String },
}

/// `execFile`: stderr and stdout, one after the other, of a program that succeeds.
async fn run(program: &str, args: &[&str], timeout_secs: u64) -> std::result::Result<(String, String), RunError> {
    let mut command = tokio::process::Command::new(program);
    command.args(args).stdin(std::process::Stdio::null()).kill_on_drop(true);
    let failed = |output: String, stderr: String| {
        let message = if stderr.is_empty() { format!("Command failed: {program} {}\n", args.join(" ")) } else { stderr };
        RunError::Failed { output, message }
    };
    let done = match tokio::time::timeout(Duration::from_secs(timeout_secs), command.output()).await {
        Err(_) => return Err(failed(String::new(), String::new())),
        Ok(Err(e)) if e.kind() == std::io::ErrorKind::NotFound => return Err(RunError::Missing),
        Ok(Err(e)) => return Err(failed(String::new(), e.to_string())),
        Ok(Ok(done)) => done,
    };
    let text = |b: &[u8]| String::from_utf8_lossy(b).into_owned();
    let (stdout, stderr) = (text(&done.stdout), text(&done.stderr));
    if done.status.success() { Ok((stderr, stdout)) } else { Err(failed(format!("{stderr}\n{stdout}"), stderr)) }
}

type Pair = std::result::Result<(String, String), String>;

async fn linux_credentials(url: &str) -> Pair {
    const MISSING: &str = "secret-tool not found (install libsecret / secret-tools)";
    // Attributes come on stderr, the secret on stdout.
    let user_in = |text: &str| re!(r"attribute\.username\s*=\s*(\S+)").exec(text).map(|m| m.s(1).to_string());
    let secret_in = |text: &str| {
        let m = re!(r"^\s*secret\s*=\s*(.*)$", "m").exec(text)?;
        Some(trim(m.s(1)).to_string()).filter(|s| !s.is_empty())
    };
    let search = ["search", "--all", "url", url];
    let text = match run("secret-tool", &search, 8).await {
        Ok((err, out)) => format!("{err}\n{out}"),
        Err(RunError::Missing) => return Err(MISSING.into()),
        // Some versions print the entry and still fail.
        Err(RunError::Failed { output, .. }) if output.contains("secret =") => output,
        Err(_) => String::new(),
    };
    if let Some(pair) = user_in(&text).zip(secret_in(&text)) {
        return Ok(pair);
    }
    let reason = |e| match e {
        RunError::Missing => MISSING.to_string(),
        RunError::Failed { message, .. } => message,
    };
    let (_, secret) = run("secret-tool", &["lookup", "url", url], 8).await.map_err(reason)?;
    let secret = trim(&secret).to_string();
    if secret.is_empty() {
        return Err("Empty Zed keyring secret".into());
    }
    let (err, out) = run("secret-tool", &search, 8).await.map_err(reason)?;
    let user = user_in(&format!("{err}\n{out}")).ok_or("Zed keyring entry missing username (user id)")?;
    Ok((user, secret))
}

async fn mac_credentials(url: &str) -> Pair {
    let bare = re!(r"^https?:\/\/", "i").sub(url, "");
    let mut servers = vec![url, bare.trim_end_matches('/'), "zed.dev"];
    servers.dedup();
    let mut last = "Zed credentials not found in macOS Keychain".to_string();
    for server in servers {
        match run("security", &["find-internet-password", "-s", server, "-g"], 8).await {
            Ok((err, out)) => {
                let text = format!("{out}\n{err}");
                let password = re!(r#"password:\s*"(.*)"\s*$"#, "m").exec(&text).map(|m| re!(r"\\(.)", "g").sub(m.s(1), "$1"));
                let account = re!(r#""acct"<blob>="([^"]*)""#)
                    .exec(&text)
                    .or_else(|| re!(r#""acct"<blob>=0x[0-9A-Fa-f]+\s+"([^"]*)""#).exec(&text))
                    .map(|m| m.s(1).to_string());
                let some = |s: Option<String>| s.filter(|s| !s.is_empty());
                match (some(account), some(password)) {
                    (Some(account), Some(password)) => return Ok((account, password)),
                    (None, Some(_)) => last = "Found Zed keychain password but missing account (user id)".into(),
                    _ => {}
                }
            }
            Err(RunError::Missing) => last = "spawn security ENOENT".into(),
            Err(RunError::Failed { message, .. }) => last = message,
        }
    }
    Err(last)
}

/// Reads one entry of the Windows Credential Manager; the target goes in as a
/// single-quoted literal, in which PowerShell expands nothing.
const WINDOWS_SCRIPT: &str = r#"
$ErrorActionPreference = 'Stop'
Add-Type -TypeDefinition @"
using System;
using System.Runtime.InteropServices;
using System.Text;
public class ZedCred {
  [StructLayout(LayoutKind.Sequential, CharSet = CharSet.Unicode)]
  public struct CREDENTIAL {
    public uint Flags; public uint Type; public string TargetName; public string Comment;
    public System.Runtime.InteropServices.ComTypes.FILETIME LastWritten;
    public uint CredentialBlobSize; public IntPtr CredentialBlob; public uint Persist;
    public uint AttributeCount; public IntPtr Attributes; public string TargetAlias; public string UserName;
  }
  [DllImport("advapi32.dll", CharSet = CharSet.Unicode, SetLastError = true)]
  public static extern bool CredRead(string target, uint type, uint reservedFlag, out IntPtr credentialPtr);
  [DllImport("advapi32.dll", SetLastError = true)]
  public static extern void CredFree(IntPtr buffer);
  public static string Read(string target) {
    IntPtr p;
    if (!CredRead(target, 1, 0, out p)) return null;
    try {
      var c = (CREDENTIAL)Marshal.PtrToStructure(p, typeof(CREDENTIAL));
      string secret = "";
      if (c.CredentialBlob != IntPtr.Zero && c.CredentialBlobSize > 0) {
        byte[] bytes = new byte[c.CredentialBlobSize];
        Marshal.Copy(c.CredentialBlob, bytes, 0, (int)c.CredentialBlobSize);
        secret = Encoding.UTF8.GetString(bytes);
      }
      return (c.UserName ?? "") + "\n" + secret;
    } finally { CredFree(p); }
  }
}
"@
$r = [ZedCred]::Read('TARGET')
if ($null -eq $r) { exit 2 }
Write-Output $r
"#;

fn windows_script(url: &str) -> String {
    // PowerShell ends such a literal at a curly quote too; doubled, each stands for itself.
    let quoted = re!("['\u{2018}-\u{201B}]", "g").sub(url, "$&$&");
    trim(WINDOWS_SCRIPT).replace("TARGET", &format!("zed:url={quoted}"))
}

async fn windows_credentials(url: &str) -> Pair {
    let script = windows_script(url);
    let args = ["-NoProfile", "-NonInteractive", "-Command", &script];
    let text = match run("powershell.exe", &args, 15).await {
        Ok((_, out)) => out,
        Err(RunError::Missing) => return Err("Failed to read Windows credentials".into()),
        Err(RunError::Failed { .. }) => return Err("Zed credentials not found in Windows Credential Manager".into()),
    };
    let text = text.strip_prefix('\u{FEFF}').unwrap_or(&text);
    let (user, secret) = text.split_once('\n').ok_or("Malformed Windows credential payload")?;
    let secret = secret.strip_suffix('\n').map_or(secret, |s| s.strip_suffix('\r').unwrap_or(s));
    if trim(user).is_empty() || secret.is_empty() {
        return Err("Windows Credential Manager entry missing username or secret".into());
    }
    Ok((trim(user).to_string(), secret.to_string()))
}

#[cfg(test)]
mod tests {
    #[test]
    fn a_url_cannot_leave_the_powershell_literal() {
        let script = super::windows_script("https://x/$(calc)'; calc #\u{2019}; calc \u{201B}\u{201C}");
        assert!(script.contains("Read('zed:url=https://x/$(calc)''; calc #\u{2019}\u{2019}; calc \u{201B}\u{201B}\u{201C}')\n"));
    }
}
