//! `api/cli-tools/devin-settings`: only tells whether Devin is installed.

use super::files::{exists, home, join, on_path};
use super::{Reply, path_text};
use http::StatusCode;
use jsval::{Value, json, trim};
use std::path::{Path, PathBuf};

const INSTALL_URL: &str = "https://cli.devin.ai";

fn candidates() -> Vec<PathBuf> {
    let home = home();
    if cfg!(windows) {
        let local = std::env::var_os("LOCALAPPDATA").filter(|v| !v.is_empty());
        let local = local.map_or_else(|| join(&home, "AppData/Local"), PathBuf::from);
        return vec![
            join(&local, "devin/cli/bin/devin.exe"),
            join(&home, ".local/bin/devin.exe"),
            join(&home, "scoop/shims/devin.exe"),
            join(&local, "Programs/devin/devin.exe"),
        ];
    }
    vec![
        join(&home, ".local/share/devin/bin/devin"),
        join(&home, ".devin/bin/devin"),
        join(&home, ".local/bin/devin"),
        "/opt/homebrew/bin/devin".into(),
        "/usr/local/bin/devin".into(),
        "/usr/bin/devin".into(),
    ]
}

/// The first line of `devin --version`, or `null`.
async fn version(program: &Path) -> Value {
    let out = tokio::process::Command::new(program).arg("--version").kill_on_drop(true).output().await;
    let Some(out) = out.ok().filter(|o| o.status.success()) else { return Value::Null };
    let text = String::from_utf8_lossy(&out.stdout);
    match trim(&text).split('\n').next() {
        Some(line) if !line.is_empty() => line.into(),
        _ => Value::Null,
    }
}

pub async fn status() -> Reply {
    let program = on_path("devin");
    let source = match &program {
        Some(_) => "path".into(),
        None => match candidates().iter().find(|p| exists(p)) {
            Some(found) => path_text(found),
            None => {
                return Reply(
                    StatusCode::OK,
                    json!({
                        "installed": false,
                        "message": "Devin CLI is not installed. Install it from https://cli.devin.ai and run `devin auth login`.",
                        "installUrl": INSTALL_URL,
                    }),
                );
            }
        },
    };
    let version = match &program {
        Some(program) => version(program).await,
        None => Value::Null,
    };
    Reply(
        StatusCode::OK,
        json!({
            "installed": true,
            "source": source,
            "version": version,
            "message": "Devin CLI detected. Make sure `devin auth login` has been run.",
        }),
    )
}
