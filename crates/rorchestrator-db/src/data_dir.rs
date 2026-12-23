//! Where data lives (`lib/dataDir.js`, `lib/db/paths.js`).

use std::fs::{self, OpenOptions};
use std::io::{ErrorKind, Write};
use std::path::{Path, PathBuf};
use std::sync::RwLock;

const APP_NAME: &str = "rorchestrator";

static CURRENT: RwLock<Option<PathBuf>> = RwLock::new(None);

/// The directory given to [`crate::init`], or else the one from the environment.
pub fn data_dir() -> PathBuf {
    if let Some(d) = CURRENT.read().unwrap_or_else(|e| e.into_inner()).as_ref() {
        return d.clone();
    }
    from_env().unwrap_or_else(|_| default_dir())
}

pub(crate) fn set(dir: &Path) {
    *CURRENT.write().unwrap_or_else(|e| e.into_inner()) = Some(dir.to_path_buf());
}

fn default_dir() -> PathBuf {
    let home = std::env::home_dir().unwrap_or_default();
    let parent = if cfg!(windows) {
        std::env::var_os("APPDATA")
            .filter(|v| !v.is_empty())
            .map_or_else(|| home.join("AppData").join("Roaming"), PathBuf::from)
    } else {
        home
    };
    installation_dir(&parent, cfg!(windows))
}

fn installation_dir(parent: &Path, windows: bool) -> PathBuf {
    let prefix = if windows { "" } else { "." };
    let current = parent.join(format!("{prefix}{APP_NAME}"));
    let legacy = parent.join(format!("{prefix}9router"));
    if !current.exists() && legacy.is_dir() { legacy } else { current }
}

/// `getDataDir()`: `DATA_DIR` (created if missing), or `~/.rorchestrator` when it is
/// unset or not writable.
pub fn from_env() -> std::io::Result<PathBuf> {
    let Some(configured) = std::env::var_os("DATA_DIR").filter(|v| !v.is_empty()) else {
        return Ok(default_dir());
    };
    let dir = PathBuf::from(&configured);
    // A Unix path from a Docker .env is not valid on Windows.
    if cfg!(windows) && configured.to_string_lossy().starts_with('/') {
        tracing::warn!("[DATA_DIR] '{}' is a Unix path on Windows → fallback to default", dir.display());
        return Ok(default_dir());
    }
    match fs::create_dir_all(&dir) {
        Ok(()) => Ok(dir),
        Err(e) if e.kind() == ErrorKind::PermissionDenied => {
            tracing::warn!("[DATA_DIR] '{}' not writable → fallback ~/.{APP_NAME}", dir.display());
            Ok(default_dir())
        }
        Err(e) => Err(e),
    }
}

/// Creates `path` readable by the owner only. With `new`, an existing file is
/// an error (`flag: "wx"`).
pub(crate) fn write_private(path: &Path, bytes: &[u8], new: bool) -> std::io::Result<()> {
    let mut o = OpenOptions::new();
    o.write(true).create(true).truncate(true).create_new(new);
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(&mut o, 0o600);
    o.open(path)?.write_all(bytes)
}

#[cfg(test)]
mod tests {
    #[test]
    fn choose_new_installation_without_losing_existing_profiles() {
        use std::fs::{create_dir, remove_dir};
        let root = std::env::temp_dir().join(format!("rorchestrator-dirs-{}", std::process::id()));
        create_dir(&root).unwrap();
        for windows in [true, false] {
            let prefix = if windows { "" } else { "." };
            let old = root.join(format!("{prefix}9router"));
            let new = root.join(format!("{prefix}rorchestrator"));
            assert_eq!(super::installation_dir(&root, windows), new);
            create_dir(&old).unwrap();
            assert_eq!(super::installation_dir(&root, windows), old);
            create_dir(&new).unwrap();
            assert_eq!(super::installation_dir(&root, windows), new);
            remove_dir(&new).unwrap();
            remove_dir(&old).unwrap();
        }
        remove_dir(root).unwrap();
    }
}
