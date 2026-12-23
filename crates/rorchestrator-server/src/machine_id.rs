//! Machine and CLI identities stored in the data directory.

use rorchestrator_db::data_dir::data_dir;
use sha2::{Digest, Sha256};
use std::fs;
use std::io::Write;
use std::path::Path;
use std::sync::LazyLock;
use subtle::ConstantTimeEq;

const CLI_AUTH_SALT: &str = "9r-cli-auth";

static CLI_TOKEN: LazyLock<String> = LazyLock::new(|| {
    let secret = saved_or(&data_dir().join("auth").join("cli-secret"), || hex::encode(jsval::env::random_bytes(32)));
    short_hash(&format!("{}{CLI_AUTH_SALT}{secret}", raw_machine_id()))
});

/// `getConsistentMachineId("9r-cli-auth")`, for requests to this server itself.
pub fn cli_token() -> &'static str {
    &CLI_TOKEN
}

pub fn is_cli_token(token: &str) -> bool {
    token.as_bytes().ct_eq(CLI_TOKEN.as_bytes()).into()
}

/// `getConsistentMachineId()` without a salt argument.
pub fn machine_id() -> String {
    let salt = std::env::var("MACHINE_ID_SALT").ok().filter(|s| !s.is_empty());
    short_hash(&format!("{}{}", raw_machine_id(), salt.as_deref().unwrap_or("endpoint-proxy-salt")))
}

/// `getRawMachineId()`
pub fn raw_machine_id() -> &'static str {
    static RAW: LazyLock<String> =
        LazyLock::new(|| saved_or(&data_dir().join("machine-id"), || system_id().unwrap_or_else(jsval::env::uuid)));
    &RAW
}

fn short_hash(s: &str) -> String {
    hex::encode(Sha256::digest(s)).chars().take(16).collect()
}

/// `machineIdSync()` of node-machine-id on Linux. Elsewhere the caller falls
/// back to a random id, which is then saved like any other.
pub(crate) fn system_id() -> Option<String> {
    ["/var/lib/dbus/machine-id", "/etc/machine-id"].iter().find_map(|f| {
        let id = fs::read_to_string(f).ok()?.lines().next()?.trim().to_lowercase();
        (!id.is_empty()).then(|| hex::encode(Sha256::digest(id)))
    })
}

/// The trimmed content of `path`, or a new value saved there for the owner only.
pub fn saved_or(path: &Path, make: impl FnOnce() -> String) -> String {
    let saved = || fs::read_to_string(path).ok().map(|s| s.trim().to_string()).filter(|s| !s.is_empty());
    if let Some(s) = saved() {
        return s;
    }
    let value = make();
    if let Some(dir) = path.parent() {
        let _ = fs::create_dir_all(dir);
    }
    let mut o = fs::OpenOptions::new();
    o.write(true).create(true).truncate(true);
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(&mut o, 0o600);
    if let Err(e) = o.open(path).and_then(|mut f| f.write_all(value.as_bytes())) {
        tracing::warn!("cannot save {}: {e}", path.display());
    }
    value
}
